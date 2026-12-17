pub mod chrome;
mod config;
mod dictate;
pub mod header;
pub mod identity;
mod input;
pub(crate) mod mods;
pub(crate) mod panes;
mod proof;
mod restart;
pub(crate) mod restore;
pub mod route;
mod shutdown;
mod signin;
mod transition;
mod worker;

use crate::{
    auth::Login,
    guest::{self, Host},
    hub::{self, Failure},
    paint::*,
    search::Search,
    settings::Settings,
    ui::{Area, Effect, Input, Screen},
};
use chrome::{Action, Chrome, Confirm};
pub use config::Config;
pub(crate) use input::character;
use proof::Proof;
use route::{Page, Route};
use serde_json::Value;
use shutdown::Shutdown;
use signin::SignIn;
use std::{
    sync::Weak,
    time::{Duration, Instant},
};
use winit::{
    event::{ElementState, MouseButton, WindowEvent},
    keyboard::{Key, NamedKey},
    window::CursorIcon,
};
pub use worker::Event;
pub use worker::Notify;
pub(crate) use worker::Scope;
pub use worker::SelectedFile;
use worker::{Job, Reply, Worker};

const BACKGROUND_FLEET: Duration = Duration::from_secs(60);
const BACKGROUND_POWER: Duration = Duration::from_secs(10);
const LOGIN: &str = "/api/auth/login";
const REAUTH: &str = "/api/auth/reauth";

use mods::Screens;

#[cfg(feature = "code-bench")]
pub(crate) mod bench;

pub struct Shell {
    pub redraw: bool,
    pub map_refresh: Option<crate::view::MapChange>,
    pub quit: bool,
    restart: restart::Pending,
    pub occluded: bool,
    pub(super) window_focused: bool,
    pub(super) mapping: Option<Box<crate::Mapping>>,
    pub cursor: (i32, i32),
    pub focused: bool,
    focus_id: u64,
    worker: Worker,
    scope: Scope,
    in_flight: usize,
    notes_save: Scope,
    bots_send: Scope,
    search_scope: Scope,
    search: Option<Search>,
    proof: Option<Proof>,
    shutdown: Option<Shutdown>,
    chrome: Chrome,
    settings: Settings,
    host: Host,
    screens: Screens,
    route: Route,
    panes: panes::Panes,
    scene: Option<transition::Scene>,
    history: Vec<Route>,
    login: Option<SignIn>,
    base: String,
    resuming: bool,
    root: std::path::PathBuf,
    binding: Option<hub::Binding>,
    restart_snapshot: Option<(hub::Binding, restore::Restart)>,
    resume_scope: Scope,
    retry_at: Option<Instant>,
    age_at: Option<Instant>,
    pending_g: Option<Instant>,
    refresh_at: Option<Instant>,
    slow_polls: bool,
    guest_at: Option<Instant>,
    /// One short line about a clipboard or dictation failure, until the next input.
    notice: Option<&'static str>,
    dictation: dictate::State,
    page_visible: bool,
    cleanup: Vec<std::sync::mpsc::Receiver<()>>,
}

impl Drop for Shell {
    fn drop(&mut self) {
        self.with_other(|s| s.visibility(false));
        self.visibility(false);
        let deadline = Instant::now() + Duration::from_secs(2);
        for done in self.cleanup.drain(..) {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            let _ = done.recv_timeout(remaining);
        }
    }
}

#[cfg(test)]
#[test]
fn forge_poll_requires_a_focused_visible_window() {
    let root = std::env::temp_dir().join(format!("forge-focus-{}", std::process::id()));
    let config = Config { root, hub: String::new(), code: None, bots: None, stdin: false };
    let mut shell = Shell::new(config, std::sync::Arc::new(|_| true));
    shell.login = None;
    shell.route = Page::Forge.into();
    shell.screens.forge.update("/api/jobs?limit=100", 200, serde_json::json!([]));
    shell.guest_event(&WindowEvent::Focused(true));
    assert!(shell.deadline().is_some());
    shell.guest_event(&WindowEvent::Focused(false));
    assert!(shell.deadline().is_none());
    // A conditional list reply can request options after losing focus.
    shell.request(false, "GET", "/api/jobs/options".into(), Value::Null);
    assert_eq!(shell.in_flight, 0);
    shell.guest_event(&WindowEvent::Focused(true));
    shell.occlude(true);
    assert!(shell.deadline().is_none());
}

#[cfg(test)]
#[test]
fn home_in_the_other_pane_polls_while_visible_without_keyboard_focus() {
    let config = Config { root: std::env::temp_dir(), hub: String::new(), code: None, bots: None, stdin: false };
    let mut shell = Shell::new(config, std::sync::Arc::new(|_| true));
    shell.login = None;
    shell.resuming = false;
    shell.route = Page::Notes.into();
    shell.window_focused = false;
    shell.panes.other = Some(panes::Pane::new(Page::Home));
    shell.with_other(|s| {
        s.enter_route(true, false);
        assert!(s.page_visible);
        s.page_timer(Instant::now());
        assert_eq!(s.in_flight, 1);
    });
    assert_eq!(shell.in_flight, 0);
    shell.occlude(true);
    shell.with_other(|s| {
        s.screens.home.update(crate::home::API, 200, serde_json::json!({"revision":1,"stale":false,"entities":[]}));
        assert!(s.page_timer(Instant::now() + Duration::from_secs(1)).is_none());
        assert_eq!(s.in_flight, 1);
    });
    shell.occlude(false);
    shell.with_other(|s| {
        s.page_timer(Instant::now());
        assert_eq!(s.in_flight, 2);
    });
}

#[cfg(test)]
#[test]
fn forge_mod_forgets_jobs_history_and_timer_until_reenabled() {
    let root = std::env::temp_dir().join(format!("forge-switch-{}", std::process::id()));
    let config = Config { root, hub: String::new(), code: None, bots: None, stdin: false };
    let mut shell = Shell::new(config, std::sync::Arc::new(|_| true));
    shell.login = None;
    shell.window_focused = true;
    shell.route = Page::Forge.into();
    let list = "/api/jobs?limit=100";
    let jobs = serde_json::json!([{"id":1,"repo":"atlas","recipe":"test","state":"running"}]);
    shell.screens.forge.update(list, 200, jobs.clone());
    let now = Instant::now();
    assert!(shell.page_timer(now).is_some());
    let others: Vec<_> = mods::optional().filter(|e| e.page != Page::Forge).map(|e| e.id.into()).collect();
    mods::activate(Some(&others));
    assert!(shell.page_timer(now + Duration::from_secs(5)).is_none());
    assert_eq!(shell.in_flight, 0);
    shell.history.push(Page::Forge.into());
    shell.route = Page::Settings.into();
    shell.settings.changed_mod = Some(Page::Forge);
    shell.sync_mods();
    assert!(shell.history.is_empty());
    assert!(shell.screens.forge.deadline().is_none());
    for link in ["#/jobs?job=1", "#/jobs?repo=atlas", "#/jobs?view=queue", "#/forge"] {
        assert!(Route::parse(link).is_none());
    }
    assert_eq!(Route::parse("#/jobs").unwrap().page, Page::Workloads);
    for path in [list, crate::forge::OPTIONS, "/api/jobs/1"] {
        shell.request(false, "GET", path.into(), Value::Null);
    }
    assert_eq!(shell.in_flight, 0);
    mods::activate(None);
    shell.settings.changed_mod = Some(Page::Forge);
    shell.sync_mods();
    shell.route = Route::parse("#/jobs?view=queue").unwrap();
    assert!(shell.page_timer(now).is_none());
    shell.screens.forge.update(list, 200, jobs);
    assert!(shell.page_timer(now).is_some());
}

impl Shell {
    pub fn new(config: Config, notify: Notify) -> Self {
        Self::with_settings(config, notify, Settings::default())
    }

    #[cfg(test)]
    pub(crate) fn new_isolated(config: Config, notify: Notify) -> Self {
        Self::with_settings(config, notify, Settings::isolated())
    }

    fn with_settings(config: Config, notify: Notify, mut settings: Settings) -> Self {
        let probing = crate::update::startup::probing();
        let restarting = !probing
            && !config.stdin
            && std::env::var_os("SUPERLAB_RESTART").as_deref() == Some(std::ffi::OsStr::new("1"));
        let restart_snapshot = restarting.then(|| restore::Restart::load(&config.hub)).flatten();
        let saved = if probing || restarting {
            None
        } else {
            hub::Binding::load(
                &config.root,
                &config.hub,
                config.stdin || !settings.prefs().instant_open || !settings.prefs().resume,
            )
        };
        let resume_scope = Scope::default();
        let worker = Worker::start(notify.clone(), config.root.clone());
        settings.notify = Some(notify.clone());
        let mut host = Host::new(config.root.clone(), move || {
            notify(Event::Guest);
        });
        host.browser.set_blocking(settings.prefs().blocking, &host.engine);
        host.engine.drawing(settings.prefs().direct_drawing, settings.prefs().browser_direct);
        settings.set_hub(&config.hub);
        let (code, bots) = settings.origins();
        settings.set_origins(config.code.as_deref().unwrap_or(&code), config.bots.as_deref().unwrap_or(&bots));
        let base = config.hub;
        let scope = Scope::default();
        let resuming = !probing && !base.is_empty() && !config.stdin;
        if config.stdin && !probing {
            worker.send(&scope, Job::Stdin(base.clone()));
        } else if resuming {
            worker.send(if saved.is_some() { &resume_scope } else { &scope }, Job::Resume(base.clone()));
        }
        let mut shell = Self {
            worker,
            host,
            settings,
            base: base.clone(),
            login: Some(SignIn::new(base)),
            resuming,
            root: config.root,
            binding: None,
            restart_snapshot,
            resume_scope,
            retry_at: None,
            age_at: None,
            scope,
            in_flight: 0,
            screens: Screens::default(),
            chrome: Chrome::default(),
            route: Page::Hosts.into(),
            panes: Default::default(),
            scene: None,
            history: Vec::new(),
            search: None,
            search_scope: Scope::default(),
            notes_save: Scope::default(),
            bots_send: Scope::default(),
            proof: None,
            shutdown: None,
            cursor: (0, 0),
            focused: false,
            focus_id: 0,
            pending_g: None,
            redraw: true,
            map_refresh: None,
            quit: false,
            restart: restart::Pending::default(),
            occluded: false,
            window_focused: false,
            mapping: None,
            refresh_at: None,
            slow_polls: false,
            guest_at: None,
            notice: None,
            dictation: dictate::State::default(),
            page_visible: false,
            cleanup: Vec::new(),
        };
        let effects = shell.screen().enter("");
        shell.effects(effects, false);
        if let Some((binding, last)) = saved {
            shell.restore(binding, last);
        }
        shell.sync_visibility();
        shell
    }

    pub fn first_frame(&mut self) {
        self.settings.update_status.load_offline();
        if let Some(notify) = &self.settings.notify {
            crate::update::restart::start(notify.clone());
            crate::update::start(notify.clone(), self.settings.prefs().auto_update);
        }
    }

    fn fleet(&self) -> bool {
        self.login.is_none() && self.route.page.fleet()
    }
    fn model_outage(&self) -> bool {
        self.login.is_none() && self.route.page == Page::LocalModels && self.screens.local_models.offline()
    }

    fn drawer(&self) -> bool {
        self.fleet() && self.screens.fleet.detail.is_some() && matches!(self.screens.fleet.data, Some(Ok(_)))
    }
    fn covered(&mut self) -> bool {
        if self.chrome.overlay() || self.login.is_some() {
            return false;
        }
        if self.fleet() { self.drawer() } else { self.screen().popup_open() }
    }

    pub fn popup_key(&mut self, event: &winit::event::KeyEvent, mods: winit::keyboard::ModifiersState) -> bool {
        if !event.state.is_pressed() || self.overlay() || !self.covered() {
            return false;
        }
        if mods.alt_key() {
            return event.logical_key != Key::Named(NamedKey::ArrowLeft);
        }
        if mods.control_key() || mods.super_key() {
            return matches!(character(&event.logical_key, event.physical_key), Some('b' | ','));
        }
        if self.route.page == Page::Settings && !self.focused && event.text.as_deref() == Some("/") {
            self.input(Input::Text("/".into()));
            return true;
        }
        false
    }

    fn overlay(&self) -> bool {
        self.search.is_some() || self.chrome.overlay() || self.proof.is_some() || self.shutdown.is_some()
    }
    fn guest_visible(&self) -> bool {
        self.guest()
            || (!self.occluded && self.login.is_none() && !self.overlay() && self.other_page().is_some_and(Page::guest))
    }

    fn guest(&self) -> bool {
        !self.occluded && self.login.is_none() && self.route.page.guest() && !self.overlay()
    }

    fn sidebar_available(&mut self) -> bool {
        self.login.is_none()
            && self.search.is_none()
            && self.proof.is_none()
            && self.shutdown.is_none()
            && self.chrome.context.is_none()
            && self.chrome.confirm.is_none()
            && !self.chrome.spaces
            && self.chrome.drag.is_none()
            && !self.covered()
            && (!self.guest() || !self.host.has_overlay())
    }

    pub fn on_sidebar_divider(&mut self) -> bool {
        self.chrome.divider.dragging()
            || self.chrome.divider.hit(self.chrome.rail_point(self.cursor)) && self.sidebar_available()
    }

    pub fn on_sidebar_edge(&mut self) -> bool {
        self.chrome.resizing()
            || self.chrome.edge_hit(self.cursor) && !self.chrome.divider.dragging() && self.sidebar_available()
    }

    /// The guest page's cursor under the pointer, unless a native overlay covers the page.
    pub fn guest_cursor(&self) -> Option<CursorIcon> {
        if !self.overlay() && self.divider_cursor() {
            return Some(CursorIcon::ColResize);
        }
        self.guest_visible().then(|| self.host.cursor()).flatten()
    }

    pub fn ime(&self) -> bool {
        self.chrome.focus.is_none() && (self.focused || self.guest())
    }
    pub fn title(&self) -> &'static str {
        if self.login.is_some() { "Sign in" } else { self.route.page.label() }
    }
    pub fn clickable(&mut self, x: i32, y: i32) -> bool {
        if let Some(proof) = &self.proof {
            return proof.cancel.contains(x, y) || proof.prompt.clickable(x, y);
        }
        if let Some(review) = &self.shutdown {
            return review.hit((x, y)).is_some();
        }
        if let Some(search) = &self.search {
            return search.clickable(x, y);
        }
        if self.login.is_none() && !self.covered() && self.chrome.hit((x, y)).is_some() {
            return true;
        }
        if self.chrome.overlay() {
            return false;
        }
        if self.over_other() && !self.covered() {
            return self.with_other(|s| s.page_clickable(x, y)).unwrap_or(false);
        }
        self.page_clickable(x, y)
    }

    fn page_clickable(&mut self, x: i32, y: i32) -> bool {
        if self.fleet() { self.screens.fleet.clickable(x, y) } else { self.screen().clickable(x, y) }
    }

    fn focus(&mut self, on: bool) {
        self.focus_id = self.focus_id.wrapping_add(1);
        self.focused = on;
        self.pending_g = None;
    }

    fn close_overlay(&mut self) {
        if self.search.take().is_some() {
            self.search_scope = Scope::default();
        }
        self.chrome.dismiss();
        self.focus(false);
        self.redraw = true;
    }

    fn retire_requests(&mut self) {
        // Route-scoped replies are discarded. Retire loaders that would otherwise
        // keep waiting for their last request on the next visit.
        if std::mem::take(&mut self.in_flight) > 0 {
            match self.route.page {
                Page::Agents => self.screens.ai.interrupt(),
                Page::Forge => self.screens.forge = Default::default(),
                Page::Maintenance => self.screens.maintenance = Default::default(),
                _ => {}
            }
        }
    }

    fn available(&self, page: Page) -> bool {
        page.enabled()
            && (page != Page::Home || self.chrome.home)
            && (page != Page::LocalModels || self.chrome.local_models)
    }

    fn navigate(&mut self, route: Route, remember: bool, trusted: bool) {
        if self.login.is_some() || self.proof.is_some() || self.shutdown.is_some() {
            return;
        }
        if !self.available(route.page) {
            return;
        }
        if route.page == Page::Settings && self.panes.other.is_some() {
            self.make_full();
        }
        if self.other_page() == Some(route.page) {
            self.close_overlay();
            self.focus_other();
            if route.query.is_empty() {
                return;
            }
        }
        self.screens.fleet.reorder.cancel();
        self.screens.ai.reorder().cancel();
        let change = self.route.page != route.page;
        if change {
            self.visibility(false);
        }
        self.close_overlay();
        if self.route.page.guest() && route.page == Page::Settings {
            self.host.suspend();
        } else if (self.route.page.guest() || self.route.page == Page::Settings)
            && !route.page.guest()
            && route.page != Page::Settings
        {
            if let Some(other) = self.other_page().filter(|p| p.guest()) {
                self.host.pane_focus(other, false);
                self.host.blur();
            } else {
                self.host.leave();
            }
        }
        self.retire_requests();
        // The browser owns tab/space history. Replaying a "new" command
        // when returning from another page would create a second tab.
        if remember
            && route != self.route
            && !(route.page == Page::Settings && self.route.page == Page::Settings)
            && !(route.page == Page::Browser && self.route.page == Page::Browser)
        {
            if self.history.len() >= 100 {
                self.history.remove(0);
            }
            self.history.push(self.route.clone());
        }
        if self.route.page == Page::Settings {
            self.settings.leave();
            self.host.engine.close_settings();
        }
        if !self.other_page().is_some_and(Page::fleet) {
            self.screens.fleet.power_row.pending.clear();
        }
        self.route = route;
        self.scope = Scope::default();
        self.refresh_at = None;
        self.enter_route(change, trusted);
    }

    fn enter_route(&mut self, change: bool, trusted: bool) {
        self.sync_fleet_views();
        let page = self.route.page;
        if page == Page::Settings {
            self.schedule_fleet();
            self.settings.home_available = self.chrome.home && Page::Home.enabled();
        }
        if page == Page::Settings
            && let Some(key) = self.screens.fleet.personalize.take()
        {
            self.route.query = identity::route(&key);
        }
        let query = self.route.query.clone();
        if page.fleet() {
            self.screens.fleet.enter(page, &query);
            if self.settings.prefs().refresh != crate::settings::config::Refresh::Manual
                || self.screens.fleet.cached
                || !matches!(self.screens.fleet.data, Some(Ok(_)))
            {
                self.refresh();
            } else {
                self.redraw = true;
            }
            return;
        }
        if page.guest() {
            let code = self.settings.origins().0;
            if Page::Code.enabled() {
                self.host.set_origins(&code);
            }
            let (target, origin) = match page {
                Page::Code => (guest::Page::Code, code.as_str()),
                _ => (guest::Page::Browser, self.base.as_str()),
            };
            if self.other_page().is_some_and(Page::guest) {
                self.host.select_pane(target, origin, trusted && page == Page::Code);
            } else {
                self.host.select(target, origin, trusted && page == Page::Code);
            }
            if page == Page::Browser {
                self.route.query.clear();
                let space = route::param(&query, "space");
                if !space.is_empty() {
                    self.host.browser.switch_space(&space);
                }
                if let Ok(tab) = route::param(&query, "tab").parse() {
                    self.host.browser.switch_tab(tab);
                }
            }
        }
        if page == Page::LocalModels {
            self.screens.local_models.selected = self.settings.model_server().cloned();
        }
        if page == Page::Home {
            self.screens.home.load_pins(self.settings.home_pins());
        }
        let effects = self.screen().enter(&query);
        if change {
            self.sync_visibility();
        }
        self.effects(effects, false);
    }

    pub fn back(&mut self) {
        if self.overlay() || self.route.page != Page::Settings && self.covered() {
            self.input(Input::Escape);
        } else if self.route.page == Page::Bots
            && let Some(effects) = self.screens.bots.back()
        {
            self.effects(effects, false);
        } else if let Some(route) = self.history.pop() {
            self.navigate(route, false, false);
        } else if self.route.page == Page::Settings {
            self.navigate(Page::Hosts.into(), false, false);
        }
    }

    fn schedule_fleet(&mut self) {
        use crate::settings::config::Refresh;
        self.refresh_at = match self.settings.prefs().refresh {
            Refresh::Manual => None,
            _ if self.slow_polls => Some(Instant::now() + BACKGROUND_FLEET),
            Refresh::Fast => Some(Instant::now() + Duration::from_secs(10)),
            Refresh::Normal => Some(Instant::now() + Duration::from_secs(30)),
        };
    }

    pub fn refresh(&mut self) {
        if self.overlay() || self.login.is_some() {
            return;
        }
        if self.resuming {
            if self.retry_at.is_some() {
                self.retry_at = Some(Instant::now());
            }
            return;
        }
        // The model snapshot has its own refresh timer, independent of Fleet.
        if !self.model_outage() {
            self.refresh_at = None;
        }
        if self.fleet() {
            let view = &mut self.screens.fleet;
            if !view.busy {
                view.busy = true;
                self.worker.send(&self.scope, Job::Fleet(view.minutes));
            }
            // Without a drawer the Workloads view has no busy indicator.
            if self.route.page == Page::Workloads && view.detail.is_none() && matches!(view.data, Some(Ok(_))) {
                return;
            }
        } else {
            if self.route.page == Page::Settings {
                self.schedule_fleet();
            }
            let effects = self.screen().refresh();
            self.effects(effects, false);
        }
        self.redraw = true;
    }

    fn sign_out(&mut self, expired: bool) {
        self.with_other(|s| s.visibility(false));
        self.panes = Default::default();
        self.visibility(false);
        self.cancel_dictation();
        self.dictation.heard = None;
        if let Some(binding) = self.binding.take() {
            binding.sign_out(&self.base);
        }
        self.resume_scope = Scope::default();
        self.retry_at = None;
        self.age_at = None;
        self.resuming = false;
        self.worker.expired();
        identity::learn(&[], &[]);
        self.close_overlay();
        self.scope = Scope::default();
        self.notes_save = Scope::default();
        self.bots_send = Scope::default();
        self.in_flight = 0;
        self.worker.send(&self.scope, Job::Logout);
        self.host.engine.close_settings();
        self.settings.leave();
        self.host.logout();
        self.screens = Screens::default();
        self.route = Page::Hosts.into();
        self.history.clear();
        self.refresh_at = None;
        self.proof = None;
        self.shutdown = None;
        self.chrome = Chrome::default();
        self.login = Some(SignIn::new(self.base.clone()));
        let effects = self.screen().enter(if expired { "expired" } else { "" });
        self.effects(effects, false);
    }

    fn confirm(&mut self, quit: bool) {
        // A prompt over the window, or quitting, ends a dictation: nothing records or uploads behind it.
        self.cancel_dictation();
        let dirty = self.screens.notes.dirty();
        if quit && !dirty {
            self.quit = true;
            return;
        }
        if self.proof.is_some() {
            self.cancel_proof();
        }
        self.close_overlay();
        self.host.suspend();
        self.shutdown = None;
        self.screens.fleet.detail = None;
        self.chrome.confirm = Some(if quit {
            Confirm::Quit
        } else if dirty {
            Confirm::Discard
        } else {
            Confirm::Logout
        });
    }

    pub fn zoom_result(&mut self, ok: bool) {
        self.settings.status = Some(if ok { ("Saved", false) } else { ("Zoom not writable", true) });
    }

    pub fn release_screen(&mut self) {
        if self.login.is_none() && !self.fleet() && !self.route.page.guest() && self.route.page != Page::Settings {
            let (x, y) = self.cursor;
            let effects = self.screen().release(x, y);
            self.effects(effects, false);
        }
    }

    pub fn release_setting(&mut self) {
        if self.login.is_some() || self.route.page != Page::Settings || self.overlay() {
            return;
        }
        let effects = self.settings.release(self.cursor.0, self.cursor.1);
        self.effects(effects, false);
        if std::mem::take(&mut self.settings.logout) {
            self.change_hub(None);
        }
    }

    fn change_hub(&mut self, next: Option<String>) {
        if self.screens.notes.dirty() {
            self.settings.status = Some(("Save note first", true));
            return;
        }
        if let Some(base) = next {
            if config::save_origin(&self.root, &base).is_err() {
                self.settings.status = Some(("Hub address not writable", true));
                return;
            }
            self.sign_out(false);
            self.base = base.clone();
            self.login = Some(SignIn::new(base));
            let effects = self.screen().enter("");
            self.effects(effects, false);
        } else {
            self.sign_out(false);
        }
    }

    pub fn close_requested(&mut self) {
        self.confirm(true);
    }

    fn cancel_proof(&mut self) {
        if let Some(proof) = self.proof.take() {
            self.focus(false);
            if self.shutdown.take().is_some() || proof.path == "/api/power/execute" {
                self.redraw = true;
                return;
            }
            let effects = self.screen().update(&proof.path, 403, proof.error);
            self.effects(effects, false);
            self.redraw = true;
        }
    }

    fn request(&mut self, search: bool, method: &'static str, path: String, body: Value) {
        if path.starts_with("/api/jobs") && !Page::Forge.enabled() {
            return;
        }
        // Conditional list replies can trigger a second fetch after a blur
        // or unmap. Check at dispatch too, before incrementing in_flight.
        if path == crate::forge::OPTIONS && self.route.page == Page::Forge && !self.visible() {
            return;
        }
        if path == REAUTH {
            if let Some(proof) = &self.proof {
                self.worker.send(&proof.scope, Job::Request("POST", path, body));
            }
            return;
        }
        if self.login.is_some() {
            if path == LOGIN && method == "POST" {
                let Some(origin) = body["origin"].as_str().and_then(hub::origin) else {
                    let effects = self.screen().update(LOGIN, 400, Value::Null);
                    self.effects(effects, false);
                    return;
                };
                self.resuming = false;
                self.restart_snapshot = None;
                self.scope = Scope::default();
                self.base = origin.clone();
                let token = body["token"].as_str().unwrap_or_default().to_owned();
                self.worker.send(&self.scope, Job::Login(origin, token));
            }
            return;
        }
        self.dispatch(search, method, Job::Request(method, path, body));
    }

    fn dispatch(&mut self, search: bool, method: &str, job: Job) {
        let scope = if search {
            &self.search_scope
        } else if self.route.page == Page::Notes && method != "GET" {
            &self.notes_save
        } else if self.route.page == Page::Bots && method == "POST" {
            &self.bots_send
        } else {
            self.in_flight += 1;
            &self.scope
        };
        self.worker.send(scope, job);
    }

    fn effects(&mut self, effects: Vec<Effect>, search: bool) {
        for effect in effects {
            match effect {
                Effect::StartModelServer(target) => {
                    if !search && self.model_outage() && !self.overlay() {
                        self.start_model_server(target);
                    }
                }
                Effect::Get(p) => self.request(search, "GET", p, Value::Null),
                Effect::Post(p, b) => self.request(search, "POST", p, b),
                Effect::Put(p, b) => self.request(search, "PUT", p, b),
                Effect::PickFile => {
                    if !search && let Some(target) = self.drop_target().map(str::to_owned) {
                        self.worker.pick_file(&self.scope, target);
                    }
                }
                Effect::SaveDownload(request) => {
                    if !search && self.login.is_none() && !self.overlay() {
                        self.in_flight += 1;
                        self.worker.send(&self.scope, Job::Download(Box::new(worker::Saving::new(request))));
                    }
                }
                Effect::Upload(chunk) => {
                    if !search && self.login.is_none() {
                        self.dispatch(false, "POST", Job::Upload(chunk));
                    }
                }
                Effect::Restart => {
                    if search && self.search.is_some() {
                        self.request_restart();
                    }
                    break;
                }
                Effect::Navigate(path) => {
                    if !search && self.overlay() {
                        continue;
                    }
                    if path.trim_start_matches(['#', '/']) == "back" {
                        self.back();
                        // A palette link dismisses the overlay before opening its URL.
                        if search {
                            continue;
                        }
                    } else if let Some(route) = Route::parse(&path) {
                        if search
                            && let Some(id) = route.query.strip_prefix("pane=")
                            && let Some(&(command, ..)) = panes::COMMANDS.iter().find(|(_, name, _, _)| id == *name)
                        {
                            self.close_overlay();
                            self.pane_command(command);
                        } else if search && route::param(&route.query, "split") == "1" {
                            let item = route::param(&route.query, "tab")
                                .parse()
                                .map(panes::PageRef::Tab)
                                .unwrap_or(panes::PageRef::Page(route.page));
                            self.open_beside(item);
                        } else {
                            self.navigate(route, true, search);
                        }
                    }
                    break;
                }
                Effect::External(url) => {
                    if !search && self.route.page == Page::Settings && url == self.settings.origins().0 {
                        self.navigate(Page::Code.into(), true, true);
                    } else {
                        self.open(url);
                    }
                    break;
                }
                Effect::Logout => {
                    self.confirm(false);
                    break;
                }
                Effect::Copy(text) => self.worker.send(&self.scope, Job::Copy(text)),
                Effect::CopyData(data) => self.worker.send(&self.scope, Job::CopyData(data)),
                Effect::Focus(on) if search == self.search.is_some() => self.focus(on),
                Effect::Focus(_) => {}
                Effect::Redraw => self.redraw = true,
            }
        }
        if self.route.page == Page::Home
            && let Some(message) = self.screens.home.save_pins(&mut self.settings)
        {
            self.notice = Some(message);
        }
        if let Some(candidate) = self.settings.take_check() {
            self.worker.send(&self.scope, Job::Check(candidate));
        }
        self.sync_mods();
        if std::mem::take(&mut self.settings.refresh_changed) {
            self.schedule_fleet();
        }
        if self.route.page == Page::Settings && !self.settings.connected_open() {
            self.host.engine.close_settings();
            self.settings.remote = Default::default();
        }
    }

    fn open(&mut self, url: String) {
        if Page::Browser.enabled()
            && self.login.is_none()
            && url::Url::parse(&url).is_ok_and(|u| {
                matches!(u.scheme(), "http" | "https") && u.username().is_empty() && u.password().is_none()
            })
        {
            self.navigate(Page::Browser.into(), true, false);
            self.host.browser.open_url(url);
            self.focus(false);
            self.poll_guest();
        }
    }

    pub fn event(&mut self, event: Event) {
        match event {
            Event::Installed(build) => {
                if let Some(search) = &mut self.search {
                    search.offer_restart(build.is_some() && self.route.page != Page::Settings);
                }
                self.restart.available = build;
                self.restart.checking = false;
                self.redraw = true;
            }
            Event::RestartChecked(build, launch) => self.finish_restart(build, launch),
            Event::Update(status) => {
                self.settings.update_status = status;
                self.redraw |= self.route.page == Page::Settings;
            }
            Event::Guest => self.poll_guest(),
            Event::Expired => {
                if self.login.is_none() && self.worker.expired() {
                    self.sign_out(true);
                    self.redraw = true;
                }
            }
            Event::Worker(ticket, reply) => {
                let other = self.panes.other.as_ref().is_some_and(|p| {
                    p.scope.owns(&ticket)
                        || (p.route.page == Page::Notes && self.notes_save.owns(&ticket))
                        || (p.route.page == Page::Bots && self.bots_send.owns(&ticket))
                        || (p.route.page.fleet()
                            && self
                                .panes
                                .fleet
                                .as_deref()
                                .unwrap_or(&self.screens.fleet)
                                .power_row
                                .pending
                                .values()
                                .any(|f| f.scope.owns(&ticket)))
                });
                if other {
                    self.with_other(|s| s.reply(ticket, reply));
                } else {
                    self.reply(ticket, reply);
                }
            }
        }
    }

    fn reply(&mut self, ticket: Weak<()>, reply: Reply) {
        if matches!(reply, Reply::Recorded | Reply::Dictation(_)) || self.dictation.resolving(&ticket) {
            self.dictation_reply(&ticket, reply);
            return;
        }
        if self.resume_scope.owns(&ticket) {
            match reply {
                Reply::SignedIn(result) => self.resume_reply(result),
                Reply::Response(_, 200, status) => {
                    self.chrome.home = status["home"] == true;
                    self.chrome.local_models = status["local_models"] == true;
                    self.settings.home_available = self.chrome.home && Page::Home.enabled();
                }
                _ => return,
            }
            self.redraw = true;
            return;
        }
        let search = self.search_scope.owns(&ticket);
        let save = self.notes_save.owns(&ticket);
        let send = self.bots_send.owns(&ticket);
        let proof_ticket = self.proof.as_ref().is_some_and(|proof| proof.scope.owns(&ticket));
        let shutdown = self.shutdown.as_ref().is_some_and(|review| review.scope.owns(&ticket));
        let power_target = self
            .screens
            .fleet
            .power_row
            .pending
            .iter()
            .find(|(_, flight)| flight.scope.owns(&ticket))
            .map(|(id, _)| id.clone());
        if !self.scope.owns(&ticket)
            && !search
            && !save
            && !send
            && !proof_ticket
            && !shutdown
            && power_target.is_none()
        {
            return;
        }
        let needs_draw = self.redraw;
        // Forge returns Redraw only when a conditional refresh changes the page.
        let forge_poll = self.route.page == Page::Forge
            && self.scope.owns(&ticket)
            && matches!(&reply, Reply::Response(path, _, _) if path.starts_with("/api/jobs?") || path == "/api/jobs/options");
        if !forge_poll && !matches!(&reply,Reply::Response(path,204,_) if path.starts_with("/api/home?")) {
            self.redraw = true;
        }
        if self.scope.owns(&ticket) && matches!(reply, Reply::Proof(..) | Reply::Response(..)) {
            self.in_flight = self.in_flight.saturating_sub(1);
        }
        match reply {
            Reply::Checked(candidate, result) => {
                if self.login.is_none() && self.route.page == Page::Settings {
                    let result = if self.overlay() { Err("Switch cancelled") } else { result };
                    if let Some(base) = self.settings.verified(&candidate, result) {
                        self.change_hub(Some(base));
                    }
                }
            }
            Reply::SignedIn(Ok(binding)) => {
                self.binding = binding;
                self.settings.set_hub(&self.base);
                self.resuming = false;
                self.login = None;
                if let Some((expected, snapshot)) = self.restart_snapshot.take()
                    && binding == Some(expected)
                    && expected.current(&self.root)
                {
                    self.restore_restart(expected, snapshot);
                } else {
                    self.navigate(Page::Hosts.into(), false, false);
                }
            }
            Reply::SignedIn(Err(err)) => {
                self.restart_snapshot = None;
                if self.resuming && matches!(err, Failure::Expired) {
                    let effects = self.screen().enter("expired");
                    self.effects(effects, false);
                } else if !self.resuming {
                    let status = if matches!(err, Failure::Unreachable | Failure::Unavailable) { 0 } else { 401 };
                    let effects = self.screen().update(LOGIN, status, Value::Null);
                    self.effects(effects, false);
                }
                self.resuming = false;
            }
            Reply::Fleet(minutes, result) => {
                let live = self.route.page == Page::Workloads
                    && !self.split()
                    && !self.overlay()
                    && !self.drawer()
                    && !self.resuming;
                let view = &mut self.screens.fleet;
                view.busy = false;
                if matches!(*result, Err(Failure::Expired | Failure::Login)) {
                    self.sign_out(true);
                } else if minutes != view.minutes {
                    self.refresh_at = Some(Instant::now());
                } else {
                    if let Ok(fleet) = result.as_ref() {
                        if live && !view.cached && matches!(view.data, Some(Ok(_))) {
                            self.redraw = needs_draw;
                            self.map_refresh = Some(if self.map_refresh.is_none() {
                                view.map_change(&fleet.status)
                            } else {
                                crate::view::MapChange::Scene
                            });
                        }
                        self.chrome.home = fleet.status.home;
                        self.chrome.local_models = fleet.status.local_models;
                    }
                    if result.is_ok() || !matches!(view.data, Some(Ok(_))) {
                        view.cached = false;
                        view.data = Some(*result);
                        view.reconcile();
                    } else {
                        view.cached = true;
                    }
                    if self.route.page != Page::LocalModels || self.model_outage() {
                        self.schedule_fleet();
                    }
                }
            }
            Reply::Response(_, 401, _) => self.sign_out(true),
            Reply::Response(path, status, body) if shutdown => self.shutdown_reply(path, status, body),
            Reply::Response(path, status, body)
                if (self.fleet() || self.route.page == Page::LocalModels) && path.starts_with("/api/power/") =>
            {
                if let Some(id) = power_target {
                    self.guest_reply(&id, &path, status, body);
                }
            }
            Reply::Proof(path, payload, error) => {
                self.close_overlay();
                self.proof = Some(Proof::new(&self.base, path, payload, error));
                self.focus(true);
            }
            Reply::Response(path, status, body) if path == REAUTH && proof_ticket => {
                if (200..300).contains(&status) {
                    if let Some(proof) = self.proof.take() {
                        if let Some(review) = &mut self.shutdown {
                            let ready = review.verified();
                            self.focus(ready);
                        } else if proof.path == "/api/power/execute" {
                            self.focus(false);
                            self.refresh();
                        } else {
                            self.focus(false);
                            self.in_flight += 1;
                            self.worker.send(&self.scope, Job::Retry(proof.path, proof.payload));
                        }
                    }
                } else if let Some(proof) = &mut self.proof {
                    let effects = proof.prompt.update(&path, status, body);
                    self.effects(effects, false);
                }
            }
            Reply::Response(path, status, body) => {
                let effects = if save {
                    let effects = self.screens.notes.update(&path, status, body);
                    if self.route.page != Page::Notes {
                        return;
                    }
                    effects
                } else if send {
                    let effects = self.screens.bots.update(&path, status, body);
                    if self.route.page != Page::Bots {
                        for effect in effects {
                            let job = match effect {
                                Effect::Post(path, body) => Job::Request("POST", path, body),
                                Effect::Upload(chunk) => Job::Upload(chunk),
                                _ => continue,
                            };
                            self.worker.send(&self.bots_send, job);
                        }
                        return;
                    }
                    effects
                } else if search {
                    let Some(palette) = self.search.as_mut() else {
                        return;
                    };
                    let mut body = body;
                    if (!Page::Agents.enabled() || !self.settings.prefs().ask)
                        && let Some(fields) = body.as_object_mut()
                    {
                        fields.remove("ask_enabled");
                    }
                    palette.update(&path, status, body)
                } else {
                    let offline = self.model_outage();
                    let effects = self.screen().update(&path, status, body);
                    if self.route.page == Page::LocalModels
                        && path == crate::local_models::API
                        && offline != self.model_outage()
                    {
                        if offline || self.settings.model_server().is_none() {
                            self.refresh_at = None;
                        } else {
                            // A drawer snapshot from an earlier visit cannot authorize Start.
                            self.screens.fleet.cached = true;
                            self.refresh_at =
                                Some(Instant::now() + if self.slow_polls { BACKGROUND_FLEET } else { Duration::ZERO });
                        }
                    }
                    effects
                };
                self.effects(effects, search);
            }
            Reply::Saving(save) => {
                let effects = self.screen().update(&save.request.path, 102, Value::from(save.bytes));
                self.worker.send(&self.scope, Job::Download(save));
                self.effects(effects, false);
            }
            Reply::Picked(target, file) => {
                if self.drop_target() == Some(target.as_str()) {
                    let effects = self.screen().input(Input::Drop(file));
                    self.effects(effects, false);
                }
            }
            Reply::Paste(id, text) if id == self.focus_id && self.focused => self.input(Input::Text(text)),
            Reply::GuestPaste(target, text) if self.guest() && !self.focused => self.host.paste(target, text),
            Reply::GuestPastePng(target, png) if self.guest() && !self.focused => self.host.paste_png(target, png),
            Reply::Paste(..) | Reply::GuestPaste(..) | Reply::GuestPastePng(..) => {}
            Reply::ClipboardError => self.notice = Some("Clipboard unavailable"),
            Reply::Recorded | Reply::Dictation(_) => {}
        }
    }

    fn poll_guest(&mut self) {
        let effects = self.host.poll();
        if self.host.basic_prompt() {
            self.cancel_dictation();
        }
        self.dictation_refused();
        if self.guest() {
            self.effects(effects, false);
        } else if (self.guest_visible() || self.settings.show_tabs())
            && effects.iter().any(|e| matches!(e, Effect::Redraw))
        {
            self.redraw = true;
        }
        self.guest_at = None;
    }

    pub fn attach_window(&mut self, window: &winit::window::Window) {
        self.mapping = crate::Mapping::watch(window).map(Box::new);
    }

    pub(super) fn visible(&mut self) -> bool {
        !self.occluded && self.window_focused && self.mapped()
    }

    // XUnmapWindow need not emit Focused(false) or Occluded(true). Use
    // the same event stream for page timers and frames, avoiding an X
    // round trip on every retrace.
    fn mapped(&mut self) -> bool {
        self.mapping.as_mut().is_none_or(|m| m.visible())
    }

    pub fn occlude(&mut self, hidden: bool) {
        self.occluded = hidden;
        self.with_other(Self::sync_visibility);
        self.sync_visibility();
        if hidden {
            self.dictation_blur();
            self.host.suspend();
        } else {
            self.redraw = true;
        }
    }

    // The X11 query is only needed at dispatch or when a remap could resume polling.
    // A missing wake means the request is in flight. Never queue a second copy.
    fn pace_polls(&mut self, now: Instant) {
        if self.login.is_some()
            || !(self.route.page.fleet() || matches!(self.route.page, Page::Settings | Page::LocalModels))
        {
            return;
        }
        if !self.slow_polls
            && self.window_focused
            && !self.occluded
            && self.refresh_at.is_none_or(|t| t > now)
            && !self.operation_wakes().any(|t| *t <= now)
        {
            return;
        }
        let slow = !self.visible();
        if self.slow_polls == slow {
            return;
        }
        self.slow_polls = slow;
        if let Some(at) = &mut self.refresh_at {
            *at = if slow { now + BACKGROUND_FLEET } else { now };
        }
        for wake in self.operation_wakes() {
            *wake = if slow { now + BACKGROUND_POWER } else { now };
        }
    }

    fn visibility(&mut self, shown: bool) {
        if self.page_visible == shown {
            return;
        }
        self.page_visible = shown;
        if self.login.is_some() || self.fleet() {
            return;
        }
        let effects = self.screen().visibility(shown);
        if shown {
            self.effects(effects, false);
        } else {
            for effect in effects {
                if let Effect::Post(path, body) = effect {
                    self.cleanup.push(self.worker.cleanup(path, body));
                }
            }
        }
    }

    fn sync_visibility(&mut self) {
        let shown = self.login.is_none() && !self.occluded && self.mapped();
        self.visibility(shown);
    }

    fn pane_deadline(&mut self, now: Instant) -> Option<Instant> {
        self.pace_polls(now);
        let power = self.power_deadline(now);

        // The active Workloads entry drives its own visible refresh. Keep
        // background readings on the same slow schedule as the rest of Fleet.
        let shared = self.slow_polls || self.route.page != Page::Workloads;
        if shared && self.refresh_at.is_some_and(|t| now >= t) && !self.overlay() {
            if self.login.is_none() && (self.route.page == Page::Settings || self.model_outage()) {
                // Background Fleet readings also supply Settings and model-server state.
                self.refresh_at = None;
                self.worker.send(&self.scope, Job::Fleet(self.screens.fleet.minutes));
            } else {
                self.refresh();
            }
        }
        self.refresh_at
            .filter(|_| shared && !self.overlay())
            .into_iter()
            .chain(power)
            .chain(if self.occluded { None } else { self.page_timer(now) })
            .min()
    }

    pub fn deadline(&mut self) -> Option<Instant> {
        let now = Instant::now();
        self.sync_visibility();
        let dictation = self.dictation_deadline(now);
        let other = self
            .with_other(|s| {
                s.sync_visibility();
                s.pane_deadline(now)
            })
            .flatten();
        let shutdown = if self.proof.is_none() { self.shutdown_deadline(now) } else { None };
        let polls = self.pane_deadline(now).into_iter().chain(other).chain(shutdown).min();
        if self.occluded {
            return polls;
        }
        if self.retry_at.is_some_and(|due| now >= due) {
            self.retry_at = None;
            self.worker.send(&self.resume_scope, Job::Resume(self.base.clone()));
        }
        if self.age_at.is_some_and(|due| now >= due) {
            self.age_at = None;
            self.redraw = true;
        }
        if self.host.pending() {
            if self.guest_at.is_some_and(|t| now >= t) {
                self.poll_guest();
            }
            if self.host.pending() {
                self.guest_at.get_or_insert(self.host.code_fallback_due().unwrap_or(now + Duration::from_millis(40)));
            }
        } else {
            self.guest_at = None;
        }
        let settings = if self.login.is_none() && self.route.page == Page::Settings && self.settings.connected_open() {
            let origin = self.settings.code_origin().to_owned();
            self.settings.remote.poll(&self.host.engine, &origin, now, &mut self.settings.status, &mut self.redraw)
        } else {
            None
        };
        if self.settings.hold_frame.is_some_and(|frame| frame <= now) {
            self.settings.hold_frame = None;
            self.redraw = true;
        }
        if self.settings.sidebar_undo.is_some_and(|(_, due)| now >= due) {
            self.settings.sidebar_undo = None;
            self.redraw = true;
        }
        let sidebar = self.chrome.deadline(now, &mut self.redraw);
        let reorder = match self.route.page {
            Page::Hosts => self.screens.fleet.reorder.deadline(now, &mut self.redraw),
            Page::Agents => self.screens.ai.reorder().deadline(now, &mut self.redraw),
            _ => None,
        };
        self.guest_at
            .into_iter()
            .chain(self.retry_at)
            .chain(self.age_at)
            .chain(dictation)
            .chain(polls)
            .chain(self.host.code_frame_due().filter(|at| *at > now))
            .chain(settings)
            .chain(self.settings.hold_frame)
            .chain(self.settings.sidebar_undo.map(|(_, due)| due))
            .chain(sidebar)
            .chain(reorder)
            .min()
    }

    fn browser_effects(&mut self, effects: Vec<Effect>) {
        self.host.drain_browser_commands();
        if self.route.page == Page::Browser && !self.overlay() {
            self.effects(effects, false);
        }
        self.redraw = true;
    }

    fn close_tab(&mut self, id: u64) {
        let effects = self.host.browser.close_tab(id);
        self.browser_effects(effects);
    }

    pub fn middle_click(&mut self) {
        if let Some(id) = self.chrome.middle.take() {
            if self.chrome.tab_at(self.cursor) == Some(id) {
                self.close_tab(id);
            }
        } else if self.guest() && self.route.page == Page::Browser {
            let effects = self.host.browser.middle_click(self.cursor.0, self.cursor.1);
            self.browser_effects(effects);
        }
    }

    pub fn prompt_key(&self, key: &winit::event::KeyEvent, mods: winit::keyboard::ModifiersState) -> bool {
        let ctrl = mods.control_key() || mods.super_key();
        if key.state.is_pressed()
            && self.focused
            && self.guest()
            && self.host.text_prompt()
            && !mods.alt_key()
            && ((ctrl && character(&key.logical_key, key.physical_key) == Some('v'))
                || (!ctrl && mods.shift_key() && key.logical_key == Key::Named(NamedKey::Insert)))
        {
            if !self.host.block_prompt_key(key.repeat) {
                self.worker.send(&self.scope, Job::PromptPaste(self.focus_id));
            }
            return true;
        }
        key.state.is_pressed()
            && self.guest()
            && self.host.block_prompt_key(key.repeat)
            && (matches!(key.logical_key, Key::Named(NamedKey::Enter | NamedKey::Space | NamedKey::Escape))
                || ((mods.control_key() || mods.super_key())
                    && character(&key.logical_key, key.physical_key) == Some('m')))
    }

    fn drop_target(&mut self) -> Option<&str> {
        if self.occluded || self.login.is_some() || self.overlay() || self.fleet() || self.route.page.guest() {
            return None;
        }
        self.screen().drop_target()
    }

    pub fn guest_event(&mut self, event: &WindowEvent) -> bool {
        if matches!(event, WindowEvent::ModifiersChanged(m) if !m.state().control_key() && !m.state().super_key())
            || matches!(
                event,
                WindowEvent::Focused(false) | WindowEvent::MouseInput { state: ElementState::Pressed, .. }
            )
        {
            self.redraw |= self.host.browser.end_cycle();
        }
        if matches!(event, WindowEvent::MouseInput { state: ElementState::Pressed, .. })
            && self.chrome.focus.take().is_some()
        {
            self.redraw = true;
        }
        if let WindowEvent::Focused(focused) = event {
            self.window_focused = *focused;
        }
        let point = self.chrome.rail_point(self.cursor);
        match event {
            WindowEvent::MouseInput { button: MouseButton::Left, state: ElementState::Pressed, .. }
                if self.on_sidebar_edge() =>
            {
                self.chrome.begin_width(self.cursor);
                self.redraw = true;
                return true;
            }
            WindowEvent::CursorMoved { .. } if self.chrome.resizing() => {
                self.chrome.drag_width(self.cursor);
                self.redraw = true;
                return true;
            }
            WindowEvent::MouseInput { button: MouseButton::Left, state: ElementState::Released, .. }
                if self.chrome.resizing() =>
            {
                self.chrome.finish_width(&mut self.settings);
                if let Some((message, true)) = self.settings.status {
                    self.notice = Some(message);
                }
                self.redraw = true;
                return true;
            }
            WindowEvent::MouseInput { .. } if self.chrome.resizing() => return true,
            WindowEvent::MouseInput { button: MouseButton::Left, state: ElementState::Pressed, .. }
                if self.on_sidebar_divider() =>
            {
                self.chrome.divider.begin(point.1);
                self.redraw = true;
                return true;
            }
            WindowEvent::CursorMoved { .. } if self.chrome.divider.dragging() => {
                self.chrome.divider.resize(point.1);
                self.redraw = true;
                return true;
            }
            WindowEvent::MouseInput { button: MouseButton::Left, state: ElementState::Released, .. }
                if self.chrome.divider.dragging() =>
            {
                if let Some(height) = self.chrome.divider.finish() {
                    self.settings.set_sidebar_height(height);
                    if let Some((message, true)) = self.settings.status {
                        self.notice = Some(message);
                    }
                }
                self.redraw = true;
                return true;
            }
            WindowEvent::Focused(false) => {
                self.chrome.cancel_width();
                self.chrome.divider.cancel();
            }
            _ => {}
        }
        if self.pane_event(event) {
            return true;
        }
        match event {
            WindowEvent::MouseInput { state: ElementState::Released, button: MouseButton::Left, .. }
                if self.screens.fleet.reorder.active() =>
            {
                if self.fleet() && !self.overlay() && !self.drawer() {
                    if let Some(order) = self.screens.fleet.release_host(self.cursor) {
                        self.settings.set_host_order(order);
                        if let Some((message, true)) = self.settings.status {
                            self.notice = Some(message);
                        }
                    }
                } else {
                    self.screens.fleet.reorder.cancel();
                }
                self.redraw = true;
                return true;
            }
            WindowEvent::MouseInput { state: ElementState::Released, button: MouseButton::Left, .. }
                if self.screens.ai.reorder().active() =>
            {
                if self.route.page == Page::Agents && self.login.is_none() && !self.overlay() {
                    if let Some(order) = self.screens.ai.drop_account(self.cursor) {
                        self.settings.set_quota_order(order);
                        if let Some((message, true)) = self.settings.status {
                            self.notice = Some(message);
                        }
                    }
                } else {
                    self.screens.ai.reorder().cancel();
                }
                self.redraw = true;
                return true;
            }
            WindowEvent::MouseInput { state: ElementState::Released, button: MouseButton::Left, .. }
                if self.route.page == Page::Home && self.screens.home.dragging_pin() =>
            {
                let at = (self.login.is_none() && !self.overlay()).then_some(self.cursor);
                self.screens.home.release_pin(at);
                self.effects(vec![Effect::Redraw], false);
                return true;
            }
            WindowEvent::DroppedFile(path) if self.drop_target().is_some() => {
                let effects = self.screen().input(Input::Drop(SelectedFile::open(path)));
                self.effects(effects, false);
                return true;
            }
            WindowEvent::Focused(false) => {
                self.screens.fleet.reorder.cancel();
                self.screens.ai.reorder().cancel();
                self.chrome.drag = None;
                self.chrome.drop_y = None;
                self.chrome.middle = None;
            }
            WindowEvent::MouseInput { state: ElementState::Pressed, button: MouseButton::Right, .. }
                if self.sidebar_available()
                    && !self.chrome.divider.dragging()
                    && self.chrome.in_sidebar(self.cursor) =>
            {
                let action = self
                    .chrome
                    .hit(self.cursor)
                    .filter(|action| self.chrome.has_menu(action))
                    .cloned()
                    .unwrap_or(Action::SidebarSettings);
                self.tab_menu(action, point.1);
                return true;
            }
            WindowEvent::MouseInput { state: ElementState::Pressed, button: MouseButton::Right, .. }
                if self.login.is_none()
                    && !self.overlay()
                    && !self.fleet()
                    && !self.route.page.guest()
                    && self.chrome.hit(self.cursor).is_none() =>
            {
                let (x, y) = self.cursor;
                let effects = self.screen().secondary_click(x, y);
                self.effects(effects, false);
            }
            WindowEvent::MouseInput { state: ElementState::Pressed, button: MouseButton::Middle, .. } => {
                self.chrome.middle = if self.login.is_none()
                    && !self.covered()
                    && self.search.is_none()
                    && self.proof.is_none()
                    && self.shutdown.is_none()
                {
                    self.chrome.tab_at(self.cursor)
                } else {
                    None
                };
            }
            WindowEvent::CursorMoved { .. } if self.chrome.drag.is_some() => {
                let moved = self.chrome.drag.is_some_and(|(_, y)| self.cursor.1.abs_diff(y) >= 5);
                let next = self.chrome.drop_target(self.cursor).filter(|_| moved).map(|(y, _)| y);
                self.redraw |= self.chrome.drop_y != next;
                self.chrome.drop_y = next;
                return true;
            }
            WindowEvent::MouseInput { state: ElementState::Released, button: MouseButton::Left, .. }
                if self.chrome.drag.is_some() =>
            {
                let (id, y) = self.chrome.drag.take().unwrap();
                self.chrome.drop_y = None;
                if self.cursor.1.abs_diff(y) >= 5
                    && let Some((_, before)) = self.chrome.drop_target(self.cursor)
                {
                    let group = match self.chrome.hit(self.cursor) {
                        Some(Action::Tab(t) | Action::Close(t) | Action::Group(t)) => Some(*t),
                        _ => None,
                    };
                    let effects = self.host.browser.drop_tab(id, before, group);
                    self.browser_effects(effects);
                } else if self.chrome.tab_at(self.cursor) == Some(id) {
                    self.navigate(Route { page: Page::Browser, query: format!("tab={id}") }, true, false);
                }
                self.redraw = true;
                return true;
            }
            _ => {}
        }
        // Key releases and window focus must still reach a suspended guest.
        let pointer = matches!(
            event,
            WindowEvent::CursorMoved { .. } | WindowEvent::CursorLeft { .. } | WindowEvent::MouseWheel { .. }
        );
        let consumed = (self.guest()
            || pointer && self.guest_visible()
            || matches!(event, WindowEvent::ModifiersChanged(_) | WindowEvent::Focused(_)))
            && self.host.window_event(event);
        if consumed {
            if matches!(event, WindowEvent::MouseInput { state: ElementState::Pressed, .. }) {
                self.focus(false);
                self.redraw = true;
            } else if matches!(event, WindowEvent::KeyboardInput { event, .. } if event.logical_key == Key::Named(NamedKey::Escape))
            {
                self.redraw = true;
            }
        }
        consumed
    }

    pub fn square_corners(&self) -> bool {
        self.settings.prefs().square_hyprland_corners
    }

    pub fn defer_code_frame(&self) -> bool {
        self.route.page == Page::Code
            && !self.split()
            && !self.overlay()
            && self.host.code_frame_due().is_some_and(|at| Instant::now() < at)
    }

    pub fn presented(&mut self, c: &Canvas) {
        self.host.browser.set_blocking(self.settings.prefs().blocking, &self.host.engine);
        self.host.engine.drawing(self.settings.prefs().direct_drawing, self.settings.prefs().browser_direct);
        if self.login.is_none() && Page::Code.enabled() {
            let area = self.chrome.content(c, Page::Code, &self.settings);
            self.host.warm_enabled(self.settings.prefs().warm_code);
            if self.settings.prefs().warm_code {
                self.host.prepare_code(self.settings.code_origin(), area, c.scale);
            } else {
                self.host.set_origins(self.settings.code_origin());
            }
        }
    }

    pub fn check_session(&mut self) {
        // Another process can replace or clear the session without delivering
        // a network event to this window. Check before painting any of its data.
        if self.login.is_none() && (self.worker.expired() || self.binding.is_some_and(|b| !b.current(&self.root))) {
            self.sign_out(true);
        }
    }

    pub fn refresh_rates(&mut self, c: &mut Canvas) -> bool {
        if self.split() {
            return false;
        }
        let area = self.chrome.content(c, self.route.page, &self.settings);
        self.screens.fleet.refresh_rates(c, area.x, &mut self.map_refresh)
    }

    fn show_readouts(&self) -> bool {
        (self.route.page == Page::Home || self.other_page() == Some(Page::Home) && self.over_other())
            && self.login.is_none()
            && !self.overlay()
            && self.window_focused
    }

    pub fn readout_pending(&self) -> bool {
        self.show_readouts() && self.screens.home.hover_dirty
    }

    pub fn draw_readout(&mut self, c: &mut Canvas) {
        if self.show_readouts() {
            self.screens.home.draw_hover(c, self.cursor);
        }
    }

    fn draw_pane(&mut self, c: &mut Canvas, area: Area, covered: bool) {
        if !covered {
            c.pane(Some(area));
        }
        if self.fleet() {
            self.screens.fleet.load_host_order(self.settings.host_order());
            self.screens.fleet.render_to(c, area.x, area.x + area.w, area.y + area.h);
        } else if self.route.page.guest() && self.overlay() {
            self.host.draw_suspended(c, area);
        } else {
            self.screen().draw(c, area);
        }
        c.pane(None);
    }

    pub fn draw(&mut self, c: &mut Canvas) {
        self.map_refresh = None;
        self.panes.close = None;
        self.check_session();
        if self.login.is_some() {
            c.motion.reset_transition();
            self.scene = None;
        }
        if (self.route.page == Page::Agents || self.other_page() == Some(Page::Agents))
            && self.screens.ai.tab == crate::ai::Tab::Quotas
        {
            self.screens.ai.load_quota_order(self.settings.quota_order());
        }
        self.host.sync_theme();
        let all = Area { x: 0, y: 0, w: c.width(), h: c.height() };
        if let Some(login) = &mut self.login {
            login.draw(c, all);
        } else {
            let page = self.route.page;
            if self.resuming || (page.fleet() && self.screens.fleet.cached) {
                // Match the live header's regular four-second redraw.
                self.age_at.get_or_insert_with(|| Instant::now() + Duration::from_secs(4));
            } else {
                self.age_at = None;
            }
            if self.model_outage()
                || self.other_page() == Some(Page::LocalModels) && self.screens.local_models.offline()
            {
                self.screens.local_models.server =
                    Some(crate::local_models::server::Server::read(&self.screens.fleet, self.settings.model_server()));
            }
            let settings = page == Page::Settings;
            let behind = if settings { self.history.last().map_or(Page::Hosts, |r| r.page) } else { page };
            self.chrome.live_width(!self.split() && !behind.guest());
            let area = self.chrome.layout(c, if self.split() { Page::Hosts } else { behind }, &self.settings);
            if !settings && let Some(page) = self.settings.sidebar_reveal.take() {
                self.chrome.hide_pages = false;
                self.chrome.reveal = Some(page);
            }
            self.chrome.update = self.restart.label();
            self.chrome.dictating = self.dictating();
            self.chrome.selected_child = chrome::Child::current(&self.screens, behind);
            self.chrome.unread = self.screens.bots.unread_count();
            let fleet = self.screens.fleet.data.as_ref().and_then(|d| d.as_ref().ok());
            self.chrome.alerts = fleet
                .filter(|_| page.fleet() || !self.screens.fleet.cached)
                .map_or(0, |fleet| fleet.status.alerts.len());
            let now = header::now();
            let (count, expires) = fleet
                .filter(|_| Page::Activity.enabled() && !self.screens.fleet.cached)
                .map_or((0, None), |fleet| fleet.activity_attention(now));
            self.chrome.activity_count = count;
            if let Some(due) = expires.and_then(|end| Instant::now().checked_add(Duration::from_secs(end - now))) {
                self.age_at = Some(self.age_at.map_or(due, |age| age.min(due)));
            }
            // A screen dialog dims the rail along with the page. Shell confirmations
            // and the command palette still sit above the dialog.
            let covered = self.covered();
            c.behind_popup(covered && self.shutdown.is_none());
            let rail_first =
                !settings && !page.fleet() && (covered || page.guest() && !self.overlay() && self.host.has_overlay());
            if rail_first {
                self.chrome.draw(c, area, page, &self.settings, &self.host.browser);
            }
            if let Some(other) = self.other_page() {
                let layout = self.layout(area);
                let active = layout.sides[usize::from(self.panes.right)];
                let secondary = layout.sides[usize::from(!self.panes.right)];
                if page.guest() && other.guest() {
                    self.host.draw_pair(c, active, secondary, self.overlay());
                } else {
                    self.with_other(|s| s.draw_pane(c, secondary, false));
                    self.draw_pane(c, active, covered);
                }
                c.motion.clear();
            } else {
                if behind.fleet() {
                    self.screens.fleet.load_host_order(self.settings.host_order());
                    self.screens.fleet.render(c, area.x, area.y + area.h);
                } else if behind.guest() && (settings || self.overlay()) {
                    self.host.draw_suspended(c, area);
                } else {
                    self.route.page = behind;
                    self.screen().draw(c, area);
                    self.route.page = page;
                }
            }
            if self.split() && !covered && !self.overlay() || self.panes.drag.is_some() {
                self.pane_chrome(c, area);
            }
            if settings || self.screens.fleet.cached || self.overlay() || covered {
                c.motion.clear();
            }
            if !rail_first {
                self.chrome.draw(c, area, behind, &self.settings, &self.host.browser);
            }
            if settings && !self.chrome.overlay() {
                self.settings.local_models_available = self.chrome.local_models;
                self.settings.editing_note = self.screens.notes.dirty() || self.screens.notes.naming();
                self.settings.draw(c, all);
            }
            if let Some(review) = &mut self.shutdown {
                review.draw(c);
            } else if page.fleet() && !self.chrome.overlay() {
                self.screens.fleet.drawer(c);
            }
            if let Some(search) = &mut self.search {
                search.draw(c, all);
            }
            if let Some(proof) = &mut self.proof {
                proof.draw(c);
            }
        }
        self.draw_readout(c);
        if let Some(notice) = self.notice.or(self.dictation.heard.as_deref()) {
            c.rect(0, all.h - 36, all.w, 36, PANEL);
            c.text(18, all.h - 13, 14, WARN, notice, all.w - 30);
        }
    }
}
#[cfg(test)]
#[test]
fn model_refresh_requires_a_focused_visible_window() {
    let root = std::env::temp_dir().join(format!("model-focus-{}", std::process::id()));
    let config = Config { root, hub: String::new(), code: None, bots: None, stdin: false };
    let mut shell = Shell::new(config, std::sync::Arc::new(|_| true));
    shell.login = None;
    shell.route = Page::LocalModels.into();
    let due = Instant::now() + Duration::from_secs(3);
    shell.screens.local_models.next = Some(due);
    shell.guest_event(&WindowEvent::Focused(true));
    assert_eq!(shell.deadline(), Some(due));
    shell.guest_event(&WindowEvent::Focused(false));
    assert!(shell.deadline().is_none());
    shell.guest_event(&WindowEvent::Focused(true));
    shell.occlude(true);
    assert!(shell.deadline().is_none());
    shell.occlude(false);
    assert_eq!(shell.deadline(), Some(due));
}

#[cfg(test)]
#[test]
fn local_models_requires_both_registration_and_a_configured_hub() {
    let page = Page::LocalModels;
    let entry = page.entry();
    let root = std::env::temp_dir().join(format!("model-mod-{}", std::process::id()));
    let config = Config { root, hub: String::new(), code: None, bots: None, stdin: false };
    let mut shell = Shell::new(config, std::sync::Arc::new(|_| true));
    shell.login = None;
    let target = |configured| {
        let mut palette = Search::default();
        let effects = palette.enter(entry.label);
        assert!(!effects.iter().any(|e| matches!(e, Effect::Get(p) if p == "/api/local-models")));
        palette.update("/api/status", 200, serde_json::json!({"local_models":configured}));
        palette.voice_target().map(str::to_owned)
    };
    mods::activate(None);
    assert!(page.enabled());
    assert_eq!(target(false), None);
    shell.navigate(page.into(), true, false);
    assert_eq!(shell.route.page, Page::Hosts);
    assert_eq!(target(true).as_deref(), Some(entry.route));
    shell.chrome.local_models = true;
    shell.history.push(page.into());
    shell.screens.local_models.next = Some(Instant::now());
    shell.route = Page::Settings.into();
    let others: Vec<_> = mods::optional().filter(|e| e.page != page).map(|e| e.id.to_owned()).collect();
    mods::activate(Some(&others));
    shell.settings.changed_mod = Some(page);
    shell.sync_mods();
    assert!(shell.history.is_empty());
    assert!(shell.screens.local_models.next.is_none());
    assert!(Route::parse(entry.route).is_none());
    assert_eq!(target(true), None);
    shell.navigate(page.into(), true, false);
    assert_eq!(shell.route.page, Page::Settings);
    mods::activate(None);
    assert_eq!(target(true).as_deref(), Some(entry.route));
    assert!(shell.screens.local_models.next.is_none());
}

#[cfg(test)]
#[test]
fn workloads_timer_obeys_registration_focus_and_visibility() {
    let root = std::env::temp_dir().join(format!("workloads-focus-{}", std::process::id()));
    let config = Config { root, hub: String::new(), code: None, bots: None, stdin: false };
    let mut shell = Shell::new(config, std::sync::Arc::new(|_| true));
    shell.login = None;
    shell.route = Page::Workloads.into();
    let due = Instant::now() + Duration::from_secs(10);
    shell.refresh_at = Some(due);
    shell.guest_event(&WindowEvent::Focused(true));
    assert_eq!(shell.deadline(), Some(due));
    shell.guest_event(&WindowEvent::Focused(false));
    assert!(shell.page_timer(Instant::now()).is_none());
    assert!(shell.deadline().is_some_and(|t| t > due));
    shell.guest_event(&WindowEvent::Focused(true));
    shell.occlude(true);
    assert!(shell.page_timer(Instant::now()).is_none());
    assert!(shell.deadline().is_some_and(|t| t > due));
    shell.occlude(false);
    shell.pace_polls(Instant::now());
    shell.refresh_at = Some(due);
    mods::activate(Some(&[]));
    assert!(shell.deadline().is_none());
    mods::activate(None);
    assert_eq!(shell.deadline(), Some(due));
}
