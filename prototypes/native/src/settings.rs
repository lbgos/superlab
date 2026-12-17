mod address;
pub(crate) use address::Address;
pub(crate) mod catalog;
pub(crate) mod config;
pub(crate) mod connected;
pub(crate) mod machines;
mod palette;
mod t3_catalog;
use crate::shell::{
    chrome::Item as SidebarItem,
    mods::{self, Page as Destination},
};
use catalog::Group;
use config::Refresh;
use std::time::{Duration, Instant};
mod navigation;
mod render;

use crate::{
    paint::{self, Canvas},
    ui::{Area, Effect, Input, Screen},
};
use config::{Accent, Background, Config, Engine, Face, Mode, Theme, origin, template};

#[derive(Clone, Copy, Default, PartialEq, serde::Serialize, serde::Deserialize)]
enum Tab {
    #[default]
    Appearance,
    Browser,
    Code,
    General,
    Voice,
    Home,
    Machines,
    Updates,
    LocalModels,
    Mods,
    Sidebar,
}

#[derive(Clone, Copy, PartialEq)]
enum Field {
    DeGoog,
    Code,
    Bots,
    Hub,
    Speech,
    Name,
    Remote,
    GuestFilter,
}

#[derive(Clone, Copy, PartialEq)]
enum Action {
    Collapse(Group),
    Machine(usize),
    ModelServer(Option<usize>),
    Icon(Option<usize>),
    Choose(Option<usize>),
    Motion(bool),
    Warm,
    SquareCorners,
    Drawing(bool),
    BrowserDrawing(bool),
    Blocking,
    Cache,
    Clear,
    Startup(bool),
    Refresh(Refresh),
    Dictation,
    Commands,
    Ask,
    Pin(usize),
    Role(usize),
    Remote(usize, Option<usize>),
    Close,
    Logout,
    Theme(Theme),
    Mode(Mode),
    Accent(Accent),
    Background(Background),
    Font(Face),
    ShowTabs,
    Zoom(char),
    Fold(Option<bool>),
    Visibility(SidebarItem),
    OpenCode,
    Engine(Engine),
    Edit(Field),
    Save(Field),
    RemoveSearch,
    Exchange,
    AutoUpdate,
    Section(Tab),
    Search,
    Result(usize),
    ToggleMod(Destination),
    Reload,
    Package,
    PackageRow,
    PackageIcon(usize),
}

const HOLD: Duration = Duration::from_millis(650);

pub struct Settings {
    pub(crate) update_status: crate::update::Status,
    pub(crate) notify: Option<crate::shell::Notify>,
    config: Config,
    recovery: config::Recovery,
    recovery_shown: bool,
    nav: navigation::Navigation,
    has_package: bool,
    pub hold_frame: Option<Instant>,
    pub editing_note: bool,
    pub changed_mod: Option<Destination>,
    pub refresh_changed: bool,
    tab: Tab,
    targets: Vec<(Area, Action)>,
    scroll: i32,
    limit: i32,
    focus: Option<Field>,
    overflow: Option<Field>,
    drafts: [String; 8],
    committed: Config,
    hub: String,
    check: Option<std::sync::Arc<Address>>,
    checking: std::sync::Weak<Address>,
    pub logout: bool,
    picker: machines::Picker,
    collapsed: [bool; 17],
    landing: Option<&'static str>,
    reveal: bool,
    row_y: Option<i32>,
    held: Option<(Action, Instant)>,
    readings: Vec<(String, String)>,
    pub remote: connected::Section,
    pub ask_available: bool,
    pub home_available: bool,
    pub(crate) local_models_available: bool,
    pub(crate) sidebar_undo: Option<(SidebarItem, Instant)>,
    pub(crate) sidebar_reveal: Option<Destination>,
    cursor: usize,
    selected: bool,
    pub status: Option<(&'static str, bool)>,
    zoom_percent: u16,
    zoom_max: u16,
    zoom_request: Option<char>,
    positions: [Vec<(i32, usize)>; 8],
}

#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct Saved(Tab, i32);

impl crate::shell::restore::Valid for Saved {
    fn valid(&self) -> bool {
        use crate::shell::restore::offset;
        offset(self.1)
    }
}

impl Settings {
    pub fn snapshot(&self) -> Saved {
        Saved(self.tab, self.scroll)
    }

    pub fn restore(&mut self, saved: Saved) {
        self.tab = saved.0;
        self.scroll = saved.1;
    }
}

impl Default for Settings {
    fn default() -> Self {
        let (config, recovery) = Config::open(!crate::update::startup::control() && !crate::update::startup::probing());
        Self::from_config(config, recovery)
    }
}

impl Settings {
    fn from_config(config: Config, recovery: config::Recovery) -> Self {
        mods::activate(config.mods.as_deref());
        mods::package::register(config.local.as_ref());
        paint::apply(config.appearance);
        catalog::code_present(!config.code.is_empty());
        Self {
            update_status: Default::default(),
            notify: None,
            nav: Default::default(),
            has_package: false,
            hold_frame: None,
            changed_mod: None,
            refresh_changed: false,
            editing_note: false,
            drafts: [
                config.search.degoog.clone(),
                config.code.clone(),
                config.bots.clone(),
                String::new(),
                config.dictation.clone(),
                String::new(),
                String::new(),
                String::new(),
            ],
            committed: config.clone(),
            hub: String::new(),
            check: None,
            checking: Default::default(),
            logout: false,
            picker: Default::default(),
            collapsed: [
                false, false, true, false, false, false, true, true, false, false, true, true, true, true, true, true,
                true,
            ],
            landing: None,
            reveal: false,
            row_y: None,
            held: None,
            readings: Vec::new(),
            remote: Default::default(),
            ask_available: false,
            home_available: false,
            local_models_available: false,
            sidebar_undo: None,
            sidebar_reveal: None,
            config,
            recovery,
            recovery_shown: false,
            tab: Tab::default(),
            targets: Vec::new(),
            scroll: 0,
            limit: 0,
            focus: None,
            overflow: None,
            cursor: 0,
            selected: false,
            status: None,
            zoom_percent: 100,
            zoom_max: 175,
            zoom_request: None,
            positions: Default::default(),
        }
    }

    #[cfg(test)]
    pub(crate) fn isolated() -> Self {
        Self::from_config(Config::default(), config::Recovery::Blocked)
    }

    pub fn set_zoom_percent(&mut self, pct: u16, max: u16) {
        self.zoom_percent = pct;
        self.zoom_max = max;
    }

    pub fn take_zoom(&mut self) -> Option<char> {
        self.zoom_request.take()
    }

    pub fn code_origin(&self) -> &str {
        &self.config.code
    }

    pub fn origins(&self) -> (String, String) {
        (self.config.code.clone(), self.config.bots.clone())
    }

    pub fn set_origins(&mut self, code: &str, bots: &str) {
        let mut changed = false;
        for (field, raw, saved) in
            [(Field::Code, code, &mut self.config.code), (Field::Bots, bots, &mut self.config.bots)]
        {
            let value = if raw.trim().is_empty() {
                String::new()
            } else if let Some(value) = origin(raw) {
                value
            } else {
                continue;
            };
            if *saved != value {
                saved.clone_from(&value);
                if self.focus != Some(field) {
                    self.drafts[field as usize] = value;
                }
                changed = true;
            }
        }
        if changed && !crate::update::startup::control() {
            self.save();
        }
    }

    pub fn dictation(&self) -> &str {
        if !self.prefs().dictation_enabled {
            return "";
        }
        &self.config.dictation
    }

    #[cfg(test)]
    pub fn set_dictation(&mut self, url: &str) {
        self.config.dictation = crate::dictation::endpoint(url).unwrap_or_default();
    }

    pub(crate) fn edit_sidebar(&mut self, edit: impl FnOnce(&mut config::Sidebar)) -> Option<&'static str> {
        edit(&mut self.config.prefs.sidebar);
        if self.config.prefs.sidebar != self.committed.prefs.sidebar {
            self.save();
            if let Some((message, true)) = self.status {
                return Some(message);
            }
        }
        None
    }

    pub(crate) fn hide_item(&mut self, item: SidebarItem) -> Option<&'static str> {
        let error = self.edit_sidebar(|sidebar| {
            sidebar.hidden.insert(item.id().into());
        });
        if error.is_none() {
            self.sidebar_undo = Some((item, Instant::now() + Duration::from_secs(6)));
        }
        error
    }

    pub(crate) fn restore_item(&mut self, item: Option<SidebarItem>) -> Option<&'static str> {
        let error = self.edit_sidebar(|sidebar| sidebar.restore(item));
        if error.is_none() {
            self.sidebar_undo = None;
            self.sidebar_reveal = item.map(SidebarItem::parent);
        }
        error
    }

    pub fn fold(&self) -> Option<bool> {
        self.config.prefs.fold
    }

    pub fn set_fold(&mut self, fold: bool) {
        if self.fold() != Some(fold) {
            self.config.prefs.fold = Some(fold);
            self.save();
        }
    }

    pub fn show_tabs(&self) -> bool {
        self.config.prefs.show_tabs
    }

    pub(crate) fn resize_sidebar(&mut self, width: Option<u16>) {
        // Dragging into icon mode keeps the most recent expanded width.
        self.config.prefs.fold = Some(width.is_none());
        if width.is_some() {
            self.config.prefs.sidebar_width = width;
        }
        self.save();
    }

    pub fn set_sidebar_height(&mut self, height: u16) {
        if self.config.prefs.sidebar_height != Some(height) {
            self.config.prefs.sidebar_height = Some(height);
            self.save();
        }
    }

    pub fn search(&self) -> (&str, &str) {
        let engine = match self.config.search.engine {
            Engine::DuckDuckGo => "duckduckgo",
            Engine::Degoog => "degoog",
        };
        (engine, &self.config.search.degoog)
    }

    pub fn prefs(&self) -> &config::Prefs {
        &self.config.prefs
    }

    pub(crate) fn quota_order(&self) -> &[String] {
        self.config.quota_order.get(&self.hub).map_or(&[], Vec::as_slice)
    }

    pub(crate) fn set_quota_order(&mut self, order: Vec<String>) {
        self.config.quota_order.insert(self.hub.clone(), order);
        self.save();
    }

    pub(crate) fn home_pins(&self) -> &[String] {
        self.config.home_pins.get(&self.hub).map_or(&[], Vec::as_slice)
    }

    pub(crate) fn set_home_pins(&mut self, pins: &[String]) {
        self.config.home_pins.insert(self.hub.clone(), pins.to_vec());
        self.save();
    }

    pub(crate) fn model_server(&self) -> Option<&crate::local_models::server::GuestRef> {
        self.config.model_servers.get(&self.hub)
    }

    pub(crate) fn host_order(&self) -> &[String] {
        self.config.host_order.get(&self.hub).map_or(&[], Vec::as_slice)
    }

    pub(crate) fn set_host_order(&mut self, order: Vec<String>) {
        self.config.host_order.insert(self.hub.clone(), order);
        self.save();
    }

    pub fn set_hub(&mut self, base: &str) {
        self.hub = base.to_owned();
        crate::shell::identity::install(&self.hub, &self.config.machines);
        self.reset_fields();
    }

    fn reset_fields(&mut self) {
        self.drafts = [
            self.config.search.degoog.clone(),
            self.config.code.clone(),
            self.config.bots.clone(),
            self.hub.clone(),
            self.config.dictation.clone(),
            self.name(),
            String::new(),
            String::new(),
        ];
    }

    fn save(&mut self) {
        self.save_choice(None);
    }

    fn save_choice(&mut self, choice: Option<(&str, &str)>) {
        if self.recovery.warning().is_some() && !self.recovery_shown {
            self.config = self.committed.clone();
            self.reset_fields();
            self.status = self.recovery.warning();
            return;
        }
        match self.config.save_checked(&self.recovery, &self.committed, choice) {
            Ok(()) => {
                self.recovery = config::Recovery::Clean;
                let changed = self.committed.local != self.config.local;
                if changed {
                    mods::package::register(self.config.local.as_ref());
                }
                if changed || self.committed.machines != self.config.machines {
                    crate::shell::identity::install(&self.hub, &self.config.machines);
                }
                self.refresh_changed |= self.config.prefs.refresh != self.committed.prefs.refresh;
                self.committed = self.config.clone();
                paint::apply(self.config.appearance);
                catalog::code_present(!self.config.code.is_empty());
                self.status = Some(("Saved", false));
            }
            Err(e) => {
                self.config = self.committed.clone();
                self.status = Some((
                    match e.kind() {
                        std::io::ErrorKind::PermissionDenied => "Settings read-only",
                        std::io::ErrorKind::WouldBlock => "Settings busy",
                        std::io::ErrorKind::InvalidData => "Settings changed · reopen",
                        std::io::ErrorKind::StorageFull => "Disk full",
                        _ => "Settings not writable",
                    },
                    true,
                ));
            }
        }
        self.reset_fields();
    }

    fn edit(&mut self, field: Field) -> Vec<Effect> {
        self.checking = Default::default();
        self.overflow = None;
        self.focus = Some(field);
        self.cursor = self.drafts[field as usize].len();
        self.selected = false;
        self.status = None;
        vec![Effect::Focus(true), Effect::Redraw]
    }

    fn submit(&mut self, field: Field) -> Vec<Effect> {
        if self.overflow == Some(field) {
            self.focus = Some(field);
            self.status = Some(("Too long · 2,048 bytes maximum", true));
            return vec![Effect::Focus(true), Effect::Redraw];
        }
        let input = self.drafts[field as usize].trim();
        let value = match field {
            Field::GuestFilter | Field::Remote => Some(input.to_owned()),
            Field::Name => (input.chars().count() <= 64).then(|| input.to_owned()),
            Field::Hub => crate::hub::origin(input),
            _ if input.is_empty() => Some(String::new()),
            Field::Code => config::server_origin(input),
            Field::Speech => crate::dictation::endpoint(input),
            Field::DeGoog => template(input),
            _ => origin(input),
        };
        let Some(value) = value else {
            let effects = self.edit(field);
            self.status = Some((
                match field {
                    Field::Name => "64 characters maximum",
                    Field::Speech => "Use HTTPS with a path",
                    Field::DeGoog => "Use HTTPS and one %s",
                    Field::Hub => "Use HTTPS or loopback",
                    _ => "Use a server origin",
                },
                true,
            ));
            return effects;
        };
        self.focus = None;
        let effects = vec![Effect::Focus(false), Effect::Redraw];
        match field {
            Field::Hub => {
                if value != self.hub {
                    self.verify(Address::Hub(value));
                }
                self.reset_fields();
                return effects;
            }
            Field::DeGoog => {
                if value.is_empty() {
                    self.config.search.engine = Engine::DuckDuckGo;
                }
                self.config.search.degoog = value;
            }
            Field::Name => {
                self.customize(|m| m.name = value);
                return effects;
            }
            Field::Code if !value.is_empty() && value != self.config.code => {
                self.verify(Address::Code(value));
                return effects;
            }
            Field::Code => self.config.code = value,
            Field::Speech => self.config.dictation = value,
            Field::Remote => {
                self.status = self.remote.set_text(&value);
                return effects;
            }
            Field::GuestFilter | Field::Bots => return effects,
        }
        self.save();
        effects
    }

    fn guarded(&self, action: Action) -> bool {
        matches!(action, Action::Clear | Action::Logout | Action::RemoveSearch)
            || matches!(action,Action::Remote(i,Some(_)) if matches!(connected::CODE.rows[i].kind,connected::Kind::Retention(_)))
            || matches!(action,Action::Save(field) if self.disconnecting(field))
            || action == Action::Cache && self.prefs().instant_open
    }

    pub fn release(&mut self, x: i32, y: i32) -> Vec<Effect> {
        let Some((action, start)) = self.held.take() else { return vec![] };
        if start.elapsed() >= HOLD && self.targets.iter().any(|(area, a)| *a == action && area.contains(x, y)) {
            return self.activate(action);
        }
        self.hold_frame = None;
        vec![Effect::Redraw]
    }

    pub fn leave(&mut self) {
        self.nav = Default::default();
        self.overflow = None;
        self.check = None;
        self.checking = Default::default();
        self.held = None;
        self.hold_frame = None;
        self.focus = None;
        self.reset_fields();
        self.remote = Default::default();
        self.readings.clear();
        self.picker = Default::default();
    }

    pub fn connected_open(&self) -> bool {
        self.tab == Tab::Code
            && Destination::Code.enabled()
            && !self.collapsed[Group::Code as usize]
            && !self.collapsed[Group::Remote as usize]
    }

    fn activate(&mut self, action: Action) -> Vec<Effect> {
        self.checking = Default::default();
        let mut effects = vec![Effect::Focus(false), Effect::Redraw];
        self.focus = None;
        self.status = None;
        if !matches!(action, Action::Save(_) | Action::Edit(Field::Remote)) {
            self.reset_fields();
        }
        let appearance = &mut self.config.appearance;
        let prefs = &mut self.config.prefs;
        match action {
            Action::Section(tab) => {
                let effects = self.enter(tab.route());
                self.tab = tab;
                self.landing = None;
                self.reveal = false;
                return effects;
            }
            Action::Search => {
                self.nav.focus = true;
                return vec![Effect::Focus(true), Effect::Redraw];
            }
            Action::Result(i) => {
                if let Some((_, query)) = self.nav.results.get(i).cloned() {
                    return self.enter(&query);
                }
                return effects;
            }
            Action::Reload => {
                match config::directory()
                    .map_err(|_| "Missing profile")
                    .and_then(|root| mods::package::Package::load(&root, self.config.local.as_ref()))
                {
                    Ok(package) => self.config.local = Some(package),
                    Err(error) => {
                        self.status = Some((error, true));
                        return effects;
                    }
                }
            }
            Action::Package | Action::PackageRow => {
                if let Some(p) = &mut self.config.local {
                    if action == Action::Package {
                        p.enabled = !p.enabled;
                    } else if p.enabled {
                        p.shortcut = !p.shortcut;
                    }
                }
            }
            Action::ToggleMod(page) => {
                if page == Destination::Notes && page.enabled() && self.editing_note {
                    self.status = Some(("Save note first", true));
                    return effects;
                }
                let list = self.config.mods.get_or_insert_with(|| mods::optional().map(|e| e.id.into()).collect());
                if page.enabled() {
                    list.retain(|k| k != page.entry().id);
                } else {
                    list.push(page.entry().id.into());
                }
                self.save();
                let was = page.enabled();
                mods::activate(self.config.mods.as_deref());
                if was != page.enabled() {
                    self.changed_mod = Some(page);
                }
                self.targets.clear();
                return effects;
            }
            Action::AutoUpdate => prefs.auto_update = !prefs.auto_update,
            Action::Exchange => {
                if let Some(notify) = &self.notify {
                    self.update_status.exchange(notify.clone());
                }
                return effects;
            }
            Action::Close => return vec![Effect::Focus(false), Effect::Navigate("#/back".into())],
            Action::Logout => {
                self.logout = true;
                return effects;
            }
            Action::ModelServer(choice) => {
                if let Some(index) = choice {
                    let Some(guest) = self.picker.list.get(index).and_then(|m| m.guest.clone()) else { return effects };
                    self.config.model_servers.insert(self.hub.clone(), guest);
                } else {
                    self.config.model_servers.remove(&self.hub);
                }
                self.targets.clear();
            }
            Action::Machine(_) | Action::PackageIcon(_) | Action::Icon(_) | Action::Choose(_) => {
                self.machine_action(action);
                return effects;
            }
            Action::Collapse(group) => {
                let closed = &mut self.collapsed[group as usize];
                *closed = !*closed;
                if !*closed && matches!(group, Group::Machines | Group::LocalModels) {
                    effects.push(Effect::Get("/api/status".into()));
                }
                if !*closed && group == Group::Home {
                    effects.push(Effect::Get(crate::home::API.into()));
                }
                return effects;
            }
            Action::Motion(v) => appearance.reduce_motion = v,
            Action::Drawing(direct) => prefs.direct_drawing = direct,
            Action::Blocking => prefs.blocking = !prefs.blocking,
            Action::BrowserDrawing(direct) => prefs.browser_direct = direct,
            Action::SquareCorners => prefs.square_hyprland_corners = !prefs.square_hyprland_corners,
            Action::Warm => prefs.warm_code = !prefs.warm_code,
            Action::Clear | Action::Cache => {
                if (action == Action::Clear || prefs.instant_open) && crate::hub::Binding::clear_snapshot().is_err() {
                    self.status = Some(("Cache not writable", true));
                    return effects;
                }
                if action == Action::Clear {
                    self.status = Some(("Cache cleared", false));
                    return effects;
                }
                prefs.instant_open = !prefs.instant_open;
            }
            Action::Startup(v) => prefs.resume = v,
            Action::Refresh(v) => prefs.refresh = v,
            Action::Commands => prefs.voice_commands = !prefs.voice_commands,
            Action::Ask => prefs.ask = !prefs.ask,
            Action::Dictation => {
                if self.config.dictation.is_empty() {
                    let effects = self.edit(Field::Speech);
                    self.status = Some(("Add a speech address", true));
                    return effects;
                }
                prefs.dictation_enabled = !prefs.dictation_enabled;
            }
            Action::Role(i) => {
                if let Some(pin) = self.config.home_highlights.get_mut(i) {
                    pin.next_role();
                }
            }
            Action::Pin(i) => {
                let Some((_, id)) = self.readings.get(i) else {
                    return effects;
                };
                let pins = &mut self.config.home_highlights;
                if let Some(j) = pins.iter().position(|p| p.entity_id == *id) {
                    pins.remove(j);
                } else if pins.len() < 12 {
                    pins.push(crate::home::Highlight::reading(id.clone()));
                } else {
                    self.status = Some(("12 highlights maximum", true));
                    return effects;
                }
            }
            Action::Remote(i, option) => {
                if connected::CODE.rows[i].kind == connected::Kind::Text
                    && let Some(data) = &self.remote.values
                {
                    self.drafts[Field::Remote as usize] = data.values[i].as_str().unwrap_or_default().to_owned();
                    self.remote.menu = Some(i);
                    return self.edit(Field::Remote);
                }
                self.status = self.remote.change(i, option);
                self.targets.clear();
                return effects;
            }
            Action::Zoom(key) => {
                self.zoom_request = Some(key);
                return effects;
            }
            Action::Theme(v) => appearance.theme = v,
            Action::Mode(v) => appearance.mode = v,
            Action::Accent(v) => appearance.accent = v,
            Action::Background(v) => appearance.canvas = v,
            Action::Font(v) => appearance.font = v,
            Action::Fold(v) => prefs.fold = v,
            Action::Visibility(item) => {
                if prefs.sidebar.hidden.contains(item.id()) || prefs.sidebar.hidden.contains(item.parent().entry().id) {
                    self.restore_item(Some(item));
                } else {
                    self.hide_item(item);
                }
                return effects;
            }
            Action::ShowTabs => prefs.show_tabs = !prefs.show_tabs,
            Action::Engine(v) => self.config.search.engine = v,
            Action::OpenCode => return vec![Effect::Focus(false), Effect::External(self.config.code.clone())],
            Action::Edit(field) => return self.edit(field),
            Action::Save(field) => return self.submit(field),
            Action::RemoveSearch => {
                self.drafts[Field::DeGoog as usize].clear();
                return self.submit(Field::DeGoog);
            }
        }
        self.save_choice(match action {
            Action::Mode(_) => Some(("appearance", "mode")),
            Action::Theme(_) => Some(("appearance", "theme")),
            Action::Accent(_) => Some(("appearance", "accent")),
            Action::Background(_) => Some(("appearance", "canvas")),
            Action::Font(_) => Some(("appearance", "font")),
            Action::Motion(_) => Some(("appearance", "reduce_motion")),
            Action::Startup(_) => Some(("prefs", "resume")),
            Action::Refresh(_) => Some(("prefs", "refresh")),
            Action::Fold(_) => Some(("prefs", "fold")),
            Action::Engine(_) => Some(("search", "engine")),
            _ => None,
        });
        effects
    }

    fn key(&mut self, field: Field, event: Input) -> Vec<Effect> {
        if matches!(event, Input::Enter) && self.disconnecting(field) {
            self.status = None;
            return vec![Effect::Redraw];
        }
        if matches!(event, Input::Enter) && self.overflow == Some(field) {
            return self.submit(field);
        }
        if matches!(event, Input::Text(_) | Input::Delete | Input::Backspace | Input::Shortcut('x')) {
            self.overflow = None;
        }
        let text = &mut self.drafts[field as usize];
        let pos = self.cursor;
        let prev = text[..pos].char_indices().next_back().map_or(0, |(i, _)| i);
        let next = text[pos..].chars().next().map_or(pos, |c| pos + c.len_utf8());
        let mut effects = vec![Effect::Redraw];
        match event {
            Input::Enter => return self.submit(field),
            Input::Escape | Input::Tab | Input::Blur => {
                self.focus = None;
                self.reset_fields();
                effects.push(Effect::Focus(false));
            }
            Input::Shortcut('a') => {
                self.cursor = text.len();
                self.selected = true;
                return effects;
            }
            Input::Shortcut('c') if self.selected => return vec![Effect::Copy(text.clone())],
            Input::Shortcut('x') if self.selected => {
                effects.push(Effect::Copy(std::mem::take(text)));
                self.cursor = 0;
            }
            Input::Left => self.cursor = if self.selected { 0 } else { prev },
            Input::Right => self.cursor = if self.selected { text.len() } else { next },
            Input::Home => self.cursor = 0,
            Input::End => self.cursor = text.len(),
            Input::Backspace | Input::Delete if self.selected => {
                text.clear();
                self.cursor = 0;
            }
            Input::Backspace => {
                text.replace_range(prev..pos, "");
                self.cursor = prev;
            }
            Input::Delete => text.replace_range(pos..next, ""),
            Input::Text(s) => {
                let s = s.trim_end_matches(['\r', '\n']);
                if s.len().saturating_add(if self.selected { 0 } else { text.len() }) > 2048 {
                    self.overflow = Some(field);
                    self.status = Some(("Too long · 2,048 bytes maximum", true));
                    return effects;
                }
                if s.is_empty() || s.contains(char::is_control) {
                    return Vec::new();
                }
                if self.selected {
                    text.clear();
                    self.cursor = 0;
                }
                text.insert_str(self.cursor, s);
                self.cursor += s.len();
            }
            _ => return Vec::new(),
        }
        self.status = None;
        self.selected = false;
        effects
    }
}

impl Screen for Settings {
    fn popup_open(&self) -> bool {
        true
    }

    fn before_caret(&self) -> Option<char> {
        if self.nav.focus {
            return self.nav.query.before_caret();
        }
        let draft = &self.drafts[self.focus? as usize];
        if self.selected { None } else { draft.get(..self.cursor)?.chars().next_back() }
    }

    fn enter(&mut self, query: &str) -> Vec<Effect> {
        self.update_status.load_offline();
        self.leave();
        self.status = None;
        self.ask_available = false;
        self.scroll = 0;
        self.targets.clear();
        let query = query.trim_start_matches('?');
        let mods_open = query == "tab=mods" || query == "row=local" && mods::package::with(|_| ()).is_some();
        self.has_package = mods_open
            && (self.config.local.is_some()
                || config::directory()
                    .is_ok_and(|dir| dir.join("mods/local/manifest.json").symlink_metadata().is_ok()));
        self.picker.selected = crate::shell::route::param(query, "machine");
        let id = match query {
            _ if !self.picker.selected.is_empty() => "machines",
            "tab=browser" | "tab=spaces" => "engine",
            "tab=appearance" => "theme",
            "tab=sidebar" => "sidebar",
            "tab=code" if !self.config.code.is_empty() => "checks",
            "tab=code" | "tab=bots" => "address",
            "tab=sign-out" => "logout",
            _ => query.strip_prefix("row=").unwrap_or_default(),
        };
        let (row, group) = if mods_open && id == "local" {
            (Some("local"), Group::Appearance)
        } else if id == "logout" {
            (Some("logout"), Group::General)
        } else if let Some((name, _, group, _)) = catalog::rows().find(|r| r.0 == id) {
            (Some(name), group)
        } else {
            (None, Group::General)
        };
        self.landing = row;
        self.reveal = row.is_some();
        self.tab = match group {
            _ if mods_open => Tab::Mods,
            _ if row == Some("sidebar") => Tab::Sidebar,
            Group::General => Tab::General,
            Group::Voice => Tab::Voice,
            Group::Home => Tab::Home,
            Group::Machines => Tab::Machines,
            Group::LocalModels => Tab::LocalModels,
            Group::Updates => Tab::Updates,
            Group::Browser => Tab::Browser,
            Group::Code | Group::Remote => Tab::Code,
            _ if connected::CODE.groups.iter().any(|(g, _)| *g == group) => Tab::Code,
            _ => Tab::Appearance,
        };
        if row.is_some() {
            self.collapsed[group as usize] = false;
            if self.tab == Tab::Code && group != Group::Code {
                self.collapsed[Group::Remote as usize] = false;
                self.collapsed[Group::Code as usize] = false;
            }
        }
        let mut effects = vec![Effect::Focus(false), Effect::Redraw];
        effects.extend(self.refresh());
        effects
    }

    fn refresh(&mut self) -> Vec<Effect> {
        if self.tab == Tab::Mods {
            return vec![];
        }
        let mut effects = Vec::new();
        if Destination::Agents.enabled() {
            effects.push(Effect::Get("/api/ask".into()));
        }
        if !self.collapsed[Group::Machines as usize]
            || Destination::LocalModels.enabled() && !self.collapsed[Group::LocalModels as usize]
        {
            effects.push(Effect::Get("/api/status".into()));
        }
        if Destination::Home.enabled() && self.home_available && !self.collapsed[Group::Home as usize] {
            effects.push(Effect::Get(crate::home::API.into()));
        }
        effects
    }

    fn update(&mut self, path: &str, status: u16, body: serde_json::Value) -> Vec<Effect> {
        if path == "/api/status" {
            self.picker.populate(body);
            if self.focus != Some(Field::Name) {
                self.drafts[Field::Name as usize] = self.name();
            }
            self.targets.clear();
        } else if path == crate::home::API {
            self.readings = crate::home::readings(body);
            self.targets.clear();
        } else if path == "/api/ask" {
            self.ask_available = status == 200 && body["enabled"] == true;
        }
        vec![Effect::Redraw]
    }

    fn input(&mut self, event: Input) -> Vec<Effect> {
        if matches!(event, Input::Blur) {
            self.held = None;
            self.nav.focus = false;
        }
        if let Input::Hover(x, y) = event {
            self.nav.hover = self.nav.area.is_some_and(|a| a.contains(x, y));
            return vec![];
        }
        if let Input::Scroll(delta) = event {
            if self.nav.hover && self.nav.limit > 0 {
                self.nav.scroll = self.nav.scroll.saturating_add(delta).clamp(0, self.nav.limit);
                return vec![Effect::Redraw];
            }
        } else if matches!(event, Input::Escape) {
            return self.activate(Action::Close);
        } else if self.nav.focus {
            return self.search_input(event);
        }
        let delta = match event {
            Input::Scroll(delta) => delta,
            _ if self.focus.is_some() => return self.key(self.focus.unwrap(), event),
            Input::Tab if Destination::Code.enabled() && self.tab == Tab::Code => return self.edit(Field::Code),
            Input::Tab if Destination::Browser.enabled() && self.tab == Tab::Browser => {
                return self.edit(Field::DeGoog);
            }
            Input::Tab => return self.activate(Action::Search),
            Input::Text(ref text) if text == "/" => return self.activate(Action::Search),
            Input::Down => 64,
            Input::Up => -64,
            Input::Home => -self.scroll,
            Input::End => self.limit,
            _ => return Vec::new(),
        };
        let scroll = self.scroll.saturating_add(delta).clamp(0, self.limit);
        if self.scroll == scroll {
            return Vec::new();
        }
        self.scroll = scroll;
        vec![Effect::Redraw]
    }

    fn clickable(&self, x: i32, y: i32) -> bool {
        self.targets.iter().any(|(area, _)| area.contains(x, y))
    }

    fn click(&mut self, x: i32, y: i32) -> Vec<Effect> {
        if let Some(&(_, action)) = self.targets.iter().find(|(area, _)| area.contains(x, y)) {
            if action == Action::Search {
                self.nav.query.click(x, y);
            } else {
                self.nav.focus = false;
            }
            if self.guarded(action) {
                self.held = Some((action, Instant::now()));
                self.status = None;
                return vec![Effect::Redraw];
            }
            let effects = self.activate(action);
            if let Action::Edit(field) = action
                && let Some(&(_, at)) = self.positions[field as usize].iter().min_by_key(|(px, _)| px.abs_diff(x))
                && self.drafts[field as usize].is_char_boundary(at)
            {
                self.cursor = at;
            }
            effects
        } else if std::mem::take(&mut self.nav.focus) || self.focus.take().is_some() {
            self.reset_fields();
            vec![Effect::Focus(false), Effect::Redraw]
        } else {
            Vec::new()
        }
    }

    fn draw(&mut self, c: &mut Canvas, _area: Area) {
        let popup = crate::popup::Popup::settings(c);
        self.targets.clear();
        let area = self.navigation(c, &popup);
        if area.w < 200 {
            return;
        }
        let mark = c.mark();
        let count = self.targets.len();
        c.set_bounds(Some(area));
        self.limit = render::draw(self, c, area);
        let old = self.scroll;
        if self.reveal
            && let Some(y) = self.row_y
        {
            self.reveal = false;
            if y > area.y + area.h - 38 || y < area.y + 32 {
                self.scroll = (y - area.y - 72).max(0);
            }
        }
        self.scroll = self.scroll.min(self.limit);
        if old != self.scroll {
            self.targets.truncate(count);
            c.rewind(mark);
            c.rect(area.x, area.y, area.w, area.h, crate::popup::surface());
            render::draw(self, c, area);
        }
        c.set_clip(None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modal_search_uses_palette_ranking_and_lands_on_editable_controls() {
        let mut s = Settings::default();
        s.enter("");
        let mut c = Canvas::new();
        let area = Area { x: 0, y: 0, w: 1440, h: 900 };
        c.start(1440, 900, 1.);
        s.draw(&mut c, area);
        assert!(s.tab == Tab::General);
        for (phrase, id) in [
            ("dark mode", "mode"),
            ("refresh fleet", "refresh"),
            ("dictation address", "speech"),
            ("keep code warm", "warm"),
        ] {
            s.input(Input::Text("/".into()));
            s.input(Input::Text(phrase.into()));
            s.input(Input::Enter);
            s.draw(&mut c, area);
            assert_eq!(s.landing, Some(id));
            assert!(s.row_y.is_some() && !s.nav.focus);
        }
        s.input(Input::Tab);
        assert!(s.focus == Some(Field::Code));
        for event in [s.input(Input::Escape), s.click(1, 300)] {
            assert!(event.iter().any(|e| matches!(e,Effect::Navigate(path) if path=="#/back")));
        }
    }

    #[test]
    fn overflowing_addresses_are_rejected_without_submitting_a_prefix() {
        let mut s = Settings::default();
        for field in [Field::Code, Field::Hub, Field::Speech, Field::DeGoog] {
            s.edit(field);
            s.input(Input::Shortcut('a'));
            let old = s.drafts[field as usize].clone();
            assert!(!s.input(Input::Text("a".repeat(2049))).is_empty());
            assert_eq!(s.drafts[field as usize], old);
            assert!(matches!(s.status, Some((_, true))));
            s.submit(field);
            assert!(s.take_check().is_none());
            assert!(matches!(s.status, Some((_, true))));
            s.input(Input::Text("a".repeat(2048)));
            assert_eq!(s.drafts[field as usize].len(), 2048);
            s.input(Input::Text("b".into()));
            assert!(matches!(s.status, Some((_, true))));
        }
    }

    #[test]
    fn motion_row_and_palette_agree_with_renderer_support() {
        let mut settings = Settings::default();
        let mut canvas = Canvas::new();
        canvas.start(1440, 900, 1.);
        settings.draw(&mut canvas, Area { x: 220, y: 0, w: 1220, h: 900 });
        assert_eq!(settings.targets.iter().any(|(_, a)| matches!(a, Action::Motion(_))), config::MOTION_AVAILABLE);
        assert_eq!(catalog::rows().any(|r| r.0 == "motion"), config::MOTION_AVAILABLE);
    }

    #[test]
    fn late_or_failed_checks_cannot_replace_origins() {
        let mut s = Settings::default();
        s.set_hub("https://old.example");
        let old = s.code_origin().to_string();
        s.verify(Address::Code("https://new.example".into()));
        let check = s.take_check().unwrap();
        s.edit(Field::Code);
        assert!(s.verified(&check, Ok(())).is_none());
        assert_eq!(s.code_origin(), old);
        s.verify(Address::Hub("https://wrong.example".into()));
        let check = s.take_check().unwrap();
        assert!(s.verified(&check, Err("Not a Superlab hub")).is_none());
        assert_eq!(s.hub, "https://old.example");
        assert!(matches!(s.status, Some(("Not a Superlab hub", true))));
    }

    #[test]
    fn compact_settings_respect_zoom_limits_and_never_focus_the_legacy_origin() {
        let mut s = Settings::default();
        s.set_zoom_percent(100, 100);
        let mut c = Canvas::new();
        let area = Area { x: 0, y: 0, w: 340, h: 280 };
        c.start(340, 280, 1.);
        s.draw(&mut c, area);
        s.input(Input::End);
        s.draw(&mut c, area);
        assert!(!s.targets.iter().any(|(_, action)| matches!(action, Action::Zoom('+' | '0'))));
        let (minus, _) = *s.targets.iter().find(|(_, action)| *action == Action::Zoom('-')).unwrap();
        assert!(s.clickable(minus.x, minus.y));
        s.click(minus.x, minus.y);
        assert_eq!(s.take_zoom(), Some('-'));
        assert_eq!(s.take_zoom(), None);

        s.enter("tab=code");
        s.draw(&mut c, area);
        assert!(!s.targets.iter().any(|(_, action)| matches!(action, Action::Edit(Field::Bots))));
        s.input(Input::Tab);
        assert!(s.focus == Some(Field::Code));
        s.input(Input::Tab);
        assert!(s.focus.is_none());
    }

    const SIDEBAR_TEST: &str =
        "settings::tests::sidebar_tab_hides_restores_and_offers_a_six_second_undo_in_a_private_profile";
    const SIDEBAR_CHILD: &str = "SUPERLAB_NATIVE_SIDEBAR_TEST_PROFILE";

    struct SidebarFixture {
        root: std::path::PathBuf,
    }

    impl SidebarFixture {
        /// Run the test body in a child process whose environment points
        /// XDG_CONFIG_HOME at a private directory. The test harness runs tests
        /// in parallel, so mutating the parent process environment is unsafe.
        fn new(name: &str) -> Option<Self> {
            if let Some(root) = std::env::var_os(SIDEBAR_CHILD) {
                return Some(Self { root: root.into() });
            }
            use std::os::unix::fs::DirBuilderExt;
            let root = std::env::temp_dir().join(format!("settings-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&root).unwrap();
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .arg("--exact")
                .arg(SIDEBAR_TEST)
                .arg("--nocapture")
                .env("XDG_CONFIG_HOME", &root)
                .env(SIDEBAR_CHILD, &root)
                .output()
                .unwrap();
            let _ = std::fs::remove_dir_all(&root);
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(
                output.status.success()
                    && stdout.contains(&format!("test {SIDEBAR_TEST} ... ok"))
                    && stdout.contains("1 passed"),
                "isolated sidebar test failed:\n{stdout}\n{stderr}"
            );
            None
        }

        fn profile(&self) -> std::path::PathBuf {
            self.root.join("superlab-native")
        }
    }

    #[test]
    fn sidebar_tab_hides_restores_and_offers_a_six_second_undo_in_a_private_profile() {
        let Some(fixture) = SidebarFixture::new("sidebar-tab") else { return };
        let mut s = Settings::default();
        for query in ["tab=sidebar", "row=sidebar"] {
            s.enter(query);
            assert!(s.tab == Tab::Sidebar);
            assert_eq!(s.landing, Some("sidebar"));
        }
        let note = SidebarItem::Page(Destination::Notes);
        let before = Instant::now();
        assert_eq!(s.hide_item(note), None);
        let after = Instant::now();
        assert!(s.prefs().sidebar.hidden.contains(note.id()));
        let (undo, due) = s.sidebar_undo.expect("hiding offers undo");
        assert_eq!(undo, note);
        assert!(due >= before + Duration::from_secs(6));
        assert!(due <= after + Duration::from_secs(6));
        let mut c = Canvas::new();
        let area = Area { x: 0, y: 0, w: 1440, h: 900 };
        c.start(1440, 900, 1.);
        s.draw(&mut c, area);
        assert!(s.targets.iter().any(|(_, action)| *action == Action::Visibility(note)));
        s.activate(Action::Visibility(note));
        assert!(!s.prefs().sidebar.hidden.contains(note.id()));
        assert!(s.sidebar_undo.is_none());
        assert_eq!(s.sidebar_reveal, Some(Destination::Notes));
        assert_eq!(s.status, Some(("Saved", false)));
        let quotas = SidebarItem::Child(crate::shell::chrome::Child::Ai(crate::ai::Tab::Quotas));
        assert_eq!(s.hide_item(quotas), None);
        assert!(s.prefs().sidebar.hidden.contains(quotas.id()));
        assert_eq!(s.sidebar_undo.map(|(item, _)| item), Some(quotas));
        assert_eq!(s.restore_item(Some(quotas)), None);
        assert!(!s.prefs().sidebar.hidden.contains(quotas.id()));
        assert!(s.prefs().sidebar.expanded.contains("agents"));
        assert_eq!(s.sidebar_reveal, Some(Destination::Agents));
        assert_eq!(s.hide_item(note), None);
        assert_eq!(s.hide_item(SidebarItem::Page(Destination::Maintenance)), None);
        assert_eq!(s.restore_item(None), None);
        assert!(s.prefs().sidebar.hidden.is_empty());
        assert!(s.sidebar_undo.is_none());
        assert!(s.sidebar_reveal.is_none());
        let saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(fixture.profile().join("settings.json")).unwrap()).unwrap();
        assert_eq!(saved["prefs"]["sidebar"]["hidden"], serde_json::json!([]));
    }
}
