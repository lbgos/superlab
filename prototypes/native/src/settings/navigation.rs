use super::*;
use crate::{
    notes::Editor,
    paint::*,
    popup::{HEAD, Popup},
};

#[derive(Default)]
pub(super) struct Navigation {
    pub query: Editor,
    pub focus: bool,
    pub results: Vec<(String, String)>,
    active: usize,
    pub scroll: i32,
    pub limit: i32,
    pub area: Option<Area>,
    pub hover: bool,
}

impl Tab {
    pub(super) fn route(self) -> &'static str {
        match self {
            Self::General => "row=startup",
            Self::Appearance => "row=theme",
            Self::Sidebar => "row=sidebar",
            Self::Voice => "row=dictation",
            Self::Machines => "row=machines",
            Self::Code => "row=address",
            Self::Browser => "row=engine",
            Self::Home => "row=highlights",
            Self::Updates => "row=version",
            Self::Mods => "tab=mods",
            Self::LocalModels => "row=model-server",
        }
    }
}

const TABS: &[(Tab, Icon, &str)] = &[
    (Tab::General, Icon::Settings, "General"),
    (Tab::Appearance, Icon::Grid, "Appearance"),
    (Tab::Voice, Icon::Activity, "Voice"),
    (Tab::Machines, Icon::Fleet, "Machines"),
    (Tab::Updates, Icon::Reload, "Updates"),
    (Tab::Mods, Icon::Extensions, "Mods"),
    (Tab::Sidebar, Icon::Sidebar, "Sidebar"),
    (Tab::Browser, Icon::Globe, "Browser"),
    (Tab::Code, Icon::Code, "T3 Code"),
    (Tab::Home, Icon::Home, "Home"),
    (Tab::LocalModels, Icon::Compute, "Local models"),
];

impl Settings {
    pub(super) fn search_input(&mut self, event: Input) -> Vec<Effect> {
        let nav = &mut self.nav;
        match event {
            Input::Enter => return self.activate(Action::Result(self.nav.active)),
            Input::Tab => {
                self.nav = Default::default();
                return vec![Effect::Focus(false), Effect::Redraw];
            }
            Input::Up => nav.active = nav.active.saturating_sub(1),
            Input::Down => nav.active = (nav.active + 1).min(nav.results.len().saturating_sub(1)),
            _ => {
                let (changed, mut effects) = nav.query.input(event, false, true);
                if changed {
                    nav.active = 0;
                    nav.scroll = 0;
                    nav.results = crate::search::setting_matches(&nav.query.text);
                }
                effects.push(Effect::Redraw);
                return effects;
            }
        }
        if let Some(a) = nav.area {
            let y = nav.active as i32 * 36;
            nav.scroll = nav.scroll.clamp((y + 36 - a.h).min(y), y);
        }
        vec![Effect::Redraw]
    }

    pub(super) fn navigation(&mut self, c: &mut Canvas, popup: &Popup) -> Area {
        let Area { x, y, w, .. } = popup.frame;
        let narrow = w < 720;
        let width = if !narrow {
            if c.width() <= 1462 { 208 } else { 232 }
        } else if !self.nav.focus && self.nav.query.text.is_empty() {
            52
        } else {
            w - 48
        };
        let title = TABS.iter().find(|r| r.0 == self.tab).unwrap().2;
        let undo = self
            .sidebar_undo
            .filter(|_| self.tab == Tab::Sidebar && !self.status.is_some_and(|(_, error)| error) && w - width > 190);
        popup.draw(c, "Settings", title, width, if undo.is_some() { 130 } else { 0 });
        self.targets.extend(popup.dismiss().map(|a| (a, Action::Close)));
        let nav = &mut self.nav;
        let search = Area { x: x + 8, y: y + 8, w: width - 16, h: 32 };
        self.targets.push((search, Action::Search));
        if nav.focus {
            c.rounded(search.x, search.y, search.w, 32, 8, mix(PANEL, WHITE, 0.10));
        }
        c.control(search, 8);
        c.icon(Icon::Search, x + 25, y + 24, 16, SUB);
        if width > 100 {
            nav.query.field(c, Area { x: x + 41, y: y + 8, w: width - 78, h: 32 }, 14, nav.focus, "Search");
            if !nav.focus {
                c.rounded(x + width - 36, y + 14, 20, 20, 4, mix(PANEL, WHITE, 0.11));
                c.text(x + width - 29, y + 29, 13, SUB, "/", 12);
            }
        }
        let a = Area { x: x + 8, y: y + HEAD, w: width - 16, h: popup.body.h };
        nav.area = Some(a);
        c.set_bounds(Some(a));
        let mut entries = Vec::new();
        if nav.query.text.trim().is_empty() {
            for &(tab, icon, label) in TABS {
                if match tab {
                    Tab::Home => !self.home_available,
                    Tab::LocalModels => !Destination::LocalModels.enabled(),
                    Tab::Browser => !Destination::Browser.enabled(),
                    Tab::Code => !Destination::Code.enabled(),
                    _ => false,
                } {
                    continue;
                }
                entries.push((Some(icon), label, Action::Section(tab), self.tab == tab));
            }
        } else {
            for (i, (label, _)) in nav.results.iter().enumerate() {
                entries.push((None, label.as_str(), Action::Result(i), nav.active == i));
            }
            if entries.is_empty() {
                c.text(a.x + 10, a.y + 21, 14, SUB, "No settings found", a.w - 16);
            }
        }
        let group = width > 100 && entries.len() > 7 && entries[0].0.is_some();
        nav.limit = (entries.len() as i32 * 36 + if group { 36 } else { 0 } - a.h).max(0);
        nav.scroll = nav.scroll.min(nav.limit);
        let mut top = a.y - nav.scroll;
        for (i, (icon, label, action, selected)) in entries.into_iter().enumerate() {
            if i == 7 && group {
                c.text(a.x + 8, top + 24, 12, SUB, "Apps", a.w - 16);
                top += 36;
            }
            let start = top.max(a.y);
            let end = (top + 32).min(a.y + a.h);
            if end > start {
                self.targets.push((Area { y: start, h: end - start, ..a }, action));
                if selected {
                    c.rounded(a.x, top, a.w, 32, 8, crate::popup::tone(0x4c6479, mix(PANEL, WHITE, 0.22)));
                }
                c.control(Area { y: top, h: 32, ..a }, 8);
                let ink = if selected { WHITE } else { SUB };
                if let Some(icon) = icon {
                    c.icon(icon, a.x + 18, top + 16, 16, ink);
                }
                if width > 100 {
                    let offset = if icon.is_some() { 34 } else { 8 };
                    c.text(a.x + offset, top + 21, 14, ink, label, a.w - offset - 4);
                }
            }
            top += 36;
        }
        c.set_clip(None);
        let mut body = Area { x: popup.body.x + width, w: popup.body.w - width, ..popup.body };
        if !self.recovery_shown && self.recovery.warning().is_some() {
            self.status = self.recovery.warning();
            self.recovery_shown = true;
            if matches!(self.recovery, config::Recovery::Partial) {
                self.recovery = config::Recovery::Clean;
            }
        }
        if let Some((item, _)) = undo {
            let undo = Area { x: popup.close.x - 129, y: y + 9, w: 118, h: 30 };
            c.rounded(undo.x, undo.y, undo.w, undo.h, 7, mix(PANEL, MINT, 0.1));
            c.control(undo, 7);
            c.text(undo.x + 12, y + 29, 13, MINT, "Hidden · Undo", 98);
            self.targets.push((undo, Action::Visibility(item)));
        } else if let Some((note, error)) = self.status.or_else(|| self.recovery.warning()) {
            let room = body.w - 300;
            let ink = if error { WARN } else { MINT };
            if c.measure(13, note) <= room {
                c.text(popup.close.x - 10 - c.measure(13, note), y + 29, 13, ink, note, room);
            } else {
                c.text(body.x + 20, body.y + 22, 14, ink, note, body.w - 40);
                body.y += 30;
                body.h -= 30;
            }
        }
        body
    }
}
