use super::{Chrome, ICONS, MIN_DOCK_WIDTH, OPEN, Page, Settings, content, rect};
use crate::{paint::*, ui::Area};
use std::time::Instant;

const MIN_OPEN: i32 = 132;
const MAX_OPEN: i32 = 360;

struct Drag {
    start: i32,
    width: i32,
    next: i32,
    y: i32,
}

pub(super) struct Width {
    // Window, width and drag all use desktop logical pixels. Only the page
    // origin needs converting to zoomed layout coordinates.
    pub zoom: f32,
    pub window: i32,
    pub current: i32,
    pub open: i32,
    drag: Option<Drag>,
    live: bool,
}

impl Default for Width {
    fn default() -> Self {
        Self { zoom: 1., window: 0, current: 0, open: OPEN, drag: None, live: false }
    }
}

impl Width {
    pub fn page(&self, value: i32) -> i32 {
        (value as f32 / self.zoom).round() as i32
    }

    fn limit(window: i32) -> i32 {
        (window - 340).clamp(MIN_OPEN, MAX_OPEN)
    }
}

impl Chrome {
    pub(in crate::shell) fn rail_point(&self, (x, y): (i32, i32)) -> (i32, i32) {
        let logical = |v: i32| ((v as f32 + 0.5) * self.width.zoom).floor() as i32;
        (logical(x), logical(y))
    }

    pub(in crate::shell) fn zoom(&mut self, percent: u16) {
        let zoom = f32::from(percent) / 100.;
        if zoom != self.width.zoom {
            self.cancel_width();
            self.width.zoom = zoom;
        }
    }

    fn geometry(&self, c: &Canvas, page: Page, settings: &Settings) -> (i32, i32, i32) {
        let state = &self.width;
        let window = (c.frame.width() as f32 / (c.scale / state.zoom)).round() as i32;
        let limit = Width::limit(window);
        let open = settings.prefs().sidebar_width.map_or(OPEN, i32::from).clamp(MIN_OPEN, limit);
        let width = match content(window, c.height(), page, settings.fold()).x {
            OPEN => open,
            other => other,
        };
        // Reflow a native page live. A guest or split only gets its final
        // geometry on release, with a guide at the proposed edge meanwhile.
        let width = if state.live
            && !page.guest()
            && state.window == window
            && width > ICONS
            && let Some(drag) = &state.drag
        {
            drag.next.max(MIN_OPEN)
        } else {
            width
        };
        (window, open, width)
    }

    fn page_area(&self, c: &Canvas, width: i32) -> Area {
        let x = self.width.page(width);
        rect(x, 0, c.width() - x, c.height())
    }

    pub(in crate::shell) fn content(&self, c: &Canvas, page: Page, settings: &Settings) -> Area {
        self.page_area(c, self.geometry(c, page, settings).2)
    }

    pub fn layout(&mut self, c: &mut Canvas, page: Page, settings: &Settings) -> Area {
        let (window, open, width) = self.geometry(c, page, settings);
        if window != self.width.window {
            self.cancel_width();
        }
        self.width.window = window;
        self.width.open = open;
        self.width.current = width;
        let area = self.page_area(c, width);
        self.area = Some(area);
        area
    }

    pub(in crate::shell) fn live_width(&mut self, live: bool) {
        self.width.live = live;
    }

    pub(in crate::shell) fn resizing(&self) -> bool {
        self.width.drag.is_some()
    }

    pub(in crate::shell) fn edge_hit(&self, cursor: (i32, i32)) -> bool {
        let x = self.rail_point(cursor).0;
        let width = self.width.current;
        !self.menu && self.width.window >= MIN_DOCK_WIDTH && width > 0 && (width - 5..width + 2).contains(&x)
    }

    pub(in crate::shell) fn begin_width(&mut self, cursor: (i32, i32)) {
        let (start, y) = self.rail_point(cursor);
        let width = self.width.current;
        self.width.drag = Some(Drag { start, y, width, next: width });
    }

    pub(in crate::shell) fn drag_width(&mut self, cursor: (i32, i32)) {
        let (x, y) = self.rail_point(cursor);
        let max = Width::limit(self.width.window);
        if let Some(drag) = &mut self.width.drag {
            let width = drag.width + x - drag.start;
            drag.next = if width < (MIN_OPEN + ICONS) / 2 { ICONS } else { width.clamp(MIN_OPEN, max) };
            drag.y = y;
        }
    }

    pub(in crate::shell) fn finish_width(&mut self, settings: &mut Settings) {
        if let Some(drag) = self.width.drag.take()
            && drag.next != drag.width
        {
            let collapse = drag.next == ICONS;
            settings.resize_sidebar((!collapse).then_some(drag.next as u16));
            if settings.fold() == Some(collapse) && (collapse || drag.width == ICONS) {
                self.width.open = if collapse { self.width.current } else { drag.next };
                self.fold = Some((collapse, Instant::now()));
            }
        }
    }

    pub(in crate::shell) fn cancel_width(&mut self) {
        self.width.drag = None;
    }

    pub(super) fn draw_edge(&self, c: &mut Canvas) {
        let width = self.width.current;
        if self.menu || self.width.window < MIN_DOCK_WIDTH || width == 0 {
            return;
        }
        let h = c.height();
        let hot = c.target(rect(width - 5, 0, 7, h)) != Feedback::Idle;
        if let Some(drag) = &self.width.drag {
            let x = drag.next;
            c.rect(x - 1, 0, 2, h, MINT);
            let y = (drag.y - 34).clamp(6, h - 30);
            let left = if x == ICONS { x + 8 } else { x - 68 };
            let label = if x == ICONS { "Icons".into() } else { format!("{x} px") };
            let rect = rect(left, y, 60, 24);
            c.rounded(left, y, rect.w, rect.h, 6, PANEL);
            c.outline(rect, 6, MINT);
            c.text(left + (rect.w - c.measure(12, &label)) / 2, y + 16, 12, MINT, &label, rect.w);
        } else if hot {
            c.rect(width - 1, 0, 1, h, MINT);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::chrome::Action;

    fn rendered_sidebar_width(c: &Canvas) -> i32 {
        let bg = c.frame.pixel(c.frame.width() - 1, 0).unwrap();
        let y = c.frame.height() / 2;
        (0..c.frame.width())
            .rev()
            .find_map(|x| (c.frame.pixel(x, y).unwrap() != bg).then_some(x as i32 + 1))
            .unwrap_or(0)
    }

    fn cursor_for(chrome: &Chrome, (x, y): (i32, i32)) -> (i32, i32) {
        let zoom = chrome.width.zoom;
        let find = |target: i32, horizontal: bool| {
            let start = (target as f32 / zoom).round() as i32;
            for step in 0..8 {
                for candidate in [start - step, start + step] {
                    if candidate < 0 {
                        continue;
                    }
                    let point = if horizontal { (candidate, 0) } else { (0, candidate) };
                    let mapped = chrome.rail_point(point);
                    let value = if horizontal { mapped.0 } else { mapped.1 };
                    if value == target {
                        return candidate;
                    }
                }
            }
            panic!("no zoomed pointer maps to logical coordinate {target} at zoom {zoom}");
        };
        (find(x, true), find(y, false))
    }

    #[test]
    fn sidebar_renders_at_desktop_width_across_page_zoom_and_dpi() {
        assert_eq!(OPEN, 180);
        let settings = Settings::isolated();
        let browser = crate::browser::sidebar::fixture(0);
        let mut canvas = Canvas::new();
        for (logical_w, logical_h, dpi) in [(1600, 1000, 1.6_f32), (2580, 1080, 1.333_f32)] {
            let frame_w = (logical_w as f32 * dpi).round() as u32;
            let frame_h = (logical_h as f32 * dpi).round() as u32;
            let mut edges = Vec::new();
            for percent in [100_u16, 125, 150] {
                let zoom = f32::from(percent) / 100.;
                let scale = dpi * zoom;
                canvas.start(frame_w, frame_h, scale);
                let mut chrome = Chrome::default();
                chrome.zoom(percent);
                let area = chrome.layout(&mut canvas, Page::Code, &settings);
                assert_eq!(chrome.width.window, logical_w);
                assert_eq!(chrome.width.current, OPEN);
                assert_eq!(area.x, (OPEN as f32 / zoom).round() as i32);
                assert_eq!(chrome.content(&canvas, Page::Code, &settings), area);
                assert_eq!(canvas.scale, scale);
                let physical_page = area.x as f32 * canvas.scale;
                assert!((physical_page - OPEN as f32 * dpi).abs() < 1.0);
                chrome.draw(&mut canvas, area, Page::Code, &settings, &browser);
                assert_eq!(canvas.scale, scale);
                let rendered = rendered_sidebar_width(&canvas);
                let expected = (OPEN as f32 * dpi).round() as i32;
                assert_eq!(rendered, expected, "percent {percent}, dpi {dpi}");
                assert_eq!(rendered, (chrome.width.current as f32 * dpi).round() as i32);
                edges.push(rendered);
            }
            assert!(edges.windows(2).all(|pair| pair[0] == pair[1]));
        }
    }

    #[test]
    fn dragged_width_and_hits_follow_desktop_pixels_under_zoom() {
        let mut settings = Settings::isolated();
        let browser = crate::browser::sidebar::fixture(0);
        let dpi = 1.6_f32;
        let frame_w = (1600_f32 * dpi).round() as u32;
        let frame_h = (1000_f32 * dpi).round() as u32;
        let mut canvas = Canvas::new();
        for percent in [125_u16, 150] {
            let zoom = f32::from(percent) / 100.;
            let scale = dpi * zoom;
            canvas.start(frame_w, frame_h, scale);
            let mut chrome = Chrome::default();
            chrome.zoom(percent);
            let area = chrome.layout(&mut canvas, Page::Hosts, &settings);
            assert_eq!(area.x, (OPEN as f32 / zoom).round() as i32);
            chrome.live_width(true);

            let edge = cursor_for(&chrome, (OPEN, 500));
            assert_eq!(chrome.rail_point(edge), (OPEN, 500));
            assert!(chrome.edge_hit(edge));
            chrome.begin_width(edge);
            assert!(chrome.resizing());
            chrome.drag_width(cursor_for(&chrome, (240, 500)));
            let area = chrome.layout(&mut canvas, Page::Hosts, &settings);
            assert_eq!(chrome.width.current, 240);
            assert_eq!(area.x, (240_f32 / zoom).round() as i32);
            assert!(chrome.edge_hit(cursor_for(&chrome, (240, 500))));
            assert!(!chrome.edge_hit(cursor_for(&chrome, (OPEN, 500))));
            chrome.cancel_width();
            assert!(!chrome.resizing());
            chrome.draw(&mut canvas, area, Page::Hosts, &settings, &browser);
            let rendered = rendered_sidebar_width(&canvas);
            assert_eq!(rendered, (240_f32 * dpi).round() as i32);
            assert_eq!(rendered, (chrome.width.current as f32 * dpi).round() as i32);
            let search = cursor_for(&chrome, (228, 68));
            assert_eq!(chrome.hit(search), Some(&Action::Search));

            chrome.begin_width(cursor_for(&chrome, (240, 500)));
            chrome.drag_width(cursor_for(&chrome, (420, 500)));
            assert_eq!(chrome.width.drag.as_ref().unwrap().next, MAX_OPEN);
            let area = chrome.layout(&mut canvas, Page::Hosts, &settings);
            assert_eq!(chrome.width.current, MAX_OPEN);
            assert_eq!(area.x, (MAX_OPEN as f32 / zoom).round() as i32);
            chrome.cancel_width();
            chrome.draw(&mut canvas, area, Page::Hosts, &settings, &browser);
            assert_eq!(rendered_sidebar_width(&canvas), (MAX_OPEN as f32 * dpi).round() as i32);
            assert_eq!(chrome.hit(cursor_for(&chrome, (348, 68))), Some(&Action::Search));

            chrome.begin_width(cursor_for(&chrome, (MAX_OPEN, 500)));
            chrome.drag_width(cursor_for(&chrome, (60, 500)));
            assert_eq!(chrome.width.drag.as_ref().unwrap().next, ICONS);
            chrome.cancel_width();
            assert!(!chrome.resizing());
            let area = chrome.layout(&mut canvas, Page::Hosts, &settings);
            assert_eq!(chrome.width.current, OPEN);
            assert_eq!(area.x, (OPEN as f32 / zoom).round() as i32);

            chrome.begin_width(cursor_for(&chrome, (OPEN, 500)));
            chrome.finish_width(&mut settings);
            assert!(!chrome.resizing());
            assert_eq!(settings.prefs().sidebar_width, None);
        }
    }

    #[test]
    fn icon_only_rail_keeps_desktop_width_under_zoom() {
        let settings = Settings::isolated();
        let browser = crate::browser::sidebar::fixture(0);
        let dpi = 1.6_f32;
        let frame_w = (800_f32 * dpi).round() as u32;
        let frame_h = (1000_f32 * dpi).round() as u32;
        let mut edges = Vec::new();
        let mut canvas = Canvas::new();
        for percent in [100_u16, 125, 150] {
            let zoom = f32::from(percent) / 100.;
            let scale = dpi * zoom;
            canvas.start(frame_w, frame_h, scale);
            let mut chrome = Chrome::default();
            chrome.zoom(percent);
            let area = chrome.layout(&mut canvas, Page::Code, &settings);
            assert_eq!(chrome.width.current, ICONS);
            assert_eq!(area.x, chrome.width.page(ICONS));
            let physical_page = area.x as f32 * canvas.scale;
            assert!((physical_page - ICONS as f32 * dpi).abs() < 1.0);
            chrome.draw(&mut canvas, area, Page::Code, &settings, &browser);
            let rendered = rendered_sidebar_width(&canvas);
            assert_eq!(rendered, (ICONS as f32 * dpi).round() as i32);
            assert_eq!(rendered, (chrome.width.current as f32 * dpi).round() as i32);
            assert_eq!(chrome.hit(cursor_for(&chrome, (20, 24))), Some(&Action::Toggle));
            edges.push(rendered);
        }
        assert!(edges.windows(2).all(|pair| pair[0] == pair[1]));
    }

    #[test]
    fn shell_zoom_updates_chrome_and_keeps_sidebar_desktop_width() {
        let root = std::env::temp_dir().join(format!("sidebar-shell-zoom-{}", std::process::id()));
        let config =
            crate::shell::Config { root: root.clone(), hub: String::new(), code: None, bots: None, stdin: false };
        let mut shell = crate::shell::Shell::new_isolated(config, std::sync::Arc::new(|_| true));
        shell.set_zoom_percent(150, 175);
        assert_eq!(shell.chrome.width.zoom, 1.5);
        let mut canvas = Canvas::new();
        canvas.start(2560, 1600, 1.6 * 1.5);
        let area = shell.chrome.layout(&mut canvas, Page::Code, &shell.settings);
        assert_eq!(shell.chrome.width.current, OPEN);
        assert_eq!(area.x, (OPEN as f32 / 1.5).round() as i32);
        let browser = crate::browser::sidebar::fixture(0);
        shell.chrome.draw(&mut canvas, area, Page::Code, &shell.settings, &browser);
        assert_eq!(rendered_sidebar_width(&canvas), (OPEN as f32 * 1.6).round() as i32);
        drop(shell);
        let _ = std::fs::remove_dir_all(root);
    }
}
