//! A pane owns navigation, outstanding requests and editor focus. The screen
//! registry owns the actual documents, including their scroll positions.
use super::*;
use std::mem::swap;

const GAP: i32 = 8;
const CLOSE: i32 = 24;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Command {
    Focus,
    Swap,
    Full,
    Close,
}

pub(super) const COMMANDS: [(Command, &str, &str, &str); 4] = [
    (Command::Focus, "focus", "Focus other pane", "F8"),
    (Command::Swap, "swap", "Swap sides", ""),
    (Command::Full, "full", "Make pane full", "Ctrl+\\"),
    (Command::Close, "close", "Close pane", "Ctrl+Shift+W"),
];

#[derive(Clone, Copy)]
struct Menu {
    area: Area,
    // A header menu addresses the clicked pane, even if the other has focus.
    close_right: Option<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    pub sides: [Area; 2],
    pub bar: Area,
}

impl Layout {
    pub fn new(area: Area, ratio: u16) -> Self {
        let width = (area.w - GAP).max(2);
        let min = 320.min(width / 2);
        let left = (width * i32::from(ratio.clamp(100, 900)) / 1000).clamp(min, width - min);
        let bar = Area { x: area.x + left, w: GAP, ..area };
        Self { sides: [Area { w: left, ..area }, Area { x: bar.x + GAP, w: width - left, ..area }], bar }
    }

    pub fn ratio(area: Area, x: i32) -> u16 {
        (((x - area.x - GAP / 2) * 1000) / (area.w - GAP).max(1)).clamp(100, 900) as u16
    }

    pub fn draw(self, c: &mut Canvas, right: bool, resizing: bool) {
        let b = self.bar;
        c.rect(b.x, b.y, b.w, b.h, BG);
        c.rect(b.x + if right { GAP - 2 } else { 0 }, b.y, 2, b.h, EDGE);
        let active = self.sides[usize::from(right)];
        if active.y > 0 {
            c.rect(active.x, active.y - 2, active.w, 2, MINT);
        } else {
            // Code extends to the window edge. Keep the mark off guest pixels.
            c.rect(b.x + if right { GAP - 2 } else { 0 }, b.y, 2, (b.h / 5).min(128), MINT);
        }
        let mid = b.y + b.h / 2;
        for y in [mid - 7, mid, mid + 7] {
            c.circle(b.x + GAP / 2, y, 1.5, if resizing { MINT } else { SUB });
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PageRef {
    Child(chrome::Child),
    Page(Page),
    Tab(u64),
}

impl PageRef {
    pub fn action(action: &Action) -> Option<Self> {
        match action {
            Action::Child(child) => Some(Self::Child(*child)),
            Action::Go(page) if *page != Page::Settings => Some(Self::Page(*page)),
            Action::Tab(id) | Action::Close(id) | Action::Pin(_, Some(id)) => Some(Self::Tab(*id)),
            _ => None,
        }
    }

    fn route(self) -> Option<Route> {
        Some(match self {
            Self::Child(child) => child.route()?,
            Self::Page(page) => page.into(),
            Self::Tab(id) => Route { page: Page::Browser, query: format!("tab={id}") },
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DropZone {
    Side(bool),
    Replace,
}

fn drop_zone(area: Area, (x, y): (i32, i32)) -> Option<DropZone> {
    if !area.contains(x, y) {
        return None;
    }
    let offset = x - area.x;
    Some(if (offset * 2 - area.w).abs() <= area.w / 5 {
        DropZone::Replace
    } else {
        DropZone::Side(offset * 2 > area.w)
    })
}

pub(super) struct Pane {
    pub route: Route,
    pub scope: Scope,
    history: Vec<Route>,
    in_flight: usize,
    focused: bool,
    visible: bool,
    refresh: Option<Instant>,
    slow: bool,
}

impl Pane {
    pub fn new(page: Page) -> Self {
        Self {
            route: page.into(),
            scope: Scope::default(),
            history: vec![],
            in_flight: 0,
            focused: false,
            visible: false,
            refresh: None,
            slow: false,
        }
    }
}

#[derive(Default)]
pub(super) struct Panes {
    pub other: Option<Pane>,
    // Hosts and Workloads normally share one View. Only a pair needs two.
    pub fleet: Option<Box<crate::view::View>>,
    pub right: bool,
    pub ratio: Option<u16>,
    pub drag: Option<PageRef>,
    preview: Option<DropZone>,
    resize: Option<i32>,
    menu: Option<Menu>,
    // Hit test only the control that made it into the last frame.
    pub close: Option<(bool, Area)>,
}

impl Shell {
    pub(super) fn other_page(&self) -> Option<Page> {
        self.panes.other.as_ref().map(|p| p.route.page)
    }

    // Use the ordinary screen implementation for either pane. A temporary
    // exchange for a timer, draw or reply never changes keyboard ownership.
    pub(super) fn exchange(&mut self) {
        let Some(other) = self.panes.other.as_mut() else { return };
        if let Some(view) = &mut self.panes.fleet {
            swap(&mut self.screens.fleet, view);
        }
        swap(&mut self.route, &mut other.route);
        swap(&mut self.history, &mut other.history);
        swap(&mut self.scope, &mut other.scope);
        swap(&mut self.in_flight, &mut other.in_flight);
        swap(&mut self.focused, &mut other.focused);
        swap(&mut self.page_visible, &mut other.visible);
        swap(&mut self.refresh_at, &mut other.refresh);
        swap(&mut self.slow_polls, &mut other.slow);
        self.panes.right = !self.panes.right;
    }

    pub(super) fn with_other<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> Option<T> {
        self.panes.other.as_ref()?;
        self.exchange();
        let value = f(self);
        self.exchange();
        Some(value)
    }

    pub(super) fn sync_fleet_views(&mut self) {
        let both = self.route.page.fleet() && self.other_page().is_some_and(Page::fleet);
        if both && self.panes.fleet.is_none() {
            self.panes.fleet = Some(Box::new(std::mem::take(&mut self.screens.fleet)));
        } else if !both && let Some(other) = self.panes.fleet.take() {
            self.screens.fleet = *other;
        }
    }

    fn tabs(&self) -> Option<[u64; 2]> {
        (self.route.page == Page::Browser && self.panes.other.is_none())
            .then(|| self.host.browser.visible_pair())
            .flatten()
    }

    pub(super) fn split(&self) -> bool {
        self.panes.other.is_some() || self.tabs().is_some()
    }

    fn active_right(&self) -> bool {
        self.tabs().map_or(self.panes.right, |ids| Some(ids[1]) == self.host.browser.active_tab())
    }

    pub(super) fn layout(&self, area: Area) -> Layout {
        Layout::new(area, self.panes.ratio.unwrap_or(500))
    }

    fn bar(&self) -> Option<Area> {
        if self.tabs().is_some() {
            self.host.browser.divider()
        } else {
            self.panes.other.as_ref()?;
            Some(self.layout(self.chrome.area?).bar)
        }
    }

    pub(super) fn over_other(&self) -> bool {
        self.panes.other.is_some()
            && self.chrome.area.is_some_and(|area| {
                self.layout(area).sides[usize::from(!self.panes.right)].contains(self.cursor.0, self.cursor.1)
            })
    }

    pub(super) fn sidebar_side(&self, action: &Action) -> Option<bool> {
        if !self.split() {
            return None;
        }
        let item = match action {
            Action::Expand(page) => PageRef::Page(*page),
            _ => PageRef::action(action)?,
        };
        if let PageRef::Tab(id) = item {
            if let Some(pair) = self.tabs() {
                return pair.iter().position(|tab| *tab == id).map(|i| i == 1);
            }
            if self.host.browser.active_tab() != Some(id) {
                return None;
            }
        }
        let page = item.route()?.page;
        if let PageRef::Child(child) = item
            && chrome::Child::current(&self.screens, page) != Some(child)
        {
            return None;
        }
        let active = self.active_right();
        let sides = [(Some(self.route.page), active), (self.other_page(), !active)];
        // Prefer an exact page when a parent and its child are both visible.
        if let Some((_, right)) = sides.iter().find(|(p, _)| *p == Some(page)) {
            return Some(*right);
        }
        if !matches!(item, PageRef::Page(_)) {
            return None;
        }
        sides.into_iter().find_map(|(candidate, right)| {
            let p = candidate?;
            (p.section() == page || p == Page::LocalModels && page == Page::Agents).then_some(right)
        })
    }

    pub(super) fn close_pane(&mut self, right: bool) {
        if self.split() {
            if self.active_right() == right {
                self.focus_other();
            }
            self.make_full();
        }
    }

    pub(super) fn pane_command(&mut self, command: Command) {
        self.panes.menu = None;
        if !self.split() {
            return;
        }
        match command {
            Command::Focus => self.focus_other(),
            Command::Swap => self.swap_sides(),
            Command::Full => self.make_full(),
            Command::Close => self.close_pane(self.active_right()),
        }
    }

    // Use the actual post-toolbar divider for a pair of web tabs. This
    // also keeps the buttons aligned after a fractional-scale resize.
    fn hovered_pane(&self, area: Area) -> Option<(bool, Area, Page)> {
        let (x, y) = self.cursor;
        if !area.contains(x, y) || self.panes.drag.is_some() || self.panes.resize.is_some() || self.panes.menu.is_some()
        {
            return None;
        }
        let bar = self.bar()?;
        let right = x >= bar.x + bar.w;
        let edge = if right { bar.x + bar.w } else { area.x };
        let end = if right { area.x + area.w } else { bar.x };
        if x >= end {
            return None;
        }
        let page =
            if self.tabs().is_some() || right == self.panes.right { self.route.page } else { self.other_page()? };
        Some((right, Area { x: edge, y: bar.y, w: end - edge, h: bar.h }, page))
    }

    fn paint_close(&mut self, c: &mut Canvas, area: Area) {
        let Some((right, pane, page)) = self.hovered_pane(area) else { return };
        let head = if page.guest() { BAR } else { chrome::head(area.h) };
        let mut button = Area { x: pane.x + pane.w - CLOSE - 6, y: pane.y + (head - CLOSE) / 2, w: CLOSE, h: CLOSE };
        // Native toolbars can end in actions (Notes modes, Home refresh).
        // Leave those hits intact and use the margin below the strip.
        if !page.guest() && c.overlaps_control(button) {
            button.y = pane.y + head + 6;
        }
        self.panes.close = Some((right, button));
        let Area { x, y, w, h } = button;
        c.rounded(x, y, w, h, 6, crate::popup::surface());
        c.outline(button, 6, mix(PANEL, WHITE, 0.22));
        let hot = c.control(button, 6) != Feedback::Idle;
        c.icon(Icon::Close, x + w / 2, y + h / 2, 16, if hot { WHITE } else { SUB });
    }

    pub(super) fn focus_other(&mut self) {
        self.panes.menu = None;
        self.pending_g = None;
        self.focus_id = self.focus_id.wrapping_add(1);
        self.redraw = true;
        if let Some(pair) = self.tabs() {
            self.host.browser.switch_tab(pair[usize::from(!self.active_right())]);
            self.host.drain_browser_commands();
        } else if self.panes.other.is_some() {
            self.exchange();
            self.host.pane_focus(self.route.page, self.focused);
        }
    }

    fn swap_sides(&mut self) {
        if let Some([a, b]) = self.tabs() {
            self.host.browser.set_pair(Some([b, a]));
        } else {
            self.panes.right = !self.panes.right;
        }
        self.redraw = true;
    }

    pub(super) fn make_full(&mut self) {
        self.panes.menu = None;
        self.panes.close = None;
        if self.tabs().is_some() {
            self.host.browser.set_pair(None);
        } else if let Some(page) = self.other_page() {
            self.with_other(|s| {
                s.visibility(false);
                s.retire_requests();
            });
            self.panes.other = None;
            self.panes.fleet = None;
            if page.guest() && !self.route.page.guest() {
                self.host.leave();
            }
            self.host.browser.single_pane(false);
            if self.tabs().is_some() {
                self.host.browser.set_pair(None);
            }
        }
        self.redraw = true;
    }

    pub(super) fn open_beside(&mut self, item: PageRef) {
        self.open_split(item, !self.split() || !self.active_right());
    }

    fn open_split(&mut self, item: PageRef, right: bool) {
        let Some(route) = item.route() else { return };
        if self.login.is_some() || !self.available(route.page) || self.route.page == Page::Settings {
            return;
        }
        if self.overlay() {
            self.close_overlay();
        }
        if self.split() && self.active_right() == right {
            self.focus_other();
        }
        if route.page == self.route.page {
            if let PageRef::Tab(id) = item
                && let Some(current) = self.host.browser.active_tab()
                && current != id
            {
                let pair = if right { [current, id] } else { [id, current] };
                if self.host.browser.can_pair(pair) {
                    self.make_full();
                    self.host.browser.set_pair(Some(pair));
                    self.host.browser.switch_tab(id);
                    self.host.drain_browser_commands();
                }
            } else {
                if self.split() {
                    self.swap_sides();
                }
                if let PageRef::Child(child) = item {
                    self.action(Action::Child(child));
                }
            }
            return;
        }
        if self.other_page() == Some(route.page) {
            self.focus_other();
            match item {
                PageRef::Tab(id) => {
                    self.host.browser.switch_tab(id);
                    self.host.drain_browser_commands();
                }
                PageRef::Child(child) => self.action(Action::Child(child)),
                _ => {}
            }
            return;
        }
        self.make_full();
        self.host.browser.single_pane(true);
        self.panes.other = Some(Pane::new(route.page));
        self.exchange();
        self.panes.right = right;
        self.route = route;
        self.enter_route(true, true);
        self.host.pane_focus(self.route.page, self.focused);
    }

    fn drop_right(&self) -> bool {
        self.bar().is_some_and(|bar| self.cursor.0 >= bar.x + GAP / 2)
    }

    fn drop_page(&mut self, item: PageRef, zone: DropZone) {
        match zone {
            DropZone::Side(right) => self.open_split(item, right),
            DropZone::Replace if self.tabs().is_some() => self.open_split(item, self.drop_right()),
            DropZone::Replace => {
                if self.over_other() {
                    self.focus_other();
                }
                if let Some(route) = item.route() {
                    self.navigate(route, true, true);
                }
            }
        }
    }

    pub(super) fn divider_cursor(&self) -> bool {
        self.panes.resize.is_some() || self.bar().is_some_and(|b| b.contains(self.cursor.0, self.cursor.1))
    }

    pub(super) fn cancel_pane_input(&mut self) -> bool {
        let active = self.panes.menu.is_some() || self.panes.drag.is_some() || self.panes.resize.is_some();
        if active {
            if self.tabs().is_some() && self.panes.resize.is_some() {
                self.host.browser.finish_resize();
            }
            self.panes.resize = None;
            self.panes.menu = None;
            self.panes.drag = None;
            self.panes.preview = None;
            self.chrome.drag = None;
            self.chrome.drop_y = None;
            self.redraw = true;
        }
        active
    }

    pub(super) fn pane_event(&mut self, event: &WindowEvent) -> bool {
        use WindowEvent::*;
        let (x, y) = self.cursor;
        if matches!(event, Focused(false)) {
            self.cancel_pane_input();
            return false;
        }
        let Some(area) = self.chrome.area else { return false };
        let press = matches!(event, MouseInput { state: ElementState::Pressed, .. });
        let release = matches!(event, MouseInput { state: ElementState::Released, button: MouseButton::Left, .. });
        let motion = matches!(event, CursorMoved { .. } | CursorLeft { .. });
        if let Some(item) = self.panes.drag {
            let target = drop_zone(area, self.cursor);
            if motion {
                self.redraw |= self.panes.preview != target;
                self.panes.preview = target;
                if target.is_some() {
                    self.chrome.drop_y = None;
                    return true;
                }
            }
            if release {
                self.panes.drag = None;
                self.panes.preview = None;
                self.redraw = true;
                if let Some(zone) = target {
                    self.chrome.drag = None;
                    self.chrome.drop_y = None;
                    self.drop_page(item, zone);
                    return true;
                }
                if self.chrome.drag.is_none() {
                    if let Some(action) = self.chrome.hit(self.cursor)
                        && PageRef::action(action) == Some(item)
                    {
                        self.action(action.clone());
                    }
                    return true;
                }
            }
        }
        if self.login.is_some() || self.overlay() || self.route.page == Page::Settings || self.host.basic_prompt() {
            return false;
        }
        if let Some(Menu { area: menu, close_right }) = self.panes.menu {
            if press {
                self.panes.menu = None;
                self.redraw = true;
                let row = y - menu.y - 6;
                if menu.contains(x, y) && row >= 0 && y < menu.y + menu.h - 6 {
                    if let Some(right) = close_right {
                        self.close_pane(right);
                    } else if let Some(&(command, ..)) = COMMANDS.get((row / ROW) as usize) {
                        self.pane_command(command);
                    }
                }
                return true;
            }
            if motion {
                self.redraw = true;
            }
            return motion || matches!(event, MouseWheel { .. });
        }
        if self.panes.resize.is_some() && (motion || release) {
            if self.panes.resize.is_some_and(|start| start.abs_diff(x) >= 3) {
                if self.tabs().is_some() {
                    self.host.browser.resize_split(x, y, release.then_some(false));
                } else {
                    self.panes.ratio = Some(Layout::ratio(area, x));
                }
            } else if release {
                if self.tabs().is_some() {
                    self.host.browser.finish_resize();
                }
                self.show_pane_menu(area, None);
            }
            if release {
                self.panes.resize = None;
            }
            self.redraw = true;
            return true;
        }
        if !press && !(motion && self.split()) {
            return false;
        }
        if self.covered() || self.guest_visible() && self.host.has_overlay() {
            return false;
        }
        let hovered = self.hovered_pane(area);
        if motion {
            self.redraw |= hovered.map(|(right, ..)| right) != self.panes.close.map(|(right, _)| right);
        }
        if !press {
            return false;
        }
        if let Some((right, _, page)) = hovered {
            let close = self.panes.close.is_some_and(|(side, hit)| right == side && hit.contains(x, y));
            let header = match page {
                Page::Code => false,
                Page::Browser => y < area.y + BAR,
                _ => y < area.y + chrome::head(area.h),
            };
            if close && matches!(event, MouseInput { button: MouseButton::Left, .. }) {
                self.close_pane(right);
                return true;
            }
            if (close || header) && matches!(event, MouseInput { button: MouseButton::Right, .. }) {
                self.show_pane_menu(area, Some(right));
                self.redraw = true;
                return true;
            }
        }
        if self.divider_cursor() {
            if matches!(event, MouseInput { button: MouseButton::Right, .. }) {
                self.show_pane_menu(area, None);
            } else if matches!(event, MouseInput { button: MouseButton::Left, .. }) {
                self.panes.resize = Some(x);
                if self.tabs().is_some() {
                    self.host.browser.resize_split(x, y, Some(true));
                }
            }
            self.redraw = true;
            return true;
        }
        if self.over_other() {
            self.focus_other();
        }
        if matches!(event, MouseInput { button: MouseButton::Left, .. })
            && let Some(action) = self.chrome.hit(self.cursor)
            && !matches!(action, Action::Close(_))
        {
            self.panes.drag = PageRef::action(action);
            return self.panes.drag.is_some() && !matches!(action, Action::Tab(_));
        }
        false
    }

    pub(super) fn pane_menu_open(&self) -> bool {
        self.panes.menu.is_some()
    }

    fn show_pane_menu(&mut self, area: Area, close_right: Option<bool>) {
        let (w, rows) = if close_right.is_some() { (156, 1) } else { (244, COMMANDS.len() as i32) };
        let h = ROW * rows + 12;
        self.panes.menu = Some(Menu {
            area: Area {
                x: (self.cursor.0 - w / 2).clamp(area.x, (area.x + area.w - w).max(area.x)),
                y: (self.cursor.1 - h / 2).clamp(0, (area.h - h).max(0)),
                w,
                h,
            },
            close_right,
        });
    }

    pub(super) fn pane_chrome(&mut self, c: &mut Canvas, area: Area) {
        if self.panes.other.is_some() {
            self.layout(area).draw(c, self.panes.right, self.panes.resize.is_some());
        }
        if let Some(Menu { area: menu, close_right }) = self.panes.menu {
            crate::popup::menu(c, menu);
            let mut item = |i: i32, text: &str, key: &str| {
                let y = menu.y + 6 + i * ROW;
                c.control(Area { x: menu.x + 6, y, w: menu.w - 12, h: ROW }, 6);
                c.text(menu.x + 14, y + 19, 14, WHITE, text, 132);
                let width = c.measure(13, key);
                c.text(menu.x + menu.w - 14 - width, y + 19, 13, DIM, key, width + 2);
            };
            if close_right.is_some() {
                item(0, "Close in split", "");
            } else {
                for (i, (_, _, text, key)) in COMMANDS.into_iter().enumerate() {
                    item(i as i32, text, key);
                }
            }
        } else if !(self.guest_visible() && self.host.has_overlay()) {
            self.paint_close(c, area);
        }
        if let Some(zone) = self.panes.preview {
            let (a, label) = match zone {
                DropZone::Side(right) => {
                    (self.layout(area).sides[usize::from(right)], if right { "Split right" } else { "Split left" })
                }
                DropZone::Replace => (
                    if self.split() { self.layout(area).sides[usize::from(self.drop_right())] } else { area },
                    "Replace pane",
                ),
            };
            let inset = Area { x: a.x + 5, y: a.y + 5, w: a.w - 10, h: a.h - 10 };
            c.outline(inset, 8, MINT);
            c.outline(Area { x: inset.x + 1, y: inset.y + 1, w: inset.w - 2, h: inset.h - 2 }, 7, MINT);
            let tag = Area { x: a.x + a.w / 2 - 70, y: a.y + a.h / 2 - 20, w: 140, h: 40 };
            c.rounded(tag.x, tag.y, tag.w, tag.h, 10, crate::popup::surface());
            c.outline(tag, 10, EDGE);
            c.text(tag.x + (tag.w - c.measure(14, label)) / 2, tag.y + 25, 14, WHITE, label, 136);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const AREA: Area = Area { x: 220, y: 0, w: 2360, h: 1080 };

    #[test]
    fn odd_widths_and_extreme_ratios_never_leave_a_strip() {
        for w in [296, 581, 649, 811, 1419, 2360, 3497] {
            let area = Area { w, ..AREA };
            for ratio in [0, 100, 499, 500, 751, 900, u16::MAX] {
                let Layout { sides: [a, b], bar } = Layout::new(area, ratio);
                assert_eq!(a.x, area.x);
                assert_eq!(a.x + a.w, bar.x);
                assert_eq!(bar.x + GAP, b.x);
                assert_eq!(b.x + b.w, area.x + area.w);
                assert!(a.w.min(b.w) >= 320.min((w - GAP) / 2));
            }
        }
        assert_eq!(Layout::ratio(AREA, 1400), 500);
    }

    #[test]
    fn drops_leave_the_rail_to_reordering_and_reserve_the_centre_for_replacement() {
        for (x, y, expected) in [
            (219, 40, None),
            (220, 0, Some(DropZone::Side(false))),
            (1400, 24, Some(DropZone::Replace)),
            (2579, 1079, Some(DropZone::Side(true))),
            (2580, 15, None),
            (1000, 1080, None),
        ] {
            assert_eq!(drop_zone(AREA, (x, y)), expected);
        }
    }

    fn split_shell() -> Shell {
        let config = Config { root: std::env::temp_dir(), hub: String::new(), code: None, bots: None, stdin: false };
        let mut s = Shell::new(config, std::sync::Arc::new(|_| true));
        s.login = None;
        s.route = Page::Notes.into();
        s.chrome.area = Some(AREA);
        s.chrome.home = true;
        s.panes.other = Some(Pane::new(Page::Home));
        s
    }

    fn press(button: MouseButton) -> WindowEvent {
        WindowEvent::MouseInput { device_id: winit::event::DeviceId::dummy(), state: ElementState::Pressed, button }
    }

    #[test]
    fn only_a_visible_close_button_captures_the_click() {
        let mut shell = split_shell();
        let mut c = Canvas::new();
        c.start(2580, 1080, 1.);
        shell.cursor = (1378, 24);
        assert!(!shell.pane_event(&press(MouseButton::Left)));
        assert!(shell.split());
        shell.cursor = (2000, 200);
        shell.pane_chrome(&mut c, AREA);
        let (right, button) = shell.panes.close.unwrap();
        assert!(right);
        shell.cursor = (button.x + 10, button.y + 10);
        assert!(shell.pane_event(&press(MouseButton::Left)));
        assert!(!shell.split());
        assert_eq!(shell.route.page, Page::Notes);
        assert!(shell.panes.close.is_none());
    }

    #[test]
    fn header_and_sidebar_target_the_named_side_without_changing_focus() {
        let mut shell = split_shell();
        assert_eq!(shell.sidebar_side(&Action::Go(Page::Notes)), Some(false));
        assert_eq!(shell.sidebar_side(&Action::Go(Page::Home)), Some(true));
        assert_eq!(shell.sidebar_side(&Action::Child(chrome::Child::Home(false))), Some(true));
        assert_eq!(shell.sidebar_side(&Action::Go(Page::Bots)), None);
        shell.cursor = (1500, 24);
        assert!(shell.pane_event(&press(MouseButton::Right)));
        assert_eq!(shell.route.page, Page::Notes);
        assert!(shell.pane_event(&press(MouseButton::Left)));
        assert!(!shell.split());
        assert_eq!(shell.route.page, Page::Notes);
        assert_eq!(shell.sidebar_side(&Action::Go(Page::Notes)), None);
    }

    #[test]
    fn palette_commands_apply_to_focused_pane_and_disappear_when_full() {
        for (cmd, _, label, _) in COMMANDS {
            let mut shell = split_shell();
            shell.search = Some(shell.indexed_palette(label).0);
            shell.input(Input::Enter);
            assert!(shell.search.is_none(), "{label}");
            assert_eq!(shell.split(), matches!(cmd, Command::Focus | Command::Swap), "{label}");
            assert_eq!(
                shell.route.page,
                if matches!(cmd, Command::Focus | Command::Close) { Page::Home } else { Page::Notes },
                "{label}"
            );
            assert_eq!(shell.panes.right, matches!(cmd, Command::Swap | Command::Focus | Command::Close));
            shell.make_full();
            let mut palette = shell.indexed_palette(label).0;
            assert!(
                !palette
                    .input(Input::Enter)
                    .iter()
                    .any(|e| matches!(e,Effect::Navigate(path) if path.contains("?pane=")))
            );
        }
    }

    #[test]
    fn closing_a_web_pane_preserves_both_tabs_and_selects_the_survivor() {
        let mut shell = split_shell();
        shell.panes = Default::default();
        shell.route = Page::Browser.into();
        shell.host.browser = crate::browser::sidebar::fixture(3);
        shell.host.browser.take_commands();
        shell.host.browser.set_pair(Some([2, 3]));
        assert_eq!(shell.sidebar_side(&Action::Tab(1)), None);
        assert_eq!(shell.sidebar_side(&Action::Tab(2)), Some(false));
        assert_eq!(shell.sidebar_side(&Action::Tab(3)), Some(true));
        shell.pane_command(Command::Close);
        assert_eq!(shell.host.browser.active_tab(), Some(2));
        assert_eq!(shell.host.browser.tabs().len(), 3);
        assert!(!shell.split());
    }

    #[test]
    fn divider_menu_does_not_obscure_either_pane() {
        let config = Config { root: std::env::temp_dir(), hub: String::new(), code: None, bots: None, stdin: false };
        let mut s = Shell::new(config, std::sync::Arc::new(|_| true));
        s.panes.other = Some(Pane::new(Page::Home));
        s.cursor = (1400, 360);
        s.show_pane_menu(AREA, None);
        let mut c = Canvas::new();
        c.start(2580, 1080, 1.);
        c.rect(220, 360, 2360, 1, WHITE);
        let before = c.frame.pixel(300, 360);
        s.pane_chrome(&mut c, AREA);
        assert_ne!(c.frame.pixel(1400, 360), before);
        for x in [300, 2300] {
            assert_eq!(c.frame.pixel(x, 360), before);
        }
    }

    #[test]
    fn focus_preserves_each_route_loader_and_history() {
        let config = Config { root: std::env::temp_dir(), hub: String::new(), code: None, bots: None, stdin: false };
        let mut s = Shell::new(config, std::sync::Arc::new(|_| true));
        s.login = None;
        s.route = Page::Notes.into();
        s.focused = true;
        s.in_flight = 2;
        s.history.push(Page::Agents.into());
        s.panes.other = Some(Pane::new(Page::Home));
        s.focus_other();
        assert_eq!(s.route.page, Page::Home);
        assert!(s.history.is_empty() && !s.focused);
        s.in_flight = 1;
        s.swap_sides();
        s.focus_other();
        assert_eq!(s.in_flight, 2);
        assert!(s.focused && s.panes.right);
        assert_eq!(s.history[0].page, Page::Agents);
        s.make_full();
        assert!(!s.split());
        assert_eq!(s.route.page, Page::Notes);
    }
}
