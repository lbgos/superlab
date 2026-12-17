//! Animate the presentation only. Input and layout always use the destination.
use super::{Canvas, copy_pixels, motion::Motion};
use crate::{guest_surface::Target, ui::Area};
use std::{ops::Range, time::Instant};

enum Kind {
    Fade { popup: bool },
    Tab(i32),
    Rail { from: i32, to: i32, compact: i32, open: i32 },
    Rows(i32),
}

struct Change {
    area: Area,
    start: Instant,
    kind: Kind,
}

#[derive(Default)]
pub(super) struct Transition {
    change: Option<Change>,
    previous: Option<tiny_skia::Pixmap>,
    guest: Option<Target>,
    companion: Option<Target>,
    rail_edge: Option<i32>,
}

#[derive(Clone, Copy)]
pub(super) struct Sample {
    pub area: Area,
    pub dy: i32,
    dx: i32,
    old: u16,
    rail: Option<Rail>,
}

#[derive(Clone, Copy)]
struct Rail {
    expanding: bool,
    compact: usize,
    open: usize,
    edge: usize,
}

impl Rail {
    // Keep the app icons stationary. The right side of the rail slides
    // behind them, exposing the wider of the two full-resolution layouts.
    fn row<'a>(&self, old: &'a [[u8; 4]], new: &'a [[u8; 4]], direct: bool) -> [&'a [[u8; 4]]; 3] {
        let (wide, narrow) = if self.expanding { (new, old) } else { (old, new) };
        if self.edge == self.compact {
            return [narrow, &[], &[]];
        }
        if self.edge == self.open {
            return [wide, &[], &[]];
        }
        let fixed = self.compact * 3 / 4;
        let start = self.open - self.edge + fixed;
        let body = if direct { self.edge } else { self.compact };
        [&wide[..fixed], &wide[start..self.open], &narrow[body..body + new.len() - self.edge]]
    }
}

impl Transition {
    fn pixels(&self) -> &[u8] {
        self.previous.as_ref().map_or(&[], |frame| frame.data())
    }

    pub fn active(&self) -> bool {
        self.change.is_some()
    }
    pub fn navigating(&self) -> bool {
        self.change.as_ref().is_some_and(|s| !matches!(s.kind, Kind::Rows(_)))
    }
    pub fn stop(&mut self) -> bool {
        self.guest = None;
        self.companion = None;
        self.change.take().is_some()
    }
    fn begin(&mut self, area: Area, kind: Kind) {
        self.begin_at(area, kind, Instant::now());
    }
    fn begin_at(&mut self, area: Area, kind: Kind, start: Instant) {
        self.stop();
        if area.w > 0 && area.h > 0 {
            self.change = Some(Change { area, kind, start });
        }
    }
    pub fn rows(&mut self, area: Area, fewer: bool) {
        self.begin(area, Kind::Rows(if fewer { -5 } else { 5 }));
    }
    pub fn sample(&mut self, now: Instant, scale: f32) -> Option<Sample> {
        self.rail_edge = None;
        let change = self.change.as_ref()?;
        let elapsed = now.saturating_duration_since(change.start).as_secs_f32();
        let duration = match change.kind {
            Kind::Fade { popup: true } | Kind::Rows(_) => 0.120,
            _ => 0.140,
        };
        let remaining = (1. - elapsed / duration).max(0.).powi(2);
        let offset = |d: i32| (d as f32 * scale * remaining).round() as i32;
        let mut s = Sample { area: change.area, dy: 0, dx: 0, old: 0, rail: None };
        match change.kind {
            Kind::Fade { popup } => s.old = (remaining * if popup { 154. } else { 256. }).round() as u16,
            Kind::Tab(d) => s.dx = offset(d),
            Kind::Rail { from, to, compact, open } => {
                // Keep moving toward the destination by whole pixels until the
                // full duration; rounding early makes the last frames static.
                let delta = (from - to) as f32 * remaining;
                let step = delta.abs().ceil() as i32;
                let edge = if delta >= 0. { to + step } else { to - step };
                if edge != to {
                    self.rail_edge = Some(edge);
                    s.rail = Some(Rail {
                        expanding: to == open,
                        compact: compact as usize,
                        open: open as usize,
                        edge: edge as usize,
                    });
                }
            }
            Kind::Rows(d) => s.dy = offset(d),
        }
        // The last sample still damages the region, restoring exact destination pixels.
        if s.old == 0 && s.dx == 0 && s.dy == 0 && s.rail.is_none() {
            self.stop();
        }
        Some(s)
    }

    pub fn copy(&self, dst: &mut [u32], src: &[[u8; 4]], range: Range<usize>, s: Sample) {
        if let Some(rail) = s.rail {
            let old = &self.pixels().as_chunks::<4>().0[range];
            let mut left = 0;
            for part in rail.row(old, src, false) {
                copy_pixels(&mut dst[left..left + part.len()], part);
                left += part.len();
            }
        } else if s.old != 0 {
            let from = &self.pixels().as_chunks::<4>().0[range];
            if s.old == 256 {
                return copy_pixels(dst, from);
            }
            blend(dst, from, src, s.old, |[r, g, b, _]| u32::from_le_bytes([b, g, r, 0]));
        } else {
            let (start, end, source) = shift(src.len(), s.dx);
            dst[..start].fill(super::resolve(super::BG));
            copy_pixels(&mut dst[start..end], &src[source..source + end - start]);
            dst[end..].fill(super::resolve(super::BG));
        }
    }
}

fn shift(width: usize, dx: i32) -> (usize, usize, usize) {
    let n = dx.unsigned_abs() as usize;
    if dx >= 0 { (n.min(width), width, 0) } else { (0, width.saturating_sub(n), n.min(width)) }
}

// Interpolate premultiplied RGBA, including the transparency over Direct surfaces.
fn blend<T>(dst: &mut [T], from: &[[u8; 4]], to: &[[u8; 4]], old: u16, pack: impl Fn([u8; 4]) -> T) {
    #[inline(always)]
    fn run<T>(dst: &mut [T], from: &[[u8; 4]], to: &[[u8; 4]], old: u16, pack: impl Fn([u8; 4]) -> T) {
        // Two independent 16-bit lanes per word. The weights sum to 256,
        // so the rounded result cannot carry into the adjacent channel.
        const MASK: u32 = 0x00ff00ff;
        let w = u32::from(old);
        let pair = |a: u32, b: u32| (((a & MASK) * w + (b & MASK) * (256 - w) + 0x00800080) >> 8) & MASK;
        for ((out, a), b) in dst.iter_mut().zip(from).zip(to) {
            let (a, b) = (u32::from_le_bytes(*a), u32::from_le_bytes(*b));
            *out = pack((pair(a, b) | (pair(a >> 8, b >> 8) << 8)).to_le_bytes());
        }
    }
    #[cfg(target_arch = "x86_64")]
    if is_x86_feature_detected!("avx2") {
        #[target_feature(enable = "avx2")]
        fn wide<T>(dst: &mut [T], from: &[[u8; 4]], to: &[[u8; 4]], old: u16, pack: impl Fn([u8; 4]) -> T) {
            run(dst, from, to, old, pack);
        }
        // SAFETY: feature detection above gates the identical vectorized loop.
        return unsafe { wide(dst, from, to, old, pack) };
    }
    run(dst, from, to, old, pack)
}

impl Motion {
    pub fn folding(&self) -> bool {
        matches!(self.transition.change, Some(Change { kind: Kind::Rail { .. }, .. }))
    }

    pub fn expanding_rail(&self) -> bool {
        matches!(
            &self.transition.change,
            Some(Change { kind: Kind::Rail { to, open, .. }, .. }) if to == open
        )
    }

    pub fn reset_transition(&mut self) {
        self.transition = Transition::default();
    }

    pub fn tab(&mut self, area: Area, forward: bool) {
        if !self.disabled() {
            self.transition.begin(area, Kind::Tab(if forward { 12 } else { -12 }));
        }
    }
}

impl Canvas {
    pub fn crossfade(&mut self, area: Area, popup: bool) {
        if self.motion.disabled() {
            return;
        }
        self.capture(area, Kind::Fade { popup });
    }

    #[cfg(test)]
    pub fn slide_rail(&mut self, compact: i32, open: i32, expanding: bool) {
        self.slide_rail_at(compact, open, expanding, Instant::now());
    }

    pub fn slide_rail_at(&mut self, compact: i32, open: i32, expanding: bool, start: Instant) {
        if self.motion.disabled() || self.width() < open {
            return;
        }
        let px = |x: i32| (x as f32 * self.scale).round() as i32;
        let (compact, open) = (px(compact), px(open));
        let to = if expanding { open } else { compact };
        let from = self.motion.transition.rail_edge.unwrap_or(if expanding { compact } else { open });
        let all = Area { x: 0, y: 0, w: self.width() + 1, h: self.height() + 1 };
        self.capture_at(all, Kind::Rail { from, to, compact, open }, start);
    }

    fn capture(&mut self, area: Area, kind: Kind) {
        self.capture_at(area, kind, Instant::now());
    }

    fn capture_at(&mut self, area: Area, kind: Kind, start: Instant) {
        let t = &mut self.motion.transition;
        t.begin_at(area, kind, start);
        // Rotate two full-resolution pixmaps only on a switch. The new
        // destination is cleared by start(), as on a normal redraw.
        let (w, h) = (self.frame.width(), self.frame.height());
        if t.previous.as_ref().is_none_or(|f| f.width() != w || f.height() != h) {
            t.previous = tiny_skia::Pixmap::new(w, h);
        }
        std::mem::swap(t.previous.as_mut().unwrap(), &mut self.frame);
        t.guest = self.guest.clone();
        t.companion = self.companion.clone();
    }
}

pub(crate) struct Overlay<'a> {
    pub guest: &'a Target,
    pub companion: Option<&'a Target>,
    pixels: &'a [u8],
    previous: &'a [u8],
    background: [u8; 4],
    sample: Option<(Sample, softbuffer::Rect)>,
}

impl Canvas {
    pub fn overlay_frame(&mut self, now: Instant) -> Option<Overlay<'_>> {
        // A newly attached or detached surface cannot be painted from
        // the other layout's transparent cutout. Settle on its live frame.
        if self.motion.folding() && self.guest.is_some() != self.motion.transition.guest.is_some() {
            self.motion.interrupt();
        }
        let t = &mut self.motion.transition;
        if self.guest.is_none() && t.guest.is_none() {
            return None;
        }
        // Cover the initial clear buffer for two 60 Hz refreshes while
        // Chromium reactivates, then fade over the live guest.
        let entering = t.guest.is_none() && matches!(t.change, Some(Change { kind: Kind::Fade { popup: false }, .. }));
        let at = if entering { now - std::time::Duration::from_millis(36) } else { now };
        let sample = t.sample(at, self.scale);
        let t = &self.motion.transition;
        // Chromium keeps ownership of its buffers. Fade the native layer over
        // the live surface. When both ends are Direct, swap under the chrome.
        // For Direct, slide the native rail over a live, stationary surface.
        // The larger guest is the outgoing one on expansion, incoming on collapse.
        let outgoing = t.guest.is_some()
            && (self.guest.is_none() || sample.is_some_and(|s| s.old > 64 || s.rail.is_some_and(|r| r.expanding)));
        let (guest, companion) = if outgoing { (&t.guest, &t.companion) } else { (&self.guest, &self.companion) };
        let guest = guest.as_ref()?;
        self.motion.due = t.active().then_some(now);
        let sample = sample.and_then(|s| Some((s, self.device_area(s.area)?)));
        Some(Overlay {
            guest,
            companion: companion.as_ref(),
            pixels: self.frame.data(),
            previous: t.pixels(),
            background: (super::resolve(super::BG) | 0xff000000).to_le_bytes(),
            sample,
        })
    }
}

impl Overlay<'_> {
    pub fn write(&self, dst: &mut [u8], stride: usize, rail: usize, header: usize) -> usize {
        let height = dst.len() / stride;
        let threads = if dst.len() >= 4 << 20 { 6 } else { 1 };
        let rows = height.div_ceil(threads);
        // Populate the native shared-memory image in disjoint full-resolution bands.
        std::thread::scope(|scope| {
            let mut jobs = vec![];
            for (band, output) in dst.chunks_mut(rows * stride).enumerate() {
                jobs.push(scope.spawn(move || {
                    let mut bottom = header;
                    for (i, row) in output.chunks_exact_mut(stride).enumerate() {
                        let y = band * rows + i;
                        self.row(y, &self.pixels[y * stride..(y + 1) * stride], row);
                        if y >= bottom && row[rail..].iter().fold(0, |bits, b| bits | b) != 0 {
                            bottom = y + 1;
                        }
                    }
                    bottom
                }));
            }
            jobs.into_iter().map(|job| job.join().unwrap()).max().unwrap_or(header)
        })
    }
    fn row(&self, index: usize, src: &[u8], dst: &mut [u8]) {
        let src = src.as_chunks::<4>().0;
        let dst = dst.as_chunks_mut::<4>().0;
        let convert = |dst: &mut [[u8; 4]], src: &[[u8; 4]]| {
            for (d, [r, g, b, a]) in dst.iter_mut().zip(src) {
                *d = [*b, *g, *r, *a];
            }
        };
        let Some((s, rect)) = self.sample.filter(|(_, r)| (r.y..r.y + r.height.get()).contains(&(index as u32))) else {
            return convert(dst, src);
        };
        let x = rect.x as usize;
        let end = x + rect.width.get() as usize;
        convert(&mut dst[..x], &src[..x]);
        convert(&mut dst[end..], &src[end..]);
        if let Some(rail) = s.rail {
            let base = index * src.len();
            let old = &self.previous.as_chunks::<4>().0[base..base + src.len()];
            let mut left = 0;
            for part in rail.row(old, src, true) {
                convert(&mut dst[left..left + part.len()], part);
                left += part.len();
            }
        } else if s.old != 0 {
            let base = index * src.len();
            let old = &self.previous.as_chunks::<4>().0[base + x..base + end];
            if s.old == 256 {
                return convert(&mut dst[x..end], old);
            }
            blend(&mut dst[x..end], old, &src[x..end], s.old, |[r, g, b, a]| [b, g, r, a]);
        } else {
            let (start, limit, from) = shift(end - x, s.dx);
            let bg = self.background;
            dst[x..x + start].fill(bg);
            convert(&mut dst[x + start..x + limit], &src[x + from..x + from + limit - start]);
            dst[x + limit..end].fill(bg);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paint::{MINT, SUB, WARN, WHITE, appearance, apply, resolve};
    use std::time::Duration;

    #[test]
    fn fade_keeps_the_rail_live_and_settles_on_exact_destination_pixels() {
        let mut c = Canvas::new();
        c.start(300, 120, 1.5);
        let area = Area { x: 40, y: 0, w: 160, h: 80 };
        c.rect(48, 20, 24, 8, MINT);
        c.crossfade(area, false);
        let at = c.motion.transition.change.as_ref().unwrap().start;
        c.start(300, 120, 1.5);
        c.rect(0, 0, 200, 80, WHITE);
        let mut buf = vec![0; 300 * 120];
        c.compose(&mut buf, 0, false, at);
        let mark = 33 * 300 + 80;
        assert_eq!(buf[mark], resolve(MINT));
        assert_eq!(buf[0], resolve(WHITE));
        let damage = c.compose(&mut buf, 1, true, at + Duration::from_millis(70)).unwrap();
        assert_eq!(damage[0].x, 60);
        let expected = |n: u32| (((resolve(MINT) >> n) & 255) + 3u32 * ((resolve(WHITE) >> n) & 255) + 2) / 4;
        assert_eq!(buf[mark], expected(16) << 16 | expected(8) << 8 | expected(0));
        c.compose(&mut buf, 1, true, at + Duration::from_millis(140));
        assert!(buf.iter().all(|p| *p == resolve(WHITE)));
        assert_eq!(c.motion.deadline(), None);
    }

    #[test]
    fn reversing_a_tab_moves_only_its_body_and_never_queues_or_restarts_on_data() {
        let mut c = Canvas::new();
        let area = Area { x: 20, y: 20, w: 120, h: 50 };
        let mut buf = vec![0; 320 * 160];
        c.start(320, 160, 2.);
        c.rect(60, 10, 2, 2, WHITE);
        c.rect(60, 30, 2, 2, MINT);
        for (forward, x) in [(true, 144), (false, 96)] {
            c.motion.tab(area, forward);
            let start = c.motion.transition.change.as_ref().unwrap().start;
            c.motion.rows(area, 0..2);
            c.motion.rows(area, 0..1);
            c.compose(&mut buf, 0, false, start);
            assert_eq!(buf[60 * 320 + x], resolve(MINT));
            assert_eq!(buf[20 * 320 + 120], resolve(WHITE));
        }
        assert!(c.motion.interrupt());
        c.compose(&mut buf, 0, false, Instant::now());
        assert_eq!(buf[60 * 320 + 120], resolve(MINT));
        assert_eq!(c.motion.deadline(), None);
        c.crossfade(area, false);
        c.start(340, 140, 2.);
        assert!(!c.motion.sliding());
    }

    #[test]
    fn direct_overlay_keeps_premultiplied_alpha_on_both_sides_of_a_handoff() {
        let mut result = [[0; 4]; 35];
        let ink = [[255, 175, 51, 255]; 35];
        let transparent = [[0; 4]; 35];
        for weight in [0, 1, 64, 128, 255, 256] {
            blend(&mut result, &ink, &transparent, weight, |p| p);
            let expected = [255u16, 175, 51, 255].map(|v| ((v * weight + 128) >> 8) as u8);
            assert!(result.iter().all(|p| *p == expected));
            blend(&mut result, &transparent, &ink, 256 - weight, |p| p);
            assert!(result.iter().all(|p| *p == expected));
        }
    }

    #[test]
    fn rail_slides_on_the_tab_clock_both_ways_and_settles_on_destination_pixels() {
        const COMPACT: i32 = 44;
        const OPEN: i32 = 220;
        const W: i32 = 360;
        const H: i32 = 24;
        let scale = 1.5f32;
        let (fw, fh) = ((W as f32 * scale) as u32, (H as f32 * scale) as u32);
        let px = |v: i32| (v as f32 * scale).round() as i32;
        let band = px(4) as usize..px(6) as usize;
        for expanding in [true, false] {
            let mut c = Canvas::new();
            let (old_ink, new_ink) = (WARN, MINT);
            let (old_band, new_band) = (WHITE, SUB);
            c.start(fw, fh, scale);
            c.rect(0, 0, W, H, old_ink);
            c.rect(0, 4, W, 2, old_band);
            let mut old = vec![0; (fw * fh) as usize];
            c.copy_to(&mut old);
            c.slide_rail(COMPACT, OPEN, expanding);
            let at = c.motion.transition.change.as_ref().unwrap().start;
            c.start(fw, fh, scale);
            c.rect(0, 0, W, H, new_ink);
            c.rect(0, 4, W, 2, new_band);
            let mut new = vec![0; (fw * fh) as usize];
            c.copy_to(&mut new);
            let mut buf = vec![0; (fw * fh) as usize];
            c.compose(&mut buf, 0, false, at);
            assert_eq!(buf, old, "expansion={expanding} must start from the outgoing frame");
            let first_edge = if expanding { COMPACT } else { OPEN };
            assert_eq!(c.motion.transition.rail_edge, Some(px(first_edge)));
            assert!(c.motion.folding());
            assert!(c.motion.sliding());

            let mid = at + Duration::from_millis(70);
            c.compose(&mut buf, 1, true, mid);
            let edge = if expanding { 176 } else { 88 };
            assert_eq!(c.motion.transition.rail_edge, Some(px(edge)));
            assert!(c.motion.folding());
            let stride = fw as usize;
            let edge = px(edge) as usize;
            let (left_ink, right_ink) =
                if expanding { (resolve(new_ink), resolve(old_ink)) } else { (resolve(old_ink), resolve(new_ink)) };
            let (left_band, right_band) =
                if expanding { (resolve(new_band), resolve(old_band)) } else { (resolve(old_band), resolve(new_band)) };
            for y in 0..fh as usize {
                let (left, right) = if band.contains(&y) { (left_band, right_band) } else { (left_ink, right_ink) };
                let row = y * stride;
                assert_eq!(buf[row], left, "expansion={expanding} row={y}");
                assert_eq!(buf[row + edge - 1], left, "expansion={expanding} row={y}");
                assert_eq!(buf[row + edge], right, "expansion={expanding} row={y}");
                assert_eq!(buf[row + stride - 1], right, "expansion={expanding} row={y}");
            }

            c.compose(&mut buf, 1, true, at + Duration::from_millis(140));
            assert_eq!(buf, new, "expansion={expanding} must settle on the destination frame");
            assert_eq!(c.motion.transition.rail_edge, None);
            assert!(!c.motion.folding());
            assert!(!c.motion.sliding());
            assert_eq!(c.motion.deadline(), None);
        }
    }

    #[test]
    fn rail_mid_frame_keeps_left_icons_and_translates_the_pane_horizontally() {
        const COMPACT: i32 = 44;
        const OPEN: i32 = 220;
        const W: i32 = 300;
        const H: i32 = 6;
        let old: fn(i32, i32) -> u32 = |x, y| 0x100000 | (y as u32) << 10 | x as u32;
        let new: fn(i32, i32) -> u32 = |x, y| 0x700000 | (y as u32) << 10 | x as u32;
        for expanding in [true, false] {
            let mut c = Canvas::new();
            c.start(W as u32, H as u32, 1.);
            for y in 0..H {
                for x in 0..W {
                    c.rect(x, y, 1, 1, old(x, y));
                }
            }
            c.slide_rail(COMPACT, OPEN, expanding);
            let at = c.motion.transition.change.as_ref().unwrap().start;
            c.start(W as u32, H as u32, 1.);
            for y in 0..H {
                for x in 0..W {
                    c.rect(x, y, 1, 1, new(x, y));
                }
            }
            let mut buf = vec![0; (W * H) as usize];
            c.compose(&mut buf, 0, false, at);
            c.compose(&mut buf, 1, true, at + Duration::from_millis(70));
            let edge = if expanding { 176 } else { 88 };
            let wide = if expanding { new } else { old };
            let narrow = if expanding { old } else { new };
            for y in 0..H {
                let row = (y * W) as usize;
                let at_x = |x: i32| buf[row + x as usize];
                let icon = if expanding { new(22, y) } else { old(22, y) };
                assert_eq!(at_x(22), resolve(icon), "expansion={expanding} y={y}");
                for x in [edge - 10, edge - 1] {
                    assert_eq!(at_x(x), resolve(wide(x + OPEN - edge, y)), "expansion={expanding} wide x={x} y={y}",);
                }
                for x in [edge, edge + 8, W - 1] {
                    assert_eq!(
                        at_x(x),
                        resolve(narrow(COMPACT + x - edge, y)),
                        "expansion={expanding} narrow x={x} y={y}",
                    );
                }
            }
        }
    }

    #[test]
    fn reversing_a_rail_mid_slide_continues_from_the_presented_edge() {
        const COMPACT: i32 = 44;
        const OPEN: i32 = 220;
        const W: i32 = 360;
        const H: i32 = 20;
        let mut c = Canvas::new();
        let (old_ink, new_ink) = (WARN, MINT);
        c.start(W as u32, H as u32, 1.);
        c.rect(0, 0, W, H, old_ink);
        c.rect(0, 4, W, 2, WHITE);
        c.slide_rail(COMPACT, OPEN, true);
        let at = c.motion.transition.change.as_ref().unwrap().start;
        c.start(W as u32, H as u32, 1.);
        c.rect(0, 0, W, H, new_ink);
        c.rect(0, 4, W, 2, WHITE);
        let mut buf = vec![0; (W * H) as usize];
        c.compose(&mut buf, 0, false, at);
        c.compose(&mut buf, 1, true, at + Duration::from_millis(70));
        assert_eq!(buf[175], resolve(new_ink));
        assert_eq!(buf[176], resolve(old_ink));

        c.slide_rail(COMPACT, OPEN, false);
        let reversed = c.motion.transition.change.as_ref().unwrap().start;
        c.start(W as u32, H as u32, 1.);
        c.rect(0, 0, W, H, old_ink);
        c.rect(0, 4, W, 2, WHITE);
        let mut dest = vec![0; (W * H) as usize];
        c.copy_to(&mut dest);
        let mut after = vec![0; (W * H) as usize];
        c.compose(&mut after, 0, false, reversed);
        assert_eq!(after, buf, "reversal must continue from the edge already presented");
        c.compose(&mut after, 1, true, reversed + Duration::from_millis(70));
        assert_eq!(after[76], resolve(new_ink));
        assert_eq!(after[77], resolve(old_ink));
        c.compose(&mut after, 1, true, reversed + Duration::from_millis(140));
        assert_eq!(after, dest);
        assert_eq!(c.motion.deadline(), None);
        assert!(!c.motion.sliding());
    }

    #[test]
    fn rail_slide_expands_only_for_expansion() {
        const COMPACT: i32 = 44;
        const OPEN: i32 = 220;
        let mut c = Canvas::new();
        c.start(360, 40, 1.);
        c.rect(0, 0, 360, 40, MINT);
        c.slide_rail(COMPACT, OPEN, true);
        assert!(c.motion.expanding_rail());
        assert!(c.motion.folding());
        c.slide_rail(COMPACT, OPEN, false);
        assert!(!c.motion.expanding_rail());
        assert!(c.motion.folding());
    }

    #[test]
    fn rail_slide_reaches_the_destination_only_at_the_end() {
        const COMPACT: i32 = 44;
        const OPEN: i32 = 180;
        const W: i32 = 320;
        const H: i32 = 20;
        for expanding in [true, false] {
            let mut c = Canvas::new();
            c.start(W as u32, H as u32, 1.);
            c.rect(0, 0, W, H, MINT);
            c.slide_rail(COMPACT, OPEN, expanding);
            let at = c.motion.transition.change.as_ref().unwrap().start;
            let mut buf = vec![0; (W * H) as usize];
            c.compose(&mut buf, 0, false, at + Duration::from_millis(139));
            assert!(c.motion.folding(), "expansion={expanding}");
            assert_ne!(
                c.motion.transition.rail_edge,
                Some(if expanding { OPEN } else { COMPACT }),
                "expansion={expanding}"
            );
            c.compose(&mut buf, 1, true, at + Duration::from_millis(140));
            assert!(!c.motion.folding(), "expansion={expanding}");
            assert_eq!(c.motion.transition.rail_edge, None);
        }
    }

    #[test]
    fn reduced_motion_skips_both_rail_directions() {
        let mut style = appearance();
        style.reduce_motion = true;
        apply(style);
        const COMPACT: i32 = 44;
        const OPEN: i32 = 220;
        const W: i32 = 320;
        const H: i32 = 60;
        for expanding in [true, false] {
            let mut c = Canvas::new();
            c.start(W as u32, H as u32, 1.);
            c.rect(0, 0, W, H, MINT);
            c.slide_rail(COMPACT, OPEN, expanding);
            assert!(!c.motion.sliding());
            assert!(!c.motion.folding());
            c.start(W as u32, H as u32, 1.);
            c.rect(0, 0, W, H, WHITE);
            let mut buf = vec![0; (W * H) as usize];
            c.compose(&mut buf, 0, false, Instant::now());
            assert!(buf.iter().all(|p| *p == resolve(WHITE)));
            assert_eq!(c.motion.deadline(), None);
            assert_eq!(c.deadline(), None);
        }
    }

    #[test]
    fn rail_slide_is_skipped_when_the_scaled_canvas_is_narrower_than_open() {
        const COMPACT: i32 = 44;
        const OPEN: i32 = 220;
        const W: i32 = 200;
        const H: i32 = 40;
        let scale = 1.5f32;
        let (fw, fh) = ((W as f32 * scale) as u32, (H as f32 * scale) as u32);
        let mut c = Canvas::new();
        c.start(fw, fh, scale);
        c.rect(0, 0, W, H, MINT);
        c.slide_rail(COMPACT, OPEN, true);
        assert!(!c.motion.sliding());
        assert!(!c.motion.folding());
        c.start(fw, fh, scale);
        c.rect(0, 0, W, H, WHITE);
        let mut buf = vec![0; (fw * fh) as usize];
        c.compose(&mut buf, 0, false, Instant::now());
        assert!(buf.iter().all(|p| *p == resolve(WHITE)));
        assert_eq!(c.motion.deadline(), None);
    }
}
