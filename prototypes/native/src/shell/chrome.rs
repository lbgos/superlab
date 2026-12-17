mod divider;
mod pins;
mod sections;
mod width;
use super::route::Page;
#[cfg(test)]
use super::route::RAIL;
use crate::{
    browser::{Browser, sidebar::Row},
    paint::*,
    settings::Settings,
    ui::Area,
};
pub use sections::{Child, Item};
use std::time::{Duration, Instant};

/// Height of the rail's brand header and of the strip that tops every native page.
pub const HEAD: i32 = 48;
const ICONS: i32 = 44;
const OPEN: i32 = 180;
const MIN_DOCK_WIDTH: i32 = 620;
const TAB: i32 = 26;
/// Rail row when the window is tall enough to breathe.
const WIDE: i32 = 32;
// Keep the existing Alt+digit destinations stable when Home is enabled.
fn destinations(home: bool, models: bool) -> impl Iterator<Item = Page> {
    use super::mods::{PAGES, Place};
    PAGES
        .iter()
        .filter(move |e| {
            e.page.enabled()
                && match e.page {
                    Page::Home => home,
                    Page::LocalModels => models,
                    _ => matches!(e.place, Place::Core | Place::Rail),
                }
        })
        .map(|e| e.page)
}

/// The header shrinks to a plain bar in windows too short for the brand.
pub fn head(height: i32) -> i32 {
    if height < 480 { BAR } else { HEAD }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Go(Page),
    Split(super::panes::PageRef),
    ClosePane(bool),
    Child(Child),
    Expand(Page),
    Hide(Item),
    HiddenPages,
    SidebarSettings,
    Restore(Option<Item>),
    Toggle,
    Pages,
    ScrollPages(bool),
    Group(u64),
    GroupTab(u64),
    PinTab(u64),
    Spaces,
    Space(String),
    NewSpace,
    Tab(u64),
    Close(u64),
    Pin(String, Option<u64>),
    Unpin(String),
    NewTab,
    Search,
    Restart,
    Cancel,
    Accept,
}

impl Action {
    fn context_item(&self) -> Option<Item> {
        Some(match self {
            Self::Go(page) | Self::Expand(page) => Item::Page(*page),
            Self::Child(child) => Item::Child(*child),
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Confirm {
    Logout,
    Discard,
    Quit,
}

#[derive(Default)]
pub struct Chrome {
    pub home: bool,
    pub local_models: bool,
    pub selected_child: Option<Child>,
    sidebar: crate::settings::config::Sidebar,
    disclosures: Vec<(Page, bool)>,
    pub(super) reveal: Option<Page>,
    pub menu: bool,
    pub spaces: bool,
    pub confirm: Option<Confirm>,
    pub area: Option<Area>,
    fold: Option<(bool, Instant)>,
    width: width::Width,
    pub(super) divider: divider::Divider,
    tooltip_due: Option<Instant>,
    spinner_due: Option<Instant>,
    spinner: usize,
    clip: Option<(i32, i32)>,
    scroll: i32,
    stride: i32,
    pub focus: Option<Action>,
    current: Option<Action>,
    order: Vec<Action>,
    pub hide_pages: bool,
    pub context: Option<(Action, i32, Option<bool>)>,
    hidden_scroll: Option<i32>,
    tip: Option<(i32, String)>,
    visible_rows: i32,
    rows_before_tabs: i32,
    last_page: Option<Page>,
    /// While dictating the corner mark becomes a waveform: mint while recording, dim while transcribing.
    pub dictating: Option<bool>,
    space_scroll: i32,
    grid: pins::Grid,
    last_tab: Option<u64>,
    last_index: Option<i32>,
    below_viewport: Option<u64>,
    buttons: Vec<(Area, Action)>,
    pub middle: Option<u64>,
    pub alerts: usize,
    pub activity_count: usize,
    pub unread: usize,
    pub update: Option<&'static str>,
    pub drag: Option<(u64, i32)>,
    pub drop_y: Option<i32>,
}

impl Page {
    fn overlay_rail(self, width: i32) -> bool {
        self == Page::Bots && width < MIN_DOCK_WIDTH
    }
}

pub fn content(w: i32, h: i32, page: Page, fold: Option<bool>) -> Area {
    // Leave room for the minimum native page. Code has no top bar for a menu button.
    let x = if page.overlay_rail(w) || w < 340 + ICONS && page != Page::Code {
        0
    } else if w < MIN_DOCK_WIDTH || fold.unwrap_or(w < 860 || page == Page::Notes && w <= 1500) {
        ICONS
    } else {
        OPEN
    };
    Area { x, y: 0, w: w - x, h }
}

fn rect(x: i32, y: i32, w: i32, h: i32) -> Area {
    Area { x, y, w, h }
}

impl Chrome {
    fn control(&mut self, c: &mut Canvas, mut area: Area, action: Action) -> Feedback {
        if let Some((top, bottom)) = self.clip {
            let end = (area.y + area.h).min(bottom);
            area.y = area.y.max(top);
            area.h = end - area.y;
            if area.h <= 0 {
                return Feedback::Idle;
            }
        }
        self.buttons.push((area, action));
        c.control(area, 6)
    }

    pub fn hit(&self, cursor: (i32, i32)) -> Option<&Action> {
        let (x, y) = self.rail_point(cursor);
        self.buttons.iter().rev().find(|(area, _)| area.contains(x, y)).map(|(_, a)| a)
    }

    pub fn tab_at(&self, cursor: (i32, i32)) -> Option<u64> {
        match self.hit(cursor)? {
            Action::Tab(id) | Action::Close(id) | Action::Pin(_, Some(id)) => Some(*id),
            _ => None,
        }
    }

    pub fn drop_target(&self, cursor: (i32, i32)) -> Option<(i32, Option<u64>)> {
        let (x, y) = self.rail_point(cursor);
        let mut end = None;
        for (row, action) in &self.buttons {
            if let Action::Tab(id) | Action::Group(id) = action {
                let right = row.x + row.w;
                if x < row.x || x >= right || (end.is_none() && y < row.y) {
                    return None;
                }
                if y < row.y + row.h / 2 {
                    return Some((row.y, Some(*id)));
                }
                end = Some(row.y + row.h);
            }
        }
        end.filter(|&bottom| y < bottom).map(|bottom| (bottom, self.below_viewport))
    }

    pub fn focused_y(&self) -> Option<i32> {
        self.buttons.iter().find(|(_, a)| self.focus.as_ref() == Some(a)).map(|(a, _)| a.y + a.h / 2)
    }

    pub fn focus_current(&mut self) {
        self.focus = self.current.clone().filter(|a| self.order.contains(a)).or_else(|| self.order.first().cloned());
    }

    pub fn step(&mut self, key: winit::keyboard::NamedKey, back: bool) {
        use winit::keyboard::NamedKey::*;
        if self.order.is_empty() {
            return;
        }
        let i = self.order.iter().position(|a| Some(a) == self.focus.as_ref()).unwrap_or(0);
        let n = self.order.len();
        let j = match key {
            Home => 0,
            End => n - 1,
            ArrowUp | ArrowLeft => (i + n - 1) % n,
            Tab if back => (i + n - 1) % n,
            _ => (i + 1) % n,
        };
        self.focus = Some(self.order[j].clone());
    }

    pub fn overlay(&self) -> bool {
        self.menu || self.context.is_some() || self.spaces || self.confirm.is_some()
    }

    pub fn dismiss(&mut self) {
        self.context = None;
        self.hidden_scroll = None;
        self.focus = None;
        self.spaces = false;
        self.menu = false;
        self.confirm = None;
        self.cancel_width();
        self.divider.cancel();
        self.drag = None;
        self.drop_y = None;
        self.middle = None;
    }

    pub fn toggle(&mut self, settings: &mut Settings) {
        self.cancel_width();
        if self.area.is_some() {
            if self.menu || self.width.window < MIN_DOCK_WIDTH {
                self.menu = !self.menu;
            } else {
                let collapse = self.fold.map_or(self.width.current > ICONS, |(pending, _)| !pending);
                settings.set_fold(collapse);
                self.fold = (settings.fold() == Some(collapse)).then_some((collapse, Instant::now()));
            }
        }
    }

    // Capture the outgoing frame before the canvas is cleared. Start the
    // presentation clock after the preference has been saved.
    pub(super) fn begin_fold(&mut self, c: &mut Canvas, animate: bool) {
        if let Some((collapse, start)) = self.fold.take()
            && animate
            && self.width.window >= MIN_DOCK_WIDTH
            && (self.width.current > ICONS) == collapse
        {
            c.slide_rail_at(self.width.page(ICONS), self.width.page(self.width.open), !collapse, start);
        }
    }

    pub fn deadline(&mut self, now: Instant, redraw: &mut bool) -> Option<Instant> {
        if self.tooltip_due.is_some_and(|due| due <= now) {
            self.tooltip_due = None;
            *redraw = true;
        }
        if self.spinner_due.is_some_and(|due| due <= now) {
            self.spinner_due = None;
            self.spinner = (self.spinner + 1) % 8;
            *redraw = true;
        }
        self.tooltip_due.into_iter().chain(self.spinner_due).min()
    }

    pub fn scroll(&mut self, (x, y): (i32, i32), delta: i32) -> bool {
        if let Some(scroll) = &mut self.hidden_scroll {
            self.focus = None;
            *scroll = scroll.saturating_add(delta);
            return true;
        }
        if self.confirm.is_some() || self.context.is_some() {
            return false;
        }
        if self.spaces {
            self.focus = None;
            self.space_scroll = self.space_scroll.saturating_add(delta);
        } else if self.menu || self.area.is_some_and(|a| x < a.x) {
            // A wheel notch can deliver two events. Keep each within half a viewport.
            self.focus = None;
            let y = self.rail_point((x, y)).1;
            if self.grid.scroll(y, delta) || self.divider.scroll(y, delta) {
                return true;
            }
            let step = (self.visible_rows / 2).max(1) * self.stride;
            self.scroll = self.scroll.saturating_add(delta.clamp(-step, step));
        } else {
            return false;
        }
        true
    }

    pub fn draw(&mut self, c: &mut Canvas, area: Area, page: Page, settings: &Settings, browser: &Browser) {
        let zoom = self.width.zoom;
        if zoom == 1. {
            return self.draw_chrome(c, area, page, settings, browser);
        }
        c.unzoomed(zoom, |c| {
            let x = self.width.current;
            let rail = rect(x, 0, c.width() - x, c.height());
            self.draw_chrome(c, rail, page, settings, browser);
        });
    }

    fn draw_chrome(&mut self, c: &mut Canvas, area: Area, page: Page, settings: &Settings, browser: &Browser) {
        let (w, h) = (c.width(), c.height());
        let prior_tip = self.tip.take();
        let spinner = self.spinner_due.take();
        self.buttons.clear();
        self.order.clear();
        self.sidebar.clone_from(&settings.prefs().sidebar);
        self.divider.prepare(settings.prefs().sidebar_height);
        if area.x == 0 {
            self.order.push(Action::Toggle);
            let mid = if page.overlay_rail(w) {
                34
            } else if page.guest() {
                BAR / 2
            } else {
                head(h) / 2
            };
            self.control(c, rect(8, mid - ROW / 2, ROW, ROW), Action::Toggle);
            if let Some(recording) = self.dictating {
                c.icon(Icon::Activity, 22, mid, 16, if recording { MINT } else { DIM });
            } else {
                for dy in [-4, 0, 4] {
                    c.rect(16, mid + dy, 12, 1, SUB);
                }
            }
            if page == Page::Browser {
                badge(c, w - 18, mid, browser.tabs().len(), SUB);
                self.control(c, rect(w - 32, mid - ROW / 2, ROW, ROW), Action::Toggle);
            }
        }
        if self.menu {
            c.modal();
            self.buttons.clear();
            self.buttons.push((rect(0, 0, w, h), Action::Cancel));
            c.reveal("navigation", rect(0, 0, OPEN, h), |c| self.rail(c, page, browser, OPEN, true));
        } else if area.x > 0 {
            let show = settings.show_tabs() || page == Page::Browser;
            self.rail(c, page, browser, area.x, show);
            if !self.overlay() {
                self.draw_edge(c);
            }
        }
        if let Some((item, _)) = settings.sidebar_undo
            && self.context.is_none()
            && !self.spaces
            && self.confirm.is_none()
            && (self.menu || area.x > 0)
        {
            self.undo_toast(c, if self.menu { OPEN } else { area.x }, item);
        }
        if self.spinner_due.is_some() && spinner.is_some() {
            self.spinner_due = spinner;
        }
        if self.overlay() || c.motion.folding() || self.resizing() {
            self.tip = None;
        }
        if self.tip != prior_tip {
            self.tooltip_due = self.tip.as_ref().map(|_| Instant::now() + Duration::from_millis(350));
        }
        if let Some((action, y, side)) = self.context.clone() {
            self.tab_menu(c, browser, action, y, side);
        }
        if self.spaces {
            let spaces = browser.spaces();
            let count = spaces.len() as i32 + 1;
            let visible = count.min((h - 24) / ROW);
            self.order = spaces.iter().map(|(id, _)| Action::Space(id.clone())).chain([Action::NewSpace]).collect();
            if let Some(i) = self.order.iter().position(|a| self.focus.as_ref() == Some(a)) {
                self.space_scroll = self.space_scroll.clamp((i as i32 + 1 - visible) * ROW, i as i32 * ROW);
            }
            let anchor = self.buttons.iter().find(|(_, action)| *action == Action::Spaces);
            let y = anchor.map_or(BAR, |(a, _)| a.y).clamp(6, h - visible * ROW - 18);
            self.space_scroll = self.space_scroll.clamp(0, (count - visible) * ROW);
            self.buttons.clear();
            self.buttons.push((rect(0, 0, w, h), Action::Spaces));
            let popup = rect(10, y, 180, visible * ROW + 12);
            c.reveal("spaces", popup, |c| {
                crate::popup::menu(c, popup);
                for (i, (id, name)) in spaces
                    .into_iter()
                    .chain([(String::new(), "+  New space".into())])
                    .skip((self.space_scroll / ROW) as usize)
                    .take(visible as usize)
                    .enumerate()
                {
                    let top = y + 6 + i as i32 * ROW;
                    let ink = if id == browser.active_space() { MINT } else { WHITE };
                    let action = if id.is_empty() { Action::NewSpace } else { Action::Space(id) };
                    self.control(c, rect(16, top, 168, ROW), action);
                    label(c, 24, top + 19, ink, &name, 152);
                }
            });
        }
        if self.context.is_some() && self.hidden_scroll.is_none() {
            self.order = self.buttons.iter().skip(1).map(|(_, a)| a.clone()).collect();
            if self.focus.is_none() {
                self.focus = self.order.first().cloned();
            }
        }
        if let Some(action) = &self.focus {
            if let Some((area, _)) = self.buttons.iter().find(|(_, a)| a == action) {
                c.outline(*area, 7, MINT);
            } else if !self.order.contains(action) {
                self.focus = None;
            }
        }
        if self.tooltip_due.is_none()
            && let Some((y, text)) = &self.tip
        {
            let length = (c.measure(BODY, text) + 20).min(w - area.x - 12);
            let x = area.x + 4;
            c.rounded(x, *y, length, 28, 6, EDGE);
            label(c, x + 10, *y + 19, WHITE, text, length - 18);
        }
        if let Some(confirm) = self.confirm {
            self.buttons.clear();
            let popup = crate::popup::Popup::dialog(c, 66);
            let (question, accept) = match confirm {
                Confirm::Logout => ("Sign out of Superlab?", "Sign out"),
                Confirm::Discard => ("Discard edits and sign out?", "Sign out"),
                Confirm::Quit => ("Discard edits and quit?", "Quit"),
            };
            popup.draw(c, "Superlab", accept, 0, 0);
            self.buttons.extend(popup.dismiss().map(|a| (a, Action::Cancel)));
            let a = popup.body;
            c.styled_text(a.x + 21, a.y + 39, (16, TextStyle::Strong), WHITE, question, a.w - 42);
            let [cancel, ok] = popup.footer(c, accept);
            self.buttons.extend([(cancel, Action::Cancel), (ok, Action::Accept)]);
        }
    }

    #[cfg(test)]
    pub(super) fn button_area(&self, action: &Action) -> Option<Area> {
        self.buttons.iter().find(|(_, a)| a == action).map(|(area, _)| *area)
    }

    pub(super) fn has_menu(&self, action: &Action) -> bool {
        matches!(action, Action::Tab(_) | Action::Close(_) | Action::Pin(..))
            || action
                .context_item()
                .is_some_and(|item| item != Item::Page(Page::Settings) || self.hidden_items().next().is_some())
    }

    fn tab_menu(&mut self, c: &mut Canvas, browser: &Browser, action: Action, y: i32, side: Option<bool>) {
        let mut items = Vec::new();
        if let Some(right) = side {
            items.push((Action::ClosePane(right), "Close in split"));
        } else if let Some(item) = super::panes::PageRef::action(&action)
            && !matches!(&action, Action::Pin(_, Some(id)) if browser.tab_url(*id).is_empty())
        {
            items.push((Action::Split(item), "Open in split"));
        }
        if let Some(item) = action.context_item() {
            if item != Item::Page(Page::Settings) {
                items.push((Action::Hide(item), "Hide from sidebar"));
            }
        } else {
            match action {
                Action::Pin(url, open) => {
                    items.push((Action::Unpin(url), "Unpin page"));
                    if let Some(id) = open {
                        items.push((Action::Close(id), "Close tab"));
                    }
                }
                Action::Tab(id) | Action::Close(id) => {
                    let url = browser.tab_url(id);
                    if url.starts_with("http://") || url.starts_with("https://") {
                        let pinned = browser.pins().iter().any(|(p, _)| p == url);
                        items.push((Action::PinTab(id), if pinned { "Unpin page" } else { "Pin page" }));
                    }
                    items.push((
                        Action::GroupTab(id),
                        if browser.group(id).is_some() { "Remove from group" } else { "New group from tab" },
                    ));
                    items.push((Action::Close(id), "Close tab"));
                }
                Action::SidebarSettings => {}
                _ => return,
            }
        }
        let has_hidden = self.hidden_items().next().is_some();
        if has_hidden {
            items.push((Action::HiddenPages, "Hidden pages"));
        } else {
            self.hidden_scroll = None;
        }
        if items.is_empty() || matches!(items.as_slice(), [(Action::HiddenPages, _)]) {
            items.push((Action::SidebarSettings, "Sidebar settings"));
        }
        let h = items.len() as i32 * ROW + 12;
        let y = y.clamp(4, (c.height() - h - 4).max(4));
        self.buttons.clear();
        self.buttons.push((rect(0, 0, c.width(), c.height()), Action::Cancel));
        let popup = rect(10, y, 192, h);
        c.reveal("tab menu", popup, |c| {
            crate::popup::menu(c, popup);
            for (i, (action, text)) in items.into_iter().enumerate() {
                let top = y + 6 + i as i32 * ROW;
                if action == Action::HiddenPages {
                    c.icon(Icon::Right, 180, top + ROW / 2, 14, SUB);
                }
                self.control(c, rect(16, top, 180, ROW), action);
                label(c, 24, top + 19, WHITE, text, 164);
            }
        });
        if self.hidden_scroll.is_some() {
            self.hidden_menu(c, popup);
        }
    }

    pub(super) fn in_sidebar(&self, (x, _): (i32, i32)) -> bool {
        let width = if self.menu { self.width.page(OPEN) } else { self.area.map_or(0, |area| area.x) };
        (0..width).contains(&x)
    }

    pub(super) fn hidden_open(&self) -> bool {
        self.hidden_scroll.is_some()
    }

    pub(super) fn toggle_hidden(&mut self) {
        if self.hidden_scroll.take().is_some() {
            self.focus = Some(Action::HiddenPages);
        } else {
            self.hidden_scroll = Some(0);
            let first = self.hidden_items().next();
            self.focus = first.map(|item| Action::Restore(Some(item)));
        }
    }

    fn hidden_menu(&mut self, c: &mut Canvas, parent: Area) {
        let items: Vec<_> = self.hidden_items().collect();
        let count = items.len() as i32 + i32::from(items.len() > 1);
        let width = 212.min(c.width() - 12);
        let nested = parent.x + parent.w + width + 8 <= c.width();
        let back = i32::from(!nested);
        let visible = count.min(((c.height() - 20) / ROW - back).max(1));
        let h = (visible + back) * ROW + 12;
        let x = if nested { parent.x + parent.w + 2 } else { 6 };
        let anchor = self.buttons.iter().find(|(_, a)| *a == Action::HiddenPages).unwrap().0;
        let y = (anchor.y - 6).clamp(4, (c.height() - h - 4).max(4));
        if !nested {
            self.buttons.truncate(1);
        }
        self.order = items.iter().map(|item| Action::Restore(Some(*item))).collect();
        if items.len() > 1 {
            self.order.push(Action::Restore(None));
        }
        let max = (count - visible) * ROW;
        let mut offset = self.hidden_scroll.unwrap_or_default().clamp(0, max);
        if let Some(i) = self.order.iter().position(|a| self.focus.as_ref() == Some(a)) {
            offset = offset.clamp((i as i32 + 1 - visible) * ROW, i as i32 * ROW);
        }
        self.hidden_scroll = Some(offset);
        let skip = offset / ROW;
        let popup = rect(x, y, width, h);
        c.reveal("hidden pages", popup, |c| {
            crate::popup::menu(c, popup);
            if !nested {
                self.control(c, rect(x + 6, y + 6, width - 12, ROW), Action::HiddenPages);
                c.icon(Icon::Left, x + 17, y + 6 + ROW / 2, 14, SUB);
                label(c, x + 32, y + 25, SUB, "Hidden pages", width - 46);
            }
            for i in 0..visible {
                let top = y + 6 + (back + i) * ROW;
                let item = items.get((skip + i) as usize).copied();
                let text = item.map_or_else(|| "Show all".to_owned(), |item| format!("Show {}", item.label()));
                self.control(c, rect(x + 6, top, width - 12, ROW), Action::Restore(item));
                label(c, x + 14, top + 19, WHITE, &text, width - 28);
            }
            if max > 0 {
                let track = visible * ROW;
                let thumb = (track * visible / count).max(12);
                let top = y + 6 + back * ROW + (track - thumb) * offset / max;
                c.rounded(x + width - 5, top, 3, thumb, 1, DIM);
            }
        });
    }

    fn undo_toast(&mut self, c: &mut Canvas, width: i32, item: Item) {
        // Stay inside the rail, including alongside a Direct Wayland guest.
        let compact = width < 118;
        let w = (width - 4).min(132);
        let h = if compact { 42 } else { 34 };
        let toast = rect((width - w) / 2, (c.height() - h - 88).max(4), w, h);
        let restore = Action::Restore(Some(item));
        self.order.push(restore.clone());
        c.rounded(toast.x, toast.y, w, h, 8, mix(PANEL, MINT, 0.16));
        c.outline(toast, 8, mix(PANEL, MINT, 0.5));
        self.control(c, toast, restore);
        if compact {
            for (caption, y, ink) in [("Hidden", 16, WHITE), ("Undo", 32, MINT)] {
                c.text((width - c.measure(10, caption)) / 2, toast.y + y, 10, ink, caption, w);
            }
        } else {
            let label = "Hidden · Undo";
            c.text((width - c.measure(13, label)) / 2, toast.y + 22, 13, MINT, label, w);
        }
    }

    fn rail_offset(
        &mut self,
        page: Page,
        active: Option<u64>,
        active_index: Option<i32>,
        first_tab: i32,
        slots: i32,
        total: i32,
    ) -> i32 {
        let stride = self.stride.max(TAB);
        let changed = self.last_page != Some(page) || self.rows_before_tabs != first_tab;
        if first_tab != self.rows_before_tabs && self.scroll > 0 {
            // New tab scrolls with the list only when space is tight.
            self.scroll = self.scroll.saturating_add((first_tab - self.rows_before_tabs) * stride);
        }
        if page == Page::Browser
            && (changed || self.last_tab != active || self.last_index != active_index || self.visible_rows != slots)
            && let Some(index) = active_index.filter(|&i| i >= 0)
        {
            self.scroll = self.scroll.clamp((index + 1 - slots) * stride, index * stride);
        }
        self.last_index = active_index;
        self.last_tab = active;
        self.last_page = Some(page);
        self.rows_before_tabs = first_tab;
        self.visible_rows = slots;
        self.scroll = self.scroll.clamp(0, (total - slots).max(0) * stride);
        // Accumulate small trackpad deltas but only paint and hit-test complete rows.
        self.scroll / stride * stride
    }

    fn rail(&mut self, c: &mut Canvas, page: Page, browser: &Browser, width: i32, show: bool) {
        let show = show && Page::Browser.enabled();
        let folded = width == ICONS;
        let mut pages = self.navigation(page, folded, show);
        let count = pages.iter().filter(|row| row.child.is_none()).count() as i32;
        let h = c.height();
        let head = head(h);
        c.rect(0, 0, width, h, PANEL);
        // Do not compact navigation on fold, even when nine pins become a column.
        // Header, search, Lab disclosure, divider, four visible tab slots and footer.
        let roomy = head == HEAD && h >= HEAD + 44 + 26 + 14 + count * ROW + 6 * WIDE + 12;
        let compact = !roomy && head + 6 + count * ROW + 16 + ROW + 2 * TAB > h - 68;
        let row = if compact { TAB } else { ROW };
        let foot = if roomy { WIDE } else { ROW };
        let pad = if compact { 1 } else { 6 };
        let stride = if roomy { WIDE } else { row };
        self.stride = stride;
        self.header(c, width, head, roomy);
        let mut top = head + pad + if roomy { 38 } else { 0 };
        let activity_visible = Page::Activity.enabled() && self.shown(Page::Activity);
        let stacked = folded && activity_visible;
        let bottom = h - 2 * pad - (1 + i32::from(stacked) + i32::from(self.update.is_some())) * foot;
        let has_browser = pages.last().is_some_and(|item| item.page() == Page::Browser);
        let (pins, mut rows) = if has_browser { browser.sidebar_rows() } else { Default::default() };
        let active = browser.active_tab();
        let active_pin = pins.iter().position(|p| page == Page::Browser && p.id.is_some() && p.id == active);
        // Leave space for the page list and for New tab plus the active tab.
        // With no pins in a single space, keep the short icon rail as compact as before.
        let selector = has_browser && (!folded || !compact || !pins.is_empty() || browser.spaces().len() > 1);
        let reserve = if roomy { 26 } else { 0 } + 14 + 4 * row + 2 * stride;
        let room = bottom - top - reserve - if selector { row } else { 0 };
        top += self.pin_grid(c, browser, &pins, active_pin, rect(0, top, width, room));
        if selector {
            self.space_selector(c, browser, rect(6, top, width - 12, row));
            top += row;
        }
        if roomy {
            let lab = rect(6, top, width - 12, 26);
            let hover = self.control(c, lab, Action::Pages);
            if self.hide_pages && !matches!(page, Page::Code | Page::Bots | Page::Browser | Page::Activity) {
                selected_row(c, lab, hover);
            }
            if folded && hover != Feedback::Idle {
                self.tip = Some((top, "Lab".into()));
            }
            c.icon(if self.hide_pages { Icon::Right } else { Icon::Down }, 22, top + 13, 14, DIM);
            if !folded {
                c.styled_text(39, top + 17, (12, TextStyle::Strong), DIM, "Lab", 80);
            }
            if self.hide_pages {
                counter(c, width, top + 13, self.alerts, WARN);
            }
            top += 26;
        }
        if roomy && self.hide_pages {
            pages.retain(|p| matches!(p.page(), Page::Code | Page::Bots | Page::Browser));
        }
        let show = show && has_browser && self.disclosure(Page::Browser) != Some(false);
        let upper = pages.len() - usize::from(has_browser);
        let browser_y =
            self.divider.layout(c, rect(0, top, width, bottom - top), row, stride, upper as i32, has_browser);
        let tools_start = browser_y + if has_browser { row } else { 0 };
        if !show {
            rows.clear();
        }
        let list = tools_start + if show { stride } else { 0 };
        let viewport = if compact || list + 2 * stride > bottom { tools_start } else { list };
        let slots = ((bottom - viewport) / stride).max(1);
        let first_tab = (list - viewport) / stride;
        let total = first_tab + rows.len() as i32;
        let max_scroll = (total - slots).max(0) * stride;
        let active_row = rows.iter().position(|r| r.selected(active));
        let active_index = active_row.map(|i| first_tab + i as i32);
        let mut offset = self.rail_offset(page, active, active_index, first_tab, slots, total);
        // Register the complete keyboard order, including rows outside the viewport.
        self.current = Some(Action::Go(page.section()));
        let mut focus_row = None;
        let mut add = |action: Action, index: i32, current: bool| {
            if current {
                self.current = Some(action.clone());
            }
            if self.focus.as_ref() == Some(&action) && index >= 0 {
                focus_row = Some(index);
            }
            self.order.push(action);
        };
        add(Action::Toggle, -1, false);
        if roomy || !folded {
            add(Action::Search, -1, false);
        }
        for (i, pin) in pins.iter().enumerate() {
            add(Action::Pin(pin.url.into(), pin.id), -1, active_pin == Some(i));
        }
        if selector {
            add(Action::Spaces, -1, false);
        }
        if roomy {
            add(Action::Pages, -1, self.hide_pages && !pages.iter().any(|row| row.active) && page != Page::Activity);
        }
        for item in &pages {
            add(item.action(), -1, item.active && !(item.page() == Page::Browser && active_pin.is_some()));
        }
        if show {
            add(Action::NewTab, first_tab - 1, false);
        }
        for (i, r) in rows.iter().enumerate() {
            let action = match r {
                Row::Tab(id, _) => Action::Tab(*id),
                Row::Group(id, _) => Action::Group(*id),
            };
            add(action, first_tab + i as i32, page == Page::Browser && active_row == Some(i));
        }
        if self.update.is_some() {
            add(Action::Restart, -1, false);
        }
        if activity_visible {
            add(Action::Go(Page::Activity), -1, false);
        }
        add(Action::Go(Page::Settings), -1, false);
        if let Some(i) = focus_row {
            self.scroll = self.scroll.clamp((i + 1 - slots) * stride, i * stride).clamp(0, max_scroll);
            offset = self.scroll / stride * stride;
        }
        let nav_rows = &pages[..upper];
        let selected = nav_rows.iter().position(|item| item.active);
        // Reveal as much of a freshly opened group as fits, keeping the parent in view.
        let reveal = self.reveal.take().and_then(|parent| {
            let first = nav_rows.iter().position(|item| item.page() == parent)?;
            let len = nav_rows[first..]
                .iter()
                .take(self.divider.slots() as usize)
                .take_while(|item| item.page() == parent)
                .count();
            Some(first + len - 1)
        });
        let focused =
            reveal.or_else(|| self.focus.as_ref().and_then(|a| nav_rows.iter().position(|item| item.action() == *a)));
        let mut y = top - self.divider.offset(c, selected, focused);
        for down in [false, true] {
            if let Some((button, count)) = self.divider.overflow(down) {
                let state = self.control(c, button, Action::ScrollPages(down));
                let ink = if state == Feedback::Idle { SUB } else { MINT };
                let mut x = button.x + button.w / 2;
                let y = button.y + button.h / 2;
                let label = if down { format!("{count} more") } else { format!("{count} above") };
                let compact = c.measure(BODY, &label) + 24 > button.w;
                if !folded {
                    let text = if compact { count.to_string() } else { label };
                    let w = c.measure(BODY, &text);
                    let start = x - (w + 16) / 2;
                    c.text(start, baseline(button.y, button.h, BODY), BODY, ink, &text, w + 2);
                    x = start + w + 11;
                }
                let sign = if down { 1 } else { -1 };
                c.line(x, y, &[(-4, -2 * sign), (0, 2 * sign), (4, -2 * sign)], ink);
                if compact && state != Feedback::Idle {
                    let direction = if down { "below" } else { "above" };
                    self.tip = Some((button.y, format!("{} {direction}", crate::ui::count(count as usize, "page"))));
                }
            }
        }
        for nav in pages {
            let item = nav.page();
            let row = if item == Page::Browser { row } else { self.divider.row() };
            if item == Page::Browser {
                y = browser_y;
            }
            if y >= top && (item == Page::Browser || y + row <= self.divider.bottom()) {
                let area = rect(6, y, width - 12, row);
                if let Some(child) = nav.child {
                    self.child(c, area, child, nav.active, nav.last);
                    y += row;
                    continue;
                }
                let current = nav.active && !(item == Page::Browser && (active_row.is_some() || active_pin.is_some()));
                self.item(c, item, area, current);
                let (count, ink) = match item {
                    Page::Hosts => (self.alerts, WARN),
                    Page::Bots => (self.unread, MINT),
                    _ => (0, DIM),
                };
                counter(c, width - if nav.disclosure.is_some() { 26 } else { 0 }, y + row / 2, count, ink);
            }
            y += row;
        }
        let new_y = tools_start - if first_tab > 0 { offset } else { 0 };
        if show && new_y >= tools_start && new_y + stride <= bottom {
            let hover = self.control(c, rect(6, new_y, width - 12, stride), Action::NewTab);
            if folded && hover != Feedback::Idle {
                self.tip = Some((new_y, "New tab".into()));
            }
            c.icon(Icon::Plus, 22, new_y + stride / 2, 16, SUB);
            if !folded {
                c.text(39, baseline(new_y, stride, 14), 14, SUB, "New tab", 110);
                if page == Page::Browser && width >= 158 {
                    c.text(width - 54, baseline(new_y, stride, 11), 11, DIM, "Ctrl T", 42);
                }
            }
        }
        y = list - offset;
        self.clip = Some((viewport, bottom));
        self.below_viewport = None;
        for entry in rows {
            if y + stride > bottom {
                self.below_viewport = Some(entry.id());
                break;
            }
            if y >= viewport {
                let active = page == Page::Browser && entry.selected(browser.active_tab());
                let area = rect(6, y, width - 12, stride);
                match entry {
                    Row::Group(id, g) => self.group_header(c, area, id, g, active),
                    Row::Tab(id, title) => self.tab(c, browser, area, id, title, active),
                }
            }
            y += stride;
        }
        if let Some(y) = self.drop_y {
            c.rect(6, y - 1, width - 12, 2, MINT);
        }
        self.clip = None;
        if max_scroll > 0 {
            let track = bottom - viewport;
            let thumb = (track * slots / total).max(8);
            let y = viewport + (track - thumb) * offset / max_scroll;
            c.rounded(width - 4, y, 3, thumb, 1, mix(EDGE, DIM, 0.55));
        }
        c.rect(12, bottom, width - 24, 1, EDGE);
        let mut footer = rect(6, bottom + pad, width - 12, foot);
        if let Some(label) = self.update {
            let hover = self.control(c, footer, Action::Restart);
            let tone = if hover == Feedback::Idle { 0.09 } else { 0.16 };
            c.rounded(footer.x, footer.y + 1, footer.w, foot - 2, 7, mix(PANEL, MINT, tone));
            c.icon(Icon::Reload, 22, footer.y + foot / 2, 15, MINT);
            if !folded {
                elide(c, 39, baseline(footer.y, foot, BODY), BODY, MINT, label, footer.w - 38);
            } else if hover != Feedback::Idle {
                self.tip = Some((footer.y, label.into()));
            }
            footer.y += foot;
        }
        if activity_visible {
            let number = self.activity_count > 0 && width >= 170;
            let w = if number { 62 } else { 32 };
            let button = rect(width - w - 6, footer.y, w, foot);
            let hover = self.control(c, button, Action::Go(Page::Activity));
            let selected = page == Page::Activity;
            if selected {
                c.rounded(button.x, button.y + 1, w, foot - 2, 7, mix(PANEL, MINT, 0.14));
            }
            let mid = button.y + foot / 2;
            c.icon(Icon::Activity, button.x + 16, mid, 16, if selected { MINT } else { SUB });
            if number {
                badge(c, width - 23, mid, self.activity_count, WARN);
            } else if self.activity_count > 0 {
                c.circle(width - 12, mid - 8, 3., WARN);
            }
            if hover != Feedback::Idle {
                let tip = if self.activity_count > 0 {
                    format!("Activity · Needs attention · {}", self.activity_count)
                } else {
                    "Activity · Alt R".into()
                };
                self.tip = Some((footer.y, tip));
            }
            if stacked {
                footer.y += foot;
            } else {
                footer.w -= w + 4;
            }
        }
        self.item(c, Page::Settings, footer, page == Page::Settings);
        c.rect(width - 1, 0, 1, h, EDGE);
    }

    /// The brand and the fold toggle. Search sits under them, or inside the header when height is short.
    fn header(&mut self, c: &mut Canvas, width: i32, head: i32, roomy: bool) {
        let mid = head / 2;
        let toggle = |c: &mut Canvas, x: i32| {
            c.icon(Icon::Sidebar, x + 6, mid, 16, DIM);
        };
        self.logo(c, 14, mid - 7, 3);
        if width == ICONS {
            if self.control(c, rect(6, mid - ROW / 2, 32, ROW), Action::Toggle) != Feedback::Idle {
                self.tip = Some((mid - 14, "Expand sidebar  ·  Ctrl B".into()));
            }
            if roomy {
                if self.control(c, rect(6, head + 4, 32, 32), Action::Search) != Feedback::Idle {
                    self.tip = Some((head + 4, "Search  ·  Ctrl K".into()));
                }
                magnifier(c, 15, head + 13);
            }
        } else if roomy {
            if width >= 158 {
                c.styled_text(39, baseline(0, head, 17), (17, TextStyle::Display), WHITE, "Superlab", width - 86);
            }
            if self.control(c, rect(width - 38, mid - ROW / 2, ROW, ROW), Action::Toggle) != Feedback::Idle {
                self.tip = Some((mid - 14, "Collapse sidebar  ·  Ctrl B".into()));
            }
            toggle(c, width - 30);
            let field = rect(6, head + 4, width - 12, 32);
            c.rounded(field.x, field.y, field.w, field.h, 8, mix(PANEL, WHITE, 0.05));
            self.control(c, field, Action::Search);
            magnifier(c, 15, field.y + 9);
            c.text(39, baseline(field.y, field.h, BODY), BODY, SUB, "Search", 60);
            if width < 145 {
                return;
            }
            let key = width - 54;
            c.rounded(key, field.y + 7, 39, 18, 5, PANEL);
            c.text(key + 5, baseline(field.y + 7, 18, 10), 10, SUB, "Ctrl K", 32);
        } else {
            c.rounded(37, mid - 12, width - 76, 24, 6, mix(PANEL, WHITE, 0.05));
            self.control(c, rect(37, mid - 12, width - 76, 24), Action::Search);
            magnifier(c, 44, mid - 6);
            if width >= 154 {
                c.text(62, mid + 5, BODY, DIM, "Search", 50);
            }
            if width >= 200 {
                c.rounded(width - 83, mid - 8, 37, 16, 4, EDGE);
                c.rounded(width - 82, mid - 7, 35, 14, 3, PANEL);
                c.text(width - 78, mid + 4, 10, SUB, "Ctrl K", 32);
            }
            self.control(c, rect(width - 35, mid - ROW / 2, ROW, ROW), Action::Toggle);
            toggle(c, width - 27);
        }
    }

    fn logo(&self, c: &mut Canvas, x: i32, y: i32, bar: i32) {
        match self.dictating {
            Some(recording) => c.icon(
                Icon::Activity,
                x + bar * 5 / 2,
                y + (bar * 5 - 2) / 2,
                bar * 5,
                if recording { MINT } else { DIM },
            ),
            None => logo(c, x, y, bar),
        }
    }

    fn group_header(&mut self, c: &mut Canvas, area: Area, id: u64, g: &crate::browser::sidebar::Group, active: bool) {
        let ink = group_color(g.color);
        let state = self.control(c, area, Action::Group(id));
        if active {
            selected_row(c, area, state);
        }
        let mid = area.y + area.h / 2;
        c.rounded(12, mid - 10, 20, 20, 6, mix(PANEL, ink, 0.16));
        c.icon(if g.collapsed { Icon::Right } else { Icon::Down }, 22, mid, 14, ink);
        if area.w > ICONS {
            label(c, 39, baseline(area.y, area.h, BODY), ink, &g.name, area.w - 68);
            c.text(area.w - 19, baseline(area.y, area.h, 11), 11, ink, &g.tabs.len().to_string(), 21);
        } else if state != Feedback::Idle {
            self.tip = Some((area.y, g.name.clone()));
        }
    }

    fn tab(&mut self, c: &mut Canvas, browser: &Browser, row: Area, id: u64, title: &str, active: bool) {
        let width = row.w + 12;
        let folded = width == ICONS;
        let mid = row.y + row.h / 2;
        let hover = self.control(c, row, Action::Tab(id));
        let close = if folded {
            Feedback::Idle
        } else {
            self.control(c, rect(width - 26, mid - 10, 20, 20), Action::Close(id))
        };
        let state = if close == Feedback::Idle { hover } else { close };
        if active {
            selected_row(c, row, state);
        }
        if let Some(g) = browser.group(id) {
            c.rect(6, row.y, 2, row.h, group_color(g.color));
        }
        let playing = browser.playing(id);
        let split = browser.split_pair().and_then(|ids| ids.iter().position(|&i| i == id));
        let mut right = width - 15;
        let hovered = state != Feedback::Idle && self.drag.is_none();
        if browser.loading(id) {
            if !c.motion.disabled() {
                self.spinner_due = Some(Instant::now() + Duration::from_millis(90));
            }
            for (i, (dx, dy)) in
                [(0, -6), (4, -4), (6, 0), (4, 4), (0, 6), (-4, 4), (-6, 0), (-4, -4)].into_iter().enumerate()
            {
                let age = (8 + self.spinner - i) % 8;
                c.rounded(21 + dx, mid + dy - 1, 3, 3, 1, mix(PANEL, MINT, 1. - age as f32 * 0.1));
            }
        } else {
            browser.favicon(c, browser.tab_url(id), title, 22, mid, 16);
        }
        if !folded && hovered {
            if close != Feedback::Idle {
                c.rounded(width - 26, mid - 10, 20, 20, 5, mix(PANEL, WHITE, 0.18));
            }
            c.icon(Icon::Close, width - 16, mid, 15, WHITE);
            right = width - 31;
        }
        if playing {
            let (x, y) = if folded { (31, mid + 5) } else { (right - 6, mid) };
            if folded {
                c.rounded(x - 7, y - 7, 14, 14, 5, PANEL);
            }
            for (i, h) in [5, 11, 7, 9].into_iter().enumerate() {
                c.rounded(x - 5 + i as i32 * 3, y - h / 2, 2, h, 1, MINT);
            }
            right -= 20;
        }
        if let Some(side) = split {
            let x = if folded { 27 } else { right - 14 };
            let y = if folded { mid - 12 } else { mid - 5 };
            c.rounded(x - 1, y - 1, 15, 12, 3, PANEL);
            for i in 0..2 {
                c.rounded(x + i * 7, y, 6, 10, 2, if i as usize == side { MINT } else { DIM });
            }
            right -= 20;
        }
        let clipped = folded
            || elide(
                c,
                39,
                baseline(row.y, row.h, 14),
                14,
                if active { WHITE } else { mix(SUB, WHITE, 0.42) },
                title,
                right - 39,
            );
        if clipped && hovered {
            self.tip = Some((row.y, title.to_owned()));
        }
    }

    fn child(&mut self, c: &mut Canvas, row: Area, child: Child, active: bool, last: bool) {
        let state = self.control(c, row, Action::Child(child));
        if active {
            selected_row(c, row, state);
        }
        let (label, icon) = child.label();
        let mid = row.y + row.h / 2;
        c.rect(22, row.y, 1, if last { row.h / 2 } else { row.h }, EDGE);
        c.rect(22, mid, 7, 1, EDGE);
        c.icon(icon, 40, mid, 16, if active { MINT } else { DIM });
        if styled_label(
            c,
            57,
            baseline(row.y, row.h, BODY),
            (BODY, if active { TextStyle::Strong } else { TextStyle::Normal }),
            if active { WHITE } else { SUB },
            label,
            row.w - 57,
        ) && state != Feedback::Idle
        {
            self.tip = Some((row.y, label.into()));
        }
    }

    fn item(&mut self, c: &mut Canvas, item: Page, row: Area, selected: bool) {
        let width = row.w + 12;
        let y = row.y + row.h / 2;
        let disclosure = self.disclosure(item);
        let hit = Area { w: row.w - if disclosure.is_some() { 26 } else { 0 }, ..row };
        let state = self.control(c, hit, Action::Go(item));
        if selected {
            selected_row(c, row, state);
        }
        let ink = if selected { MINT } else { DIM };
        c.icon(item.entry().icon, 22, y, 16, ink);
        if width != ICONS {
            if let Some(open) = disclosure {
                let arrow = rect(width - 32, row.y, 26, row.h);
                let hover = self.control(c, arrow, Action::Expand(item));
                c.icon(
                    if open { Icon::Down } else { Icon::Right },
                    width - 19,
                    y,
                    15,
                    if hover == Feedback::Idle { SUB } else { MINT },
                );
            }
            let x = 39;
            let size = BODY;
            let counted = item == Page::Hosts && self.alerts != 0 || item == Page::Bots && self.unread != 0;
            if styled_label(
                c,
                x,
                baseline(row.y, row.h, size),
                (size, if selected { TextStyle::Strong } else { TextStyle::Normal }),
                if selected { WHITE } else { SUB },
                if item == Page::Code { "Code" } else { item.label() },
                hit.x + hit.w - x - 4 - if counted { 34 } else { 0 },
            ) && state != Feedback::Idle
            {
                self.tip = Some((row.y, item.label().into()));
            }
        } else if state != Feedback::Idle {
            self.tip = Some((row.y, item.label().into()));
        }
    }
}

fn selected_row(c: &mut Canvas, row: Area, state: Feedback) {
    let tint = match state {
        Feedback::Idle => 0.12,
        Feedback::Hover => 0.15,
        Feedback::Press => 0.16,
    };
    c.rounded(row.x, row.y + 1, row.w, row.h - 2, 8, mix(PANEL, WHITE, tint));
    c.rounded(1, row.y + row.h / 2 - 7, 3, 14, 1, MINT);
}

/// The mark: three slanted strokes, each `bar` px thick.
fn logo(c: &mut Canvas, x: i32, y: i32, bar: i32) {
    for (i, offset) in [3, 2, 0].into_iter().enumerate() {
        for j in 0..bar {
            c.rect(x + offset * bar / 3 - j, y + i as i32 * (bar * 2 - 1) + j, bar * 4, 1, MINT);
        }
    }
}

fn magnifier(c: &mut Canvas, x: i32, y: i32) {
    c.icon(Icon::Search, x + 7, y + 7, 16, DIM);
}

fn counter(c: &mut Canvas, width: i32, y: i32, count: usize, ink: u32) {
    if count == 0 {
        return;
    }
    if width == ICONS {
        c.rounded(27, y - 12, 8, 8, 4, PANEL);
        c.rounded(28, y - 11, 6, 6, 3, ink);
    } else {
        badge(c, width - 24, y, count, ink);
    }
}

fn badge(c: &mut Canvas, x: i32, y: i32, count: usize, fill: u32) {
    let text = if count > 99 { "99+".into() } else { count.to_string() };
    let width = c.measure(11, &text);
    let half = ((width + 9) / 2).max(9);
    c.rounded(x - half, y - 8, half * 2, 16, 8, mix(PANEL, fill, 0.13));
    c.text(x - width / 2, y + 4, 11, fill, &text, width + 1);
}

fn group_color(index: usize) -> u32 {
    SERIES[(index % SERIES.len() + 1) % SERIES.len()]
}

fn label(c: &mut Canvas, x: i32, y: i32, ink: u32, text: &str, width: i32) {
    elide(c, x, y, BODY, ink, text, width);
}

fn elide(c: &mut Canvas, x: i32, y: i32, size: i32, ink: u32, text: &str, width: i32) -> bool {
    styled_label(c, x, y, (size, TextStyle::Normal), ink, text, width)
}

fn styled_label(c: &mut Canvas, x: i32, y: i32, style: (i32, TextStyle), ink: u32, text: &str, width: i32) -> bool {
    if c.fit_text(style, text, width).0 == text.len() {
        c.styled_text(x, y, style, ink, text, width);
        return false;
    }
    let dots = c.fit_text(style, "…", i32::MAX).1;
    if width >= dots {
        let end = c.styled_text(x, y, style, ink, text, width - dots);
        c.styled_text(end, y, style, ink, "…", x + width - end);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_own_the_full_height_as_the_rail_folds() {
        assert_eq!(content(340, 280, Page::Hosts, None), rect(0, 0, 340, 280));
        assert_eq!(content(340, 280, Page::Code, None).x, ICONS);
        for (width, left) in [(384, 44), (619, 44), (620, 44), (859, 44), (860, OPEN), (1440, OPEN)] {
            for page in RAIL {
                let left = match page {
                    Page::Bots if width < 620 => 0,
                    Page::Notes if width <= 1500 => ICONS,
                    _ => left,
                };
                assert_eq!(content(width, 280, page, None), rect(left, 0, width - left, 280));
            }
        }
        assert_eq!(content(390, 844, Page::Browser, Some(false)).x, ICONS);
        assert_eq!(content(1440, 900, Page::Browser, Some(true)).x, ICONS);
        assert_eq!(content(1290, 1080, Page::Notes, Some(false)).x, OPEN);
        assert_eq!(content(2580, 1080, Page::Notes, None).x, OPEN);
    }

    #[test]
    fn code_resizes_to_the_space_beside_the_saved_sidebar() {
        assert_eq!(content(619, 900, Page::Code, Some(false)).x, ICONS);
        for width in [620, 859, 1440, 3440] {
            for (fold, left) in [(false, OPEN), (true, ICONS)] {
                assert_eq!(content(width, 900, Page::Code, Some(fold)), rect(left, 0, width - left, 900));
            }
        }
    }

    #[test]
    fn page_and_tab_context_menus_leave_content_sharp() {
        let mut c = Canvas::new();
        let mut chrome = Chrome::default();
        let browser = crate::browser::sidebar::fixture(1);
        for action in [Action::Go(Page::Notes), Action::Tab(1)] {
            c.start(900, 600, 1.);
            c.rect(440, 0, 1, 600, WHITE);
            let before = c.frame.pixel(440, 300);
            chrome.tab_menu(&mut c, &browser, action, 200, None);
            assert!(matches!(chrome.hit((26, 222)), Some(Action::Split(_))));
            assert_eq!(c.frame.pixel(440, 300), before);
        }
    }

    #[test]
    fn folding_keeps_navigation_and_search_in_place() {
        let mut c = Canvas::new();
        let browser = Browser::new();
        for height in [580, 660, 900] {
            let mut rows = |width, page, show| {
                c.start(1440, height, 1.);
                let mut chrome = Chrome::default();
                chrome.rail(&mut c, page, &browser, width, show);
                if height == 900 {
                    assert_eq!(chrome.hit((22, 74)), Some(&Action::Search));
                }
                chrome
                    .buttons
                    .into_iter()
                    .filter_map(|(a, action)| match action {
                        Action::Go(page) => Some((page, a)),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
            };
            let open = rows(OPEN, Page::Hosts, false);
            let folded_code = rows(ICONS, Page::Code, false);
            let folded_browser = rows(ICONS, Page::Browser, true);
            let shared = |rows: &[(Page, Area)]| {
                rows.iter()
                    .filter(|(page, _)| *page != Page::Activity)
                    .map(|(page, area)| (*page, area.x, area.y, area.h))
                    .collect::<Vec<_>>()
            };
            assert_eq!(shared(&folded_code), shared(&open));
            assert_eq!(shared(&folded_browser), shared(&open));
            let open_settings = open.iter().find(|(page, _)| *page == Page::Settings).unwrap().1;
            let open_activity = open.iter().find(|(page, _)| *page == Page::Activity).unwrap().1;
            for folded in [&folded_code, &folded_browser] {
                let settings = folded.iter().find(|(page, _)| *page == Page::Settings).unwrap().1;
                let activity = folded.iter().find(|(page, _)| *page == Page::Activity).unwrap().1;
                assert_eq!((settings.x, settings.y, settings.h), (open_settings.x, open_settings.y, open_settings.h));
                assert_eq!(open_activity.y, open_settings.y);
                assert!(open_activity.x > open_settings.x);
                assert_eq!(activity.x, open_settings.x);
                assert_eq!(activity.y + activity.h, settings.y);
                assert_eq!(activity.h, settings.h);
            }
        }
    }

    #[test]
    fn restored_tabs_cannot_push_fleet_under_the_header_at_125_percent() {
        let mut c = Canvas::new();
        c.start(1230, 704, 1.375 * 1.25);
        let mut chrome = Chrome::default();

        assert_eq!(chrome.rail_offset(Page::Browser, Some(6), Some(5), 0, 3, 6), 3 * TAB);
        chrome.rail(&mut c, Page::Hosts, &Browser::new(), ICONS, true);
        assert_eq!(chrome.rows_before_tabs, 1);
        assert_eq!(chrome.visible_rows, 2);
        for page in RAIL {
            let (a, _) = chrome.buttons.iter().find(|(_, action)| *action == Action::Go(page)).unwrap();
            assert!(a.y >= BAR && a.h >= TAB);
        }
    }

    #[test]
    fn short_menu_keeps_whole_rows_and_pinned_actions() {
        let mut c = Canvas::new();
        let browser = Browser::new();
        let mut chrome = Chrome { menu: true, ..Default::default() };
        let mut seen = Vec::new();
        for _ in 0..4 {
            c.start(340, 280, 1.);
            chrome.buttons.clear();
            chrome.rail(&mut c, Page::Hosts, &browser, OPEN, true);
            assert_eq!(chrome.hit((OPEN - 22, 264)), Some(&Action::Go(Page::Activity)));
            assert_eq!(chrome.hit((42, 264)), Some(&Action::Go(Page::Settings)));
            for (a, action) in &chrome.buttons {
                match action {
                    Action::Go(Page::Activity | Page::Settings) => continue,
                    Action::Go(_) | Action::Tab(_) | Action::NewTab => {
                        assert!(a.y >= BAR && a.y + a.h <= 250 && a.h == TAB);
                        seen.push(action.clone());
                    }
                    Action::Close(id) => assert_eq!(chrome.tab_at((a.x, a.y)), Some(*id)),
                    _ => {}
                }
            }
            assert!(chrome.scroll((50, 50), 66));
        }
        for page in RAIL {
            assert!(seen.contains(&Action::Go(page)));
        }
        assert!(seen.contains(&Action::NewTab));
    }

    #[test]
    fn undo_toast_restores_the_hidden_item_inside_expanded_and_folded_rails() {
        let mut c = Canvas::new();
        let item = Item::Page(Page::Notes);
        for (width, compact) in [(OPEN, false), (ICONS, true)] {
            c.start(340, 280, 1.);
            let mut chrome = Chrome::default();
            chrome.undo_toast(&mut c, width, item);
            let restore = Action::Restore(Some(item));
            let area = chrome
                .buttons
                .iter()
                .find(|(_, action)| *action == restore)
                .map(|(area, _)| *area)
                .expect("undo toast offers restore");
            assert_eq!(area.w, (width - 4).min(132));
            assert_eq!(area.h, if compact { 42 } else { 34 });
            assert!(area.x >= 0 && area.x + area.w <= width);
            assert!(area.y >= 0 && area.y + area.h <= 280);
            assert_eq!(chrome.hit((area.x + area.w / 2, area.y + area.h / 2)), Some(&restore));
            assert!(chrome.order.contains(&restore));
        }
    }

    #[test]
    fn overflow_chevrons_scroll_pages_without_moving_the_footer() {
        let mut c = Canvas::new();
        c.start(1440, 900, 1.);
        let browser = crate::browser::sidebar::fixture(0);
        let mut chrome = Chrome::default();
        chrome.sidebar.expanded.insert("agents".into());
        chrome.divider.prepare(Some(227));
        chrome.rail(&mut c, Page::Hosts, &browser, OPEN, true);
        assert_eq!(chrome.divider.row(), ROW);
        assert_eq!(chrome.divider.slots(), 8);
        assert_eq!(chrome.divider.bottom(), 373);
        let first_page = chrome
            .buttons
            .iter()
            .find(|(_, action)| *action == Action::Go(Page::Hosts))
            .map(|(area, _)| *area)
            .expect("first upper page");
        assert_eq!((first_page.y, first_page.h), (146, ROW));
        assert_eq!(chrome.divider.overflow(false), None);
        let (down, count) = chrome.divider.overflow(true).expect("pages below");
        assert_eq!(count, 4);
        assert_eq!(down, rect(6, 373, 168, ROW));
        assert_eq!((down.x, down.y, down.x + down.w - 1, down.y + down.h - 1), (6, 373, 173, 400));
        for point in [(6, 373), (173, 373), (6, 400), (90, 400), (173, 400), (90, 387)] {
            assert!(!chrome.divider.hit(point));
            assert_eq!(chrome.hit(point), Some(&Action::ScrollPages(true)));
        }
        assert!(chrome.divider.hit((90, 401)));
        assert!(chrome.divider.hit((90, 408)));
        assert!(chrome.divider.hit((90, 414)));
        assert!(!chrome.divider.hit((90, 415)));
        assert_eq!(chrome.hit((90, 387)), Some(&Action::ScrollPages(true)));
        assert_eq!(chrome.hit((90, 408)), None);
        let browser_row = chrome
            .buttons
            .iter()
            .find(|(_, action)| *action == Action::Go(Page::Browser))
            .map(|(area, _)| *area)
            .expect("browser header");
        assert_eq!((browser_row.y, browser_row.h), (415, ROW));
        let new_tab = chrome
            .buttons
            .iter()
            .find(|(_, action)| *action == Action::NewTab)
            .map(|(area, _)| *area)
            .expect("new tab row");
        assert_eq!(new_tab.y, browser_row.y + ROW);
        let button = chrome
            .buttons
            .iter()
            .find(|(_, action)| *action == Action::ScrollPages(true))
            .map(|(area, _)| *area)
            .expect("down chevron");
        assert_eq!(button, down);
        assert!(!chrome.buttons.iter().any(|(_, action)| *action == Action::ScrollPages(false)));
        assert!(!chrome.buttons.iter().any(|(_, action)| *action == Action::Go(Page::Maintenance)));
        let settings =
            chrome.buttons.iter().find(|(_, action)| *action == Action::Go(Page::Settings)).map(|(a, _)| *a).unwrap();
        let activity =
            chrome.buttons.iter().find(|(_, action)| *action == Action::Go(Page::Activity)).map(|(a, _)| *a).unwrap();
        chrome.buttons.clear();
        chrome.order.clear();
        chrome.divider.page(true);
        chrome.rail(&mut c, Page::Hosts, &browser, OPEN, true);
        assert_eq!(chrome.divider.bottom(), 373);
        assert_eq!(chrome.divider.slots(), 8);
        assert_eq!(chrome.divider.overflow(true), None);
        let (up, count) = chrome.divider.overflow(false).expect("pages above");
        assert_eq!(count, 4);
        assert_eq!(up, rect(6, 373, 168, ROW));
        assert!(!chrome.divider.hit((90, 387)));
        assert!(chrome.divider.hit((90, 408)));
        assert_eq!(chrome.hit((90, 387)), Some(&Action::ScrollPages(false)));
        assert_eq!(chrome.hit((90, 408)), None);
        assert!(chrome.buttons.iter().any(|(_, action)| *action == Action::Go(Page::Maintenance)));
        let button = chrome
            .buttons
            .iter()
            .find(|(_, action)| *action == Action::ScrollPages(false))
            .map(|(area, _)| *area)
            .expect("up chevron");
        assert_eq!(button, up);
        assert!(!chrome.buttons.iter().any(|(_, action)| *action == Action::ScrollPages(true)));
        let maintenance = chrome
            .buttons
            .iter()
            .find(|(_, action)| *action == Action::Go(Page::Maintenance))
            .map(|(area, _)| *area)
            .unwrap();
        assert!(maintenance.y >= 0 && maintenance.y + maintenance.h <= chrome.divider.bottom());
        assert_eq!(
            chrome.buttons.iter().find(|(_, action)| *action == Action::Go(Page::Settings)).map(|(a, _)| *a),
            Some(settings)
        );
        assert_eq!(
            chrome.buttons.iter().find(|(_, action)| *action == Action::Go(Page::Activity)).map(|(a, _)| *a),
            Some(activity)
        );
        chrome.buttons.clear();
        chrome.order.clear();
        chrome.divider.page(false);
        chrome.rail(&mut c, Page::Hosts, &browser, OPEN, true);
        assert_eq!(chrome.divider.overflow(false), None);
        let (down, count) = chrome.divider.overflow(true).expect("pages below again");
        assert_eq!(count, 4);
        assert_eq!(down, rect(6, 373, 168, ROW));
        assert!(!chrome.buttons.iter().any(|(_, action)| *action == Action::Go(Page::Maintenance)));
        assert!(chrome.divider.scroll(200, 2 * ROW));
        chrome.buttons.clear();
        chrome.order.clear();
        chrome.rail(&mut c, Page::Hosts, &browser, OPEN, true);
        let (up_mid, up_count) = chrome.divider.overflow(false).expect("pages above mid-list");
        let (down_mid, down_count) = chrome.divider.overflow(true).expect("pages below mid-list");
        assert_eq!((up_count, down_count), (2, 2));
        assert_eq!(up_mid, rect(6, 373, 83, ROW));
        assert_eq!(down_mid, rect(91, 373, 83, ROW));
        assert_eq!(chrome.hit((47, 387)), Some(&Action::ScrollPages(false)));
        assert_eq!(chrome.hit((132, 387)), Some(&Action::ScrollPages(true)));
        assert_eq!(chrome.hit((90, 387)), None);
        for point in [(47, 387), (132, 387), (90, 387)] {
            assert!(!chrome.divider.hit(point));
        }
        assert!(chrome.divider.hit((90, 408)));
    }

    #[test]
    fn tab_controls_and_reordering_respect_the_visible_list() {
        let mut canvas = Canvas::new();
        canvas.start(390, 280, 1.);
        let mut chrome = Chrome { clip: Some((100, 140)), below_viewport: Some(3), ..Default::default() };
        let browser = Browser::new();
        chrome.tab(&mut canvas, &browser, rect(6, 92, OPEN - 12, TAB), 1, "First", true);
        chrome.tab(&mut canvas, &browser, rect(6, 118, OPEN - 12, TAB), 2, "Second", false);
        assert_eq!(chrome.hit((OPEN - 27, 105)), Some(&Action::Tab(1)));
        assert_eq!(chrome.hit((OPEN - 26, 105)), Some(&Action::Close(1)));
        assert_eq!(chrome.tab_at((OPEN - 7, 105)), Some(1));
        assert_eq!(chrome.tab_at((OPEN - 6, 105)), None);
        for y in [99, 140] {
            assert_eq!(chrome.tab_at((50, y)), None);
            assert_eq!(chrome.drop_target((50, y)), None);
        }
        assert_eq!(chrome.drop_target((50, 108)), Some((100, Some(1))));
        assert_eq!(chrome.drop_target((50, 116)), Some((118, Some(2))));
        assert_eq!(chrome.drop_target((50, 134)), Some((140, Some(3))));
    }

    #[test]
    fn keyboard_reveals_offscreen_tabs_and_skips_collapsed_children() {
        use winit::keyboard::NamedKey;
        let mut c = Canvas::new();
        let mut b = crate::browser::sidebar::fixture(38);
        b.group_tab(3);
        b.drop_tab(4, Some(4), Some(3));
        b.toggle_group(3);
        b.pin_tab(1);
        b.pin_tab(2);
        for width in [OPEN, ICONS] {
            let mut chrome = Chrome::default();
            c.start(1200, 900, 1.);
            chrome.rail(&mut c, Page::Browser, &b, width, true);
            chrome.focus_current();
            assert_eq!(chrome.focus, Some(Action::Tab(38)));
            let end = chrome.focused_y().unwrap();
            assert_eq!(chrome.tab_at((22, end)), Some(38));
            assert!(chrome.order.contains(&Action::Group(3)));
            assert!(!chrome.order.contains(&Action::Tab(4)));
            chrome.step(NamedKey::Home, false);
            while chrome.focus != Some(Action::Group(3)) {
                chrome.step(NamedKey::ArrowDown, false);
                assert_ne!(chrome.focus, Some(Action::Toggle));
            }
            chrome.step(NamedKey::ArrowDown, false);
            assert_eq!(chrome.focus, Some(Action::Tab(5)));
            chrome.buttons.clear();
            c.start(1200, 900, 1.);
            chrome.rail(&mut c, Page::Browser, &b, width, true);
            assert_eq!(chrome.tab_at((22, chrome.focused_y().unwrap())), Some(5));
            let tiles = chrome
                .buttons
                .iter()
                .filter_map(|(a, action)| matches!(action, Action::Pin(..)).then_some(a))
                .collect::<Vec<_>>();
            assert_eq!(tiles.len(), 2);
            assert_eq!(tiles[0].x == tiles[1].x, width == ICONS);
            assert_eq!(tiles[0].y == tiles[1].y, width == OPEN);
            assert_eq!(tiles[0].x, 6);
            let (x1, square, end) = if width == OPEN { (49, 39, 88) } else { (6, 32, 38) };
            for tile in &tiles {
                assert_eq!((tile.w, tile.h), (square, square));
            }
            assert_eq!(tiles[1].x, x1);
            assert_eq!(tiles[1].x + tiles[1].w, end);
        }
    }
}
