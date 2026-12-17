use super::{Canvas, STYLE};
use crate::ui::Area;
use std::time::{Duration, Instant};
use tiny_skia::{Color, Paint, Rect, Transform};

/// Pointer state of one control in the frame being painted.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Feedback {
    Idle,
    Hover,
    Press,
}

const REVEAL: Duration = Duration::from_millis(120);
const RELEASE: Duration = Duration::from_millis(54);

struct Reveal {
    key: &'static str,
    start: Instant,
    seen: bool,
}

/// Hover resolves against the targets of the last painted frame, topmost first.
/// Input only asks for a frame when the resolved target or press changes.
pub(super) struct State {
    targets: Vec<(Area, bool)>,
    zoom: f32,
    pub(super) behind_popup: bool,
    cursor: Option<(i32, i32)>,
    hot: Option<Area>,
    held: bool,
    pressed: Option<Area>,
    // New targets light immediately. Only the departing wash eases out.
    release: Option<(Area, Instant, bool)>,
    fading: bool,
    settled: bool,
    due: bool,
    frame_at: Instant,
    reveals: Vec<Reveal>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            targets: Vec::new(),
            zoom: 1.,
            behind_popup: false,
            cursor: None,
            hot: None,
            held: false,
            pressed: None,
            release: None,
            fading: false,
            settled: false,
            due: false,
            frame_at: Instant::now(),
            reveals: Vec::new(),
        }
    }
}

impl State {
    // Hit testing is shared with page controls. Convert each edge, so
    // adjacent desktop-scale rows never overlap or leave gaps at page zoom.
    fn page_area(&self, area: Area) -> Area {
        if self.zoom == 1. {
            return area;
        }
        let edge = |n: i32| (n as f32 / self.zoom).round() as i32;
        let (x, y) = (edge(area.x), edge(area.y));
        Area { x, y, w: edge(area.x + area.w) - x, h: edge(area.y + area.h) - y }
    }

    fn topmost(&self) -> Option<Area> {
        let (x, y) = self.cursor?;
        self.targets.iter().rev().find(|(area, live)| *live && area.contains(x, y)).map(|(area, _)| *area)
    }

    fn state(&self, area: Area) -> Feedback {
        match self.hot {
            Some(hot) if hot == area && self.held && self.pressed == Some(area) => Feedback::Press,
            Some(hot) if hot == area => Feedback::Hover,
            _ => Feedback::Idle,
        }
    }

    /// Starts a frame. A layout change under a resting pointer gets one settle frame.
    pub(super) fn start(&mut self) {
        let next = self.topmost();
        self.settled = next != self.hot;
        self.hot = next;
        self.targets.clear();
        self.due = false;
        self.fading = false;
        self.frame_at = Instant::now();
        self.reveals.retain(|reveal| reveal.seen);
        for reveal in &mut self.reveals {
            reveal.seen = false;
        }
    }
}

impl Canvas {
    /// Draw browser-style chrome at desktop DPI without changing the page scale.
    pub fn unzoomed(&mut self, zoom: f32, draw: impl FnOnce(&mut Self)) {
        let scale = self.scale;
        self.scale /= zoom;
        self.feedback.zoom = zoom;
        draw(self);
        self.feedback.zoom = 1.;
        self.scale = scale;
    }

    /// Moves the logical pointer, or removes it with None. True when visible feedback changes.
    pub fn hover(&mut self, at: Option<(i32, i32)>) -> bool {
        let state = &mut self.feedback;
        state.cursor = at;
        let next = state.topmost();
        let changed = next != state.hot;
        if changed {
            state.release = state.hot.map(|old| (old, Instant::now(), state.pressed == Some(old)));
        }
        state.hot = next;
        changed
    }

    /// Primary button down or up. True when visible feedback changes.
    pub fn press(&mut self, down: bool) -> bool {
        let state = &mut self.feedback;
        let visible = state.hot.is_some() && if down { true } else { state.held && state.pressed == state.hot };
        if visible {
            state.release = state.hot.filter(|_| !down).map(|old| (old, Instant::now(), true));
        }
        state.held = down;
        state.pressed = if down { state.hot } else { None };
        visible
    }

    /// The pointer rests on a live target of the last frame.
    pub fn hot(&self) -> bool {
        self.feedback.hot.is_some()
    }

    /// When the next frame is due for a reveal or a settle. None when idle.
    /// A due instant is reported once per painted frame, so a held-back redraw never spins the loop.
    pub fn deadline(&mut self) -> Option<Instant> {
        let state = &mut self.feedback;
        if state.due {
            return None;
        }
        let settle = !state.settled && state.topmost() != state.hot;
        let animate = !self.motion.disabled()
            && (state.fading
                || state.reveals.iter().any(|reveal| reveal.seen && state.frame_at < reveal.start + REVEAL));
        state.due = self.backdrop.pending && self.backdrop.seen || settle || animate;
        state.due.then_some(state.frame_at)
    }

    pub fn overlaps_control(&self, a: Area) -> bool {
        self.feedback
            .targets
            .iter()
            .any(|(b, live)| *live && a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h)
    }

    /// Registers a hit target and paints the hover or press wash under its content.
    pub fn control(&mut self, area: Area, radius: i32) -> Feedback {
        let state = self.target(area);
        self.wash(area, radius, state);
        state
    }

    /// Suppress hover and press feedback while painting the page behind a dialog.
    pub fn behind_popup(&mut self, covered: bool) {
        self.feedback.behind_popup = covered;
    }

    /// Registers a hit target without painting.
    pub fn target(&mut self, area: Area) -> Feedback {
        if self.feedback.behind_popup {
            return Feedback::Idle;
        }
        let area = self.feedback.page_area(area);
        self.feedback.targets.push((area, true));
        self.feedback.state(area)
    }

    /// Paints the Rune wash: white 6% or 10% on dark, black 4% or 8% on light.
    pub fn wash(&mut self, area: Area, radius: i32, state: Feedback) {
        let light = STYLE.get().light;
        let mut alpha = match (state, light) {
            (Feedback::Idle, _) => 0.,
            (Feedback::Hover, false) => 0.06,
            (Feedback::Press, false) => 0.10,
            (Feedback::Hover, true) => 0.04,
            (Feedback::Press, true) => 0.08,
        };
        if let Some((old, at, pressed)) = self.feedback.release
            && old == self.feedback.page_area(area)
            && !self.motion.sliding()
            && !self.motion.disabled()
        {
            let dt = self.feedback.frame_at.saturating_duration_since(at);
            if dt < RELEASE {
                let from = (if light { 0.04 } else { 0.06 }) + if pressed { 0.04 } else { 0. };
                if from > alpha {
                    let ease = (1. - dt.as_secs_f32() / RELEASE.as_secs_f32()).powi(2);
                    alpha += (from - alpha) * ease * 0.7;
                    self.feedback.fading = true;
                }
            }
        }
        if alpha == 0. {
            return;
        }
        self.path_clip(area);
        let ink = if light { 0. } else { 1. };
        let mut paint = Paint::default();
        paint.set_color(Color::from_rgba(ink, ink, ink, alpha).unwrap());
        let transform = Transform::from_scale(self.scale, self.scale);
        if radius <= 0 {
            let Some(rect) = Rect::from_xywh(area.x as f32, area.y as f32, area.w as f32, area.h as f32) else {
                return;
            };
            paint.anti_alias = false;
            self.frame.fill_rect(rect, &paint, transform, self.clip.as_ref());
        } else if let Some(path) = super::rounded_path(area.x, area.y, area.w, area.h, radius) {
            self.frame.fill_path(&path, &paint, Default::default(), transform, self.clip.as_ref());
        }
    }

    /// Targets registered so far this frame go inert under a popup or backdrop.
    pub fn modal(&mut self) {
        for (_, live) in &mut self.feedback.targets {
            *live = false;
        }
    }

    /// Target count, for discarding a provisional layout pass with rewind().
    pub fn mark(&self) -> usize {
        self.feedback.targets.len()
    }

    pub fn rewind(&mut self, mark: usize) {
        self.feedback.targets.truncate(mark);
    }

    pub(crate) fn restored(&mut self, key: &'static str) {
        let state = &mut self.feedback;
        if let Some(reveal) = state.reveals.iter_mut().find(|r| r.key == key) {
            reveal.seen = true;
            reveal.start = state.frame_at - REVEAL;
        } else {
            state.reveals.push(Reveal { key, start: state.frame_at - REVEAL, seen: true });
        }
    }

    /// Fades a popup in over 120 ms the first time it appears. A key absent for one
    /// painted frame fades in again next time.
    pub fn reveal(&mut self, key: &'static str, area: Area, draw: impl FnOnce(&mut Canvas)) {
        if self.motion.disabled() || self.motion.sliding() {
            self.restored(key);
            return draw(self);
        }
        let state = &mut self.feedback;
        let now = state.frame_at;
        let start = match state.reveals.iter_mut().find(|reveal| reveal.key == key) {
            Some(reveal) => {
                reveal.seen = true;
                reveal.start
            }
            None => {
                state.reveals.push(Reveal { key, start: now, seen: true });
                now
            }
        };
        let t = (now - start).as_secs_f32() / REVEAL.as_secs_f32();
        if t >= 1. {
            return draw(self);
        }
        // Ease out from 40% so the popup reads immediately.
        let opacity = 0.4 + 0.6 * (1. - (1. - t).powi(3));
        let (width, height) = (self.frame.width() as usize, self.frame.height() as usize);
        let px = |v: i32, max: usize| ((v as f32 * self.scale).round().max(0.) as usize).min(max);
        let (left, right) = (px(area.x, width), px(area.x.saturating_add(area.w), width));
        let (top, bottom) = (px(area.y, height), px(area.y.saturating_add(area.h), height));
        let mut before = Vec::with_capacity((right - left) * (bottom - top) * 4);
        for row in top..bottom {
            before.extend_from_slice(&self.frame.data()[(row * width + left) * 4..(row * width + right) * 4]);
        }
        draw(self);
        let weight = (opacity * 256.) as u32;
        let data = self.frame.data_mut();
        let mut old = before.iter();
        for row in top..bottom {
            for byte in &mut data[(row * width + left) * 4..(row * width + right) * 4] {
                let from = u32::from(*old.next().unwrap());
                let to = u32::from(*byte);
                *byte = ((from * (256 - weight) + to * weight) >> 8) as u8;
            }
        }
    }
}
