//! Native shell boundary for browser tabs and origin-pinned T3 Code.
#[path = "guest/apps.rs"]
mod apps;
#[path = "guest/input.rs"]
mod input;
#[path = "guest/popup.rs"]
mod popup;
mod warm;
use warm::Warm;

use crate::{
    browser::Browser,
    engine::{Command, Engine, Event, ExtensionRequest, Frame, Profile, Viewport},
    local_t3::{LOCAL_T3_ORIGIN, LocalT3, Trigger},
    paint::Canvas,
    ui::{Area, Effect, Input, Screen},
};
use apps::{Apps, Control, pair_path, web_url};
use input::{Bounds, Pointer};
use std::{collections::HashMap, path::PathBuf};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Browser,
    Code,
}

pub enum Action {
    Open {
        id: u64,
        space: String,
        url: String,
    },
    Navigate(u64, String),
    Back(u64),
    Forward(u64),
    Reload(u64),
    Stop(u64),
    Restart(u64),
    Close(u64),
    Focus(bool),
    Extensions {
        space: String,
        request: ExtensionRequest,
    },
    /// Only the browser's explicit address submission can request this.
    Pair(String),
    Blocking(String),
}

const CODE: u64 = u64::MAX;

struct Guest {
    // A new engine id for each lifetime keeps queued events from a closed profile isolated.
    id: u64,
    // The page as it last painted. Loading, input, resizing and hiding keep it on screen. It goes
    // when the engine reports another origin, a new target, a sign-out or a failure.
    frame: Option<Frame>,
    // The host has restarted this app page. Frames of the page it replaces can still arrive
    // until the engine reports the new one, and are not shown.
    replaced: bool,
    loaded: bool,
    failed: bool,
    authenticated: bool,
    checking: bool,
    recheck: bool,
}

pub(crate) type ScrollPositions = HashMap<u64, (String, [i32; 2])>;

pub struct Host {
    pub(crate) restart_scroll: ScrollPositions,
    pub browser: Browser,
    page: Option<Page>,
    pub(crate) engine: Engine,
    warm: Warm,
    keep_warm: bool,
    wake: std::sync::Arc<dyn Fn() + Send + Sync>,
    verifier: Option<warm::Verifier>,
    code_viewport: Option<Viewport>,
    guests: HashMap<u64, Guest>,
    next_id: u64,
    visible: Option<(u64, Bounds)>,
    companion: Option<(u64, Bounds)>,
    last_visible: Option<u64>,
    focused: bool,
    window_focused: bool,
    input_epoch: u64,
    /// The last element marked for dictation, and whether a dictation was typed or refused.
    dictation: (u64, Option<bool>),
    marked: Option<(u64, crate::engine::VoiceFocus)>,
    suspended_focus: Option<u64>,
    pointer: Pointer,
    // The cursor each page last chose. A page reports only changes, also across hiding.
    cursors: HashMap<u64, winit::window::CursorIcon>,
    popup: Option<popup::Popup>,
    prompt: Option<crate::browser::prompt::Prompt>,
    pending_action: Option<(String, u64, String)>,
    local: LocalT3,
    apps: Apps,
    controls: Vec<(Area, Control)>,
}

impl Host {
    pub fn new(root: PathBuf, wake: impl Fn() + Send + Sync + 'static) -> Self {
        let root = std::path::absolute(&root).unwrap_or(root);
        let wake = std::sync::Arc::new(wake);
        Self {
            restart_scroll: HashMap::new(),
            warm: Warm::New,
            keep_warm: true,
            wake: wake.clone(),
            verifier: None,
            code_viewport: None,
            browser: Browser::new(),
            page: None,
            engine: Engine::new(root.join("web-profiles"), move || wake()),
            guests: HashMap::new(),
            next_id: 0,
            visible: None,
            companion: None,
            last_visible: None,
            focused: false,
            window_focused: true,
            input_epoch: 0,
            dictation: (0, None),
            marked: None,
            suspended_focus: None,
            pointer: Pointer::default(),
            cursors: HashMap::new(),
            popup: None,
            prompt: None,
            pending_action: None,
            local: LocalT3::new(root.join("local-t3.json")),
            apps: Apps::default(),
            controls: Vec::new(),
        }
    }

    pub fn set_feature(&mut self, code: bool, enabled: bool) {
        if !enabled {
            if code {
                self.set_origins("");
                self.apps = Apps::default();
                self.warm = Warm::New;
            } else {
                self.close_popup();
                for key in self.guests.keys().copied().filter(|k| *k != CODE).collect::<Vec<_>>() {
                    self.close(key);
                }
            }
            self.engine.stop_profiles(code);
        }
        if !code {
            self.browser.reset();
        }
    }

    pub fn warm_enabled(&mut self, enabled: bool) {
        if self.keep_warm == enabled {
            return;
        }
        self.keep_warm = enabled;
        if !enabled {
            if matches!(self.warm, Warm::Loading(_)) {
                self.close(CODE);
            }
            self.warm = Warm::Done;
        } else if !self.guests.contains_key(&CODE) {
            self.warm = Warm::New;
        }
    }

    pub fn select(&mut self, page: Page, origin: &str, trusted: bool) {
        self.leave();
        self.select_pane(page, origin, trusted);
    }

    pub fn select_pane(&mut self, page: Page, origin: &str, trusted: bool) {
        if self.page.is_some() && self.page != Some(page) {
            self.blur();
            std::mem::swap(&mut self.visible, &mut self.companion);
        }
        self.page = Some(page);
        let pair = self.apps.pair.take();
        if page == Page::Browser {
            return;
        }
        self.set_origin(page, origin);
        let prepared = matches!(self.warm, Warm::Loading(_));
        self.warm = Warm::Done;
        if self.apps.code.is_empty() {
            return;
        }
        if !self.guests.contains_key(&CODE) {
            self.open_app(CODE);
        }
        if prepared {
            if pair.is_some() {
                self.close_verifier();
                self.send(CODE, Command::Visible(true));
            } else {
                self.activate_code();
            }
        }
        self.focused = true;
        if let Some((Page::Code, url)) = pair
            && self.apps.pair_owner(&url) == Some(Page::Code)
        {
            if self.apps.code == LOCAL_T3_ORIGIN {
                self.local.manual_pair();
            }
            self.navigate_app(CODE, Command::Pair(url));
        } else if trusted && self.apps.code == LOCAL_T3_ORIGIN {
            self.apps.local_entry = true;
            self.local.enter(&self.apps.code, Trigger::CodeEntry);
        }
    }

    pub fn suspend(&mut self) {
        self.pending_action = None;
        self.close_popup();
        self.end_pair();
        self.pause_local();
        if self.focused {
            self.suspended_focus = self.visible.map(|(id, _)| id);
        }
        self.hide();
        self.controls.clear();
    }

    pub fn leave(&mut self) {
        if self.verifying_code() {
            self.close(CODE);
        }
        self.apps.local_entry = false;
        self.apps.message = None;
        self.suspend();
        self.suspended_focus = None;
        self.page = None;
    }

    // Ask live web tabs in parallel, prioritizing the visible panes. A blocked
    // renderer cannot hold up the handoff past this single shared deadline.
    pub(crate) fn browser_positions(&self) -> ScrollPositions {
        use std::time::{Duration, Instant};
        let until = Instant::now() + Duration::from_millis(100);
        let mut saved = self.restart_scroll.clone();
        let mut tabs: Vec<_> = self.guests.iter().filter(|(key, guest)| **key < CODE && guest.loaded).collect();
        tabs.sort_by_key(|(key, _)| {
            (self.browser.active_tab() != Some(**key), !self.browser.visible_pair().is_some_and(|p| p.contains(key)))
        });
        let mut pending = Vec::new();
        for (&key, guest) in tabs {
            let Some(url) = self.browser.saved_url(key) else { continue };
            let (reply, rx) = std::sync::mpsc::channel();
            self.engine.send(guest.id, Command::ReadScroll { url: url.into(), until, reply });
            pending.push((key, url, rx));
        }
        for (key, url, rx) in pending {
            if let Ok(offset) = rx.recv_timeout(until.saturating_duration_since(Instant::now()))
                && offset != [0, 0]
            {
                saved.insert(key, (url.into(), offset));
            }
        }
        saved
    }

    pub fn logout(&mut self) {
        self.restart_scroll.clear();
        self.leave();
        for (_, guest) in self.guests.drain() {
            self.engine.send(guest.id, Command::Close);
        }
        self.close_verifier();
        self.warm = Warm::New;
        self.apps = Apps::default();
        self.browser.reset();
    }

    pub fn pending(&self) -> bool {
        self.verifying_code() || self.apps.redeeming.is_some() || (self.local.pending() && self.apps.confirm.is_none())
    }

    fn send(&mut self, key: u64, command: Command) {
        if let Some(guest) = self.guests.get(&key) {
            let id = guest.id;
            if self.visible.is_some_and(|(active, _)| active == id) {
                self.invalidate_input();
            }
            self.engine.send(id, command);
        }
    }

    #[cfg(feature = "code-bench")]
    pub fn bench_input(&self, origin: &str, cmd: Command) {
        if self.apps.code == origin
            && self.page == Some(Page::Code)
            && let Some(guest) = self.guests.get(&CODE)
            && self.visible.is_some_and(|(id, _)| id == guest.id)
        {
            self.engine.send(guest.id, cmd);
        }
    }

    #[cfg(feature = "code-bench")]
    pub fn bench_browser_input(&self, cmd: Command) {
        if self.page == Some(Page::Browser)
            && let Some((id, _)) = self.visible
        {
            self.engine.send(id, cmd);
        }
    }

    pub fn sync_theme(&mut self) {
        use crate::{
            engine::t3_theme::{Colors, Palette},
            paint,
        };
        self.engine.set_browser_dark(!paint::light());
        let Some(guest) = self.guests.get(&CODE) else { return };
        let appearance = paint::appearance();
        let key = (appearance.theme, appearance.canvas, appearance.accent);
        if self.apps.palette == Some(key) {
            return;
        }
        self.apps.palette = Some(key);
        let colors = |light| {
            let [canvas, panel, text, tint, ..] = appearance.swatch(light);
            let accent = appearance.accent.color(light, tint);
            Colors {
                canvas,
                panel,
                text,
                accent,
                border: paint::interpolate(canvas, text, 0.11),
                muted: paint::interpolate(canvas, text, if light { 0.68 } else { 0.60 }),
                hover: paint::interpolate(panel, text, 0.06),
                selected: paint::interpolate(panel, accent, 0.18),
            }
        };
        let palette = Palette { dark: colors(false), light: colors(true) };
        self.engine.send(guest.id, Command::T3Palette(palette));
    }

    fn register(&mut self, key: u64, id: u64) {
        self.guests.insert(
            key,
            Guest {
                id,
                frame: None,
                replaced: false,
                loaded: false,
                failed: false,
                authenticated: false,
                checking: false,
                recheck: false,
            },
        );
    }

    fn open(&mut self, key: u64, profile: Profile, url: String) {
        self.engine.set_browser_dark(!crate::paint::light());
        self.close(key);
        self.next_id += 1;
        let id = self.next_id;
        self.register(key, id);
        if key == CODE
            && let Warm::Loading(bounds) = self.warm
        {
            self.engine.preload(id, profile, url, bounds.viewport());
        } else {
            let size = if key == CODE { self.code_viewport } else { None };
            self.engine.open(id, profile, url, size.unwrap_or(Viewport { width: 800, height: 600, scale: 1. }));
            self.engine.send(id, Command::Visible(false));
        }
        if key == CODE {
            self.apps.palette = None;
            self.sync_theme();
        }
    }

    fn close(&mut self, key: u64) {
        if key == CODE {
            self.close_verifier();
        }
        if let Some(guest) = self.guests.remove(&key) {
            if self.visible.is_some_and(|(id, _)| id == guest.id) {
                self.hide();
            }
            if self.companion.is_some_and(|(id, _)| id == guest.id) {
                self.companion = None;
            }
            self.cursors.remove(&guest.id);
            self.engine.send(guest.id, Command::Close);
        }
    }

    pub fn basic_prompt(&self) -> bool {
        self.prompt.is_some()
    }

    pub fn text_prompt(&self) -> bool {
        self.prompt.as_ref().is_some_and(|p| p.text_prompt())
    }

    pub fn block_prompt_key(&self, repeat: bool) -> bool {
        self.prompt.as_ref().is_some_and(|p| repeat || !p.drawn())
    }

    fn answer_prompt(&mut self, submit: bool) {
        if let Some(prompt) = self.prompt.take() {
            self.engine.send(prompt.guest, prompt.reply(submit));
        }
    }

    fn hide(&mut self) {
        self.answer_prompt(false);
        self.close_popup();
        self.blur();
        if let Some((id, _)) = self.companion.take() {
            self.engine.send(id, Command::Visible(false));
        }
        if let Some((id, _)) = self.visible.take() {
            self.engine.send(id, Command::Visible(false));
            self.last_visible = Some(id);
            // A frame this large costs more to keep than the moment it takes to paint again.
            if let Some(guest) = self.guests.values_mut().find(|guest| guest.id == id)
                && guest.frame.as_ref().is_some_and(|frame| frame.pixels.data().len() > 32 << 20)
            {
                guest.frame = None;
            }
        }
    }

    fn show(&mut self, c: &mut Canvas, target: Option<(u64, Area)>) {
        let second = self.companion_target();
        self.show_targets(c, target, second);
    }

    fn companion_target(&self) -> Option<(u64, Area)> {
        (self.page == Some(Page::Browser)).then(|| self.browser.companion()).flatten()
    }

    fn surface(&self, c: &Canvas, target: Option<(u64, Area)>) -> Option<(u64, u64, Bounds)> {
        let (key, area) = target?;
        Some((key, self.guests.get(&key)?.id, Bounds::on_canvas(area, c)?))
    }

    // Reconcile by guest ID. A focus change swaps the two input slots without
    // hiding, resizing or restarting either Chromium page.
    fn show_targets(&mut self, c: &mut Canvas, primary: Option<(u64, Area)>, second: Option<(u64, Area)>) {
        let targets = [self.surface(c, primary), self.surface(c, second)];
        let old = [self.visible, self.companion];
        let suspended = self.suspended_focus.take();
        let next = targets[0].map(|(_, id, _)| id);
        if old[0].map(|(id, _)| id) != next {
            let focus = next.is_some() && (suspended == next || (old[0].is_none() && self.focused));
            self.answer_prompt(false);
            self.close_popup();
            self.blur();
            self.focused = focus;
            self.last_visible = old[0].map(|(id, _)| id).or(self.last_visible);
            for (&key, guest) in &mut self.guests {
                if key != CODE
                    && !targets.iter().flatten().any(|(_, id, _)| *id == guest.id)
                    && (Some(guest.id) != self.last_visible
                        || guest.frame.as_ref().is_some_and(|f| f.pixels.data().len() > 32 << 20))
                {
                    guest.frame = None;
                }
            }
        }
        for (id, _) in old.into_iter().flatten() {
            if !targets.iter().flatten().any(|(_, new, _)| *new == id) {
                self.engine.send(id, Command::Visible(false));
            }
        }
        let holding = c.motion.expanding_rail();
        for (index, slot) in targets.into_iter().enumerate().rev() {
            let Some((key, id, bounds)) = slot else { continue };
            let previous = old.into_iter().flatten().find(|(old, _)| *old == id);
            if !holding
                && previous
                    .is_none_or(|(_, b)| (b.width, b.height, b.scale) != (bounds.width, bounds.height, bounds.scale))
            {
                self.engine.send(id, Command::Resize(bounds.viewport()));
            }
            if previous.is_none() {
                self.engine.send(id, Command::Visible(true));
            }
            if old[index].is_none_or(|(old, _)| old != id) {
                self.engine.send(id, Command::Focus(index == 0 && self.focused && self.window_focused));
            }
            self.paint_guest(c, key, id, bounds);
        }
        let mut stored = targets.map(|slot| slot.map(|(_, id, b)| (id, b)));
        if holding {
            for (next, previous) in stored.iter_mut().zip(old) {
                if let (Some((id, bounds)), Some((old, old_bounds))) = (next, previous)
                    && *id == old
                {
                    *bounds = old_bounds;
                }
            }
        }
        [self.visible, self.companion] = stored;
    }

    pub fn pane_focus(&mut self, page: crate::shell::route::Page, editing: bool) {
        use crate::shell::route::Page as Route;
        self.suspended_focus = None;
        self.blur();
        let (page, key) = match page {
            Route::Code => (Page::Code, Some(CODE)),
            Route::Browser => (Page::Browser, self.browser.active_tab()),
            _ => return,
        };
        if self.page != Some(page) {
            self.page = Some(page);
            std::mem::swap(&mut self.visible, &mut self.companion);
        }
        self.focus(!editing && key.is_some());
    }

    pub fn draw_pair(&mut self, c: &mut Canvas, area: Area, other: Area, suspended: bool) {
        self.controls.clear();
        let (code, web) = if self.page == Some(Page::Code) { (area, other) } else { (other, area) };
        self.browser.draw(c, web);
        let browser = self.browser.viewport();
        let app = self.draw_code(c, code);
        let (first, second) = if self.page == Some(Page::Code) { (app, browser) } else { (browser, app) };
        if suspended {
            for target in [second, first] {
                if let Some((key, id, bounds)) = self.surface(c, target) {
                    self.paint_guest(c, key, id, bounds);
                }
            }
        } else {
            self.show_targets(c, first, second);
            self.draw_overlays(c, area);
        }
    }

    fn paint_guest(&self, c: &mut Canvas, key: u64, id: u64, bounds: Bounds) {
        if self.engine.direct(c, id, [bounds.x, bounds.y, bounds.width as i32, bounds.height as i32]) {
            return;
        }
        match &self.guests[&key].frame {
            Some(frame) => {
                paint(c, frame, bounds);
                let size = (frame.pixels.width(), frame.pixels.height());
                trace!("guest {id} {}", if size == (bounds.width, bounds.height) { "drawn" } else { "stale" });
            }
            None => trace!("guest {id} blank"),
        }
    }

    /// Apply tab changes made by the shell, even while Code or a native screen is visible.
    /// Only a direct browser input event may submit a pairing URL.
    pub fn drain_browser_commands(&mut self) {
        self.browser_actions(&mut Vec::new(), false);
    }

    fn browser_actions(&mut self, effects: &mut Vec<Effect>, native_input: bool) {
        let mut focus = None;
        for action in self.browser.take_commands() {
            match action {
                Action::Open { id, space, url } if id < CODE => {
                    self.browser.prepare_blocking(&space, &self.engine);
                    self.open(id, Profile::Space(space), url);
                    if self.browser.active_tab() == Some(id) {
                        focus = Some(true);
                    }
                }
                Action::Navigate(id, url) if id < CODE => {
                    self.send(id, Command::Navigate(url));
                    if self.browser.active_tab() == Some(id) {
                        focus = Some(true);
                    }
                }
                Action::Back(id) if id < CODE => self.send(id, Command::Back),
                Action::Forward(id) if id < CODE => self.send(id, Command::Forward),
                Action::Reload(id) if id < CODE => self.send(id, Command::Reload),
                Action::Stop(id) if id < CODE => self.send(id, Command::Stop),
                Action::Restart(id) if id < CODE => self.send(id, Command::Restart),
                Action::Close(id) if id < CODE => self.close(id),
                Action::Focus(value) => focus = Some(value),
                Action::Blocking(space) => self.browser.prepare_blocking(&space, &self.engine),
                Action::Extensions { space, request } => {
                    self.browser.prepare_blocking(&space, &self.engine);
                    self.extension(space, request, native_input)
                }
                Action::Pair(url)
                    if native_input
                        && self.page == Some(Page::Browser)
                        && self.apps.pair_owner(&url) == Some(Page::Code) =>
                {
                    self.apps.pair = Some((Page::Code, url));
                    effects.push(Effect::Navigate("#/code".into()));
                }
                _ => {}
            }
        }
        if self.page != Some(Page::Browser) {
            return;
        }
        let active = self.browser.active_tab().and_then(|key| self.guests.get(&key)).map(|guest| guest.id);
        // A new-tab page can have no engine command at all. Stop routing to the
        // previous tab immediately, before the next paint.
        if self.visible.is_some_and(|(id, _)| Some(id) != active) {
            if self.companion.is_some_and(|(id, _)| Some(id) == active) {
                self.answer_prompt(false);
                self.blur();
                std::mem::swap(&mut self.visible, &mut self.companion);
            } else {
                self.hide();
            }
        }
        if let Some(focus) = focus {
            self.close_popup();
            self.suspended_focus = None;
            if focus && active.is_some() {
                self.focus(true);
            } else {
                self.blur();
            }
        }
    }

    pub fn poll(&mut self) -> Vec<Effect> {
        self.poll_warm();
        let mut effects = Vec::new();
        let mut dirty = self.expire_verifier();
        for (space, event) in self.engine.drain_extensions() {
            let changes = self.browser.extension_event(&space, event);
            if self.page == Some(Page::Browser) {
                effects.extend(changes);
            }
        }
        for (id, event) in self.engine.drain_windows(&mut self.next_id) {
            dirty |= self.event(id, event, &mut effects);
        }
        self.drain_browser_commands();
        dirty |= self.poll_pair();
        if !self.verifying_code() {
            dirty |= self.poll_local();
        }
        if dirty {
            effects.push(Effect::Redraw);
        }
        effects
    }

    /// Whether the event changed what is on screen.
    fn event(&mut self, id: u64, event: Event, effects: &mut Vec<Effect>) -> bool {
        if self.verifier.as_ref().is_some_and(|v| v.id == id) {
            return self.verify_event(event);
        }
        if self.popup_id() == Some(id) {
            return self.popup_event(id, event, effects);
        }
        let Some(key) = self.guests.iter().find_map(|(&key, g)| (g.id == id).then_some(key)) else { return false };
        let visible = self.visible.is_some_and(|(active, _)| active == id);
        let shown = visible || self.companion.is_some_and(|(other, _)| other == id);
        if self.prompt.as_ref().is_some_and(|prompt| prompt.guest == id)
            && matches!(event, Event::Document { .. } | Event::Error(_) | Event::Closed)
        {
            self.answer_prompt(false);
            effects.push(Effect::Focus(false));
        }
        let warming = key == CODE && matches!(self.warm, Warm::Loading(_));
        if key == CODE {
            match &event {
                Event::Error(detail) => crate::code_timing::log(&format!("Code page error: {detail}")),
                Event::SessionError => crate::code_timing::log("Code session or environment check failed"),
                Event::SignedOut => crate::code_timing::log("Code signed out"),
                _ => {}
            }
        }
        if warming && matches!(event, Event::Error(_) | Event::SignedOut) {
            self.warm = Warm::Done;
            self.close(CODE);
            return false;
        }
        if matches!(event, Event::State { loading: true, .. } | Event::Error(_) | Event::SignedOut) {
            if self.suspended_focus == Some(id) {
                self.suspended_focus = None;
            }
            if visible {
                self.invalidate_input();
            }
        }
        // Loading alone retires nothing. A route change, a reload and a new page of the same
        // origin all keep the last pixels until the page paints over them.
        if matches!(event, Event::Document { same_origin: false } | Event::Error(_) | Event::SignedOut) {
            trace!("clear {id}");
            self.guests.get_mut(&key).unwrap().frame = None;
        }
        let current = shown
            || match key {
                CODE => self.page == Some(Page::Code),
                _ => self.page == Some(Page::Browser),
            };
        match event {
            Event::TabIndicator(indicator) => return self.browser.indicator(key, indicator),
            Event::Copy(text) => self.copy(id, text, effects),
            Event::CopyData(data) => {
                if current && visible && self.paste_target().is_some() {
                    effects.push(Effect::CopyData(data));
                }
            }
            Event::Marked(mark, focus) => {
                if self.dictation.0 == mark {
                    self.marked = Some((mark, focus));
                }
            }
            Event::Dictated(typed) => self.dictation.1 = Some(typed),
            Event::Cursor(icon) => {
                self.cursors.insert(id, icon);
            }
            Event::DialogClosed(token) => {
                if self.prompt.as_ref().is_some_and(|prompt| prompt.matches(token)) {
                    self.prompt = None;
                    self.focus(true);
                    effects.push(Effect::Focus(false));
                    return true;
                }
            }
            Event::Question(question) => {
                let prompt = crate::browser::prompt::Prompt::new(id, question);
                if visible
                    && current
                    && self.prompt.is_none()
                    && self.popup.is_none()
                    && !self.browser.editing()
                    && !self.browser.overlay()
                    && self.browser.active_tab() == Some(key)
                {
                    self.blur();
                    self.prompt = Some(prompt);
                    effects.push(Effect::Focus(true));
                    return true;
                }
                self.engine.send(id, prompt.reply(false));
            }
            Event::Window(child) => {
                if visible
                    && self.popup.is_none()
                    && self.prompt.is_none()
                    && let Some(tab) = self.browser.attach_window(key)
                {
                    self.register(tab, child);
                    return true;
                }
                self.engine.send(child, Command::Close);
            }
            Event::Closed => {
                self.browser.window_closed(key);
                self.close(key);
                return current;
            }
            Event::Frame(frame) if (shown || warming) && !self.guests[&key].replaced => {
                if visible && key == CODE {
                    crate::code_timing::decoded();
                }
                self.guests.get_mut(&key).unwrap().frame = Some(frame);
                return shown;
            }
            Event::Frame(_) => {}
            Event::Document { same_origin } => {
                self.browser.indicator(key, crate::engine::TabIndicator::Playing(false));
                // A new document has reported no cursor yet.
                self.cursors.remove(&id);
                if !same_origin {
                    self.guests.get_mut(&key).unwrap().replaced = false;
                }
                return shown && !same_origin;
            }
            Event::Open(url) => {
                // A popup is untrusted even when an app opened it. Never interpret it as
                // a shell route, an address submission or a request to grant access.
                if !visible || self.popup.is_some() || !web_url(&url).is_some_and(|u| !pair_path(&u)) {
                    return false;
                }
                self.browser.popup(key, url);
                if key == CODE {
                    effects.push(Effect::Navigate("#/browser".into()));
                }
                return true;
            }
            Event::State { url, title, loading, back, forward } if key < CODE => {
                self.guests.get_mut(&key).unwrap().loaded = !loading;
                if !loading
                    && let Some((saved, offset)) = self.restart_scroll.remove(&key)
                    && saved == url
                    && self.browser.saved_url(key) == Some(url.as_str())
                {
                    self.engine.send(id, Command::RestoreScroll(saved, offset));
                }
                self.browser.state(key, url, title, loading, back, forward);
                return current;
            }
            Event::State { url, loading, .. } => return self.app_state(key, &url, loading) && current,
            Event::Error(_detail) => {
                if key < CODE {
                    self.browser.error(key);
                } else {
                    self.app_error(key);
                }
                return current;
            }
            Event::SessionError if key == CODE => self.session_error(key),
            Event::Session { authenticated, one_time_token, environment_id } if key == CODE => {
                return self.session(key, authenticated, one_time_token, environment_id.as_deref()) && current;
            }
            Event::SignedOut if key == CODE => {
                self.signed_out(key);
                return current;
            }
            Event::Session { .. } | Event::SignedOut | Event::SessionError => {}
        }
        false
    }

    fn prompt_action(&mut self, end: Option<bool>) -> Vec<Effect> {
        if let Some(submit) = end {
            self.answer_prompt(submit);
            self.focus(true);
        }
        vec![Effect::Focus(self.prompt.is_some()), Effect::Redraw]
    }

    fn draw_page(&mut self, c: &mut Canvas, area: Area) -> Option<(u64, Area)> {
        self.controls.clear();
        if self.apps.redeeming.is_some() {
            c.text(area.x + 18, area.y + 36, 16, crate::paint::SUB, "Signing in…", area.w - 36);
            return None;
        }
        match self.page {
            Some(Page::Browser) => {
                self.browser.draw(c, area);
                self.browser.viewport()
            }
            Some(Page::Code) => self.draw_code(c, area),
            None => None,
        }
    }

    pub fn has_overlay(&self) -> bool {
        self.prompt.is_some() || self.popup.is_some() || self.browser.overlay() || self.apps.confirm.is_some()
    }

    /// Repaint the backdrop behind shell overlays without reactivating Chromium.
    pub fn draw_suspended(&mut self, c: &mut Canvas, area: Area) {
        let target = self.draw_page(c, area);
        self.controls.clear();
        if let Some((key, viewport)) = target
            && let Some(guest) = self.guests.get(&key)
            && Some(guest.id) == self.last_visible
            && let Some(bounds) = Bounds::on_canvas(viewport, c)
        {
            if let Some((key, id, bounds)) = self.surface(c, self.companion_target()) {
                self.paint_guest(c, key, id, bounds);
            }
            self.paint_guest(c, key, guest.id, bounds);
        }
    }

    fn dispatch(&mut self, native_input: bool, f: impl FnOnce(&mut Browser) -> Vec<Effect>) -> Vec<Effect> {
        if self.page != Some(Page::Browser) {
            return Vec::new();
        }
        let overlay = self.browser.overlay();
        let mut effects = f(&mut self.browser);
        self.browser_actions(&mut effects, native_input);
        if self.browser.overlay() {
            self.close_popup();
            self.blur();
        } else if overlay && self.visible.is_some() && !effects.iter().any(|e| matches!(e, Effect::Focus(true))) {
            self.focus(true);
        }
        effects
    }
}

impl Screen for Host {
    fn popup_open(&self) -> bool {
        self.apps.confirm.is_some()
    }

    fn enter(&mut self, query: &str) -> Vec<Effect> {
        let effects = self.dispatch(false, |s| s.enter(query));
        if self.page == Some(Page::Browser)
            && !self.browser.overlay()
            && self.browser.active_tab().is_some()
            && !effects.iter().any(|e| matches!(e, Effect::Focus(true)))
        {
            self.focus(true);
        }
        effects
    }

    fn clickable(&self, x: i32, y: i32) -> bool {
        self.popup.is_none()
            && (self.controls.iter().any(|(area, _)| area.contains(x, y))
                || (self.page == Some(Page::Browser) && self.browser.clickable(x, y)))
    }

    fn input(&mut self, input: Input) -> Vec<Effect> {
        // Browser navigation always wins over a pending answer. Drop the
        // editors before dispatching so no field can follow the new tab.
        if self.prompt.is_some()
            && matches!(
                input,
                Input::BackTab | Input::Shortcut('w' | 'l' | 'r' | 't' | 'T' | '[' | ']' | '1'..='9' | '\t')
            )
        {
            // A real navigation must reach the engine while the question
            // is still pending. Only cancel afterwards if the tab stayed.
            let prompt = self.prompt.take().unwrap();
            // An empty history direction may send no command, but the
            // owner's attempt to leave must still stop a modal loop.
            let leaving = matches!(input, Input::Shortcut('l' | '[' | ']'));
            let effects = self.dispatch(true, |s| s.input(input));
            self.engine.send(prompt.guest, if leaving { prompt.leave() } else { prompt.reply(false) });
            return effects;
        }
        if let Some(prompt) = &mut self.prompt {
            if matches!(input, Input::Hover(..) | Input::Scroll(_)) {
                return vec![];
            }
            let end = prompt.input(input);
            return self.prompt_action(end);
        }
        if let Some(id) = self.apps.confirm {
            if matches!(input, Input::Escape) {
                self.answer(id, false);
                return vec![Effect::Redraw];
            }
            return vec![];
        }
        if matches!(input, Input::Blur) && self.window_focused {
            self.blur();
        }
        self.dispatch(true, |s| s.input(input))
    }

    fn click(&mut self, x: i32, y: i32) -> Vec<Effect> {
        if let Some(prompt) = self.prompt.take_if(|_| self.browser.clickable(x, y)) {
            let effects = self.dispatch(true, |s| s.click(x, y));
            self.engine.send(prompt.guest, if self.browser.editing() { prompt.leave() } else { prompt.reply(false) });
            return effects;
        }
        if let Some(prompt) = &mut self.prompt {
            let end = prompt.click(x, y);
            return self.prompt_action(end);
        }
        if let Some((_, action)) = self.controls.iter().find(|(area, _)| area.contains(x, y)) {
            self.control(*action);
            return vec![Effect::Redraw];
        }
        self.dispatch(true, |s| s.click(x, y))
    }

    fn refresh(&mut self) -> Vec<Effect> {
        if self.prompt.is_some() {
            return self.input(Input::Shortcut('r'));
        }
        self.dispatch(false, |s| s.refresh())
    }

    fn draw(&mut self, c: &mut Canvas, area: Area) {
        let target = self.draw_page(c, area);
        if !self.verifying_code() {
            self.show(c, target);
        }
        self.draw_overlays(c, area);
    }
}

impl Host {
    fn draw_overlays(&mut self, c: &mut Canvas, area: Area) {
        if let Some(prompt) = &mut self.prompt {
            prompt.draw(c, area);
        } else if self.page == Some(Page::Browser) && self.browser.overlay() {
            self.browser.draw_overlay(c);
        } else {
            self.draw_popup(c);
            if self.page == Some(Page::Browser) {
                self.browser.draw_cycle(c, area);
            }
        }
    }
}

/// Chromium's pixels are opaque and start at the top left corner of the bounds. A frame of another
/// size is one the page has yet to replace: it stays where it was, cut at the bounds, and its last
/// pixel fills what the bounds gained. A frame of another density is sampled, never blended.
fn paint(c: &mut Canvas, frame: &Frame, bounds: Bounds) {
    let stride = c.frame.width() as usize;
    let (left, top) = (bounds.x.max(0) as usize, bounds.y.max(0) as usize);
    let right = (bounds.x.saturating_add_unsigned(bounds.width).max(0) as usize).min(stride);
    let bottom = (bounds.y.saturating_add_unsigned(bounds.height).max(0) as usize).min(c.frame.height() as usize);
    if left >= right || top >= bottom {
        return;
    }
    let width = frame.pixels.width() as usize;
    let rows: Vec<_> = frame.pixels.pixels().chunks_exact(width).collect();
    let edge = rows[rows.len() - 1][width - 1];
    let step = frame.scale / bounds.scale;
    // Offsets inside the bounds are never negative here.
    let source = |at: usize, origin: i32| ((at as i64 - i64::from(origin)) as f64 * step) as usize;
    for (y, dst) in c.frame.pixels_mut().chunks_exact_mut(stride).enumerate().take(bottom).skip(top) {
        let dst = &mut dst[left..right];
        let Some(src) = rows.get(source(y, bounds.y)) else {
            dst.fill(edge);
            continue;
        };
        if step == 1. {
            let src = src.get(source(left, bounds.x)..).unwrap_or_default();
            let kept = src.len().min(dst.len());
            dst[..kept].copy_from_slice(&src[..kept]);
            dst[kept..].fill(edge);
        } else {
            for (x, pixel) in dst.iter_mut().enumerate() {
                *pixel = src.get(source(left + x, bounds.x)).copied().unwrap_or(edge);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tiny_skia::{Color, Pixmap};
    use winit::event::{Ime, WindowEvent};

    fn solid(width: u32, height: u32, gray: u8) -> Frame {
        let mut pixels = Pixmap::new(width, height).unwrap();
        pixels.fill(Color::from_rgba8(gray, gray, gray, 255));
        Frame { pixels, scale: 1. }
    }

    fn fixture() -> Host {
        let mut host = Host::new(std::env::temp_dir(), || {});
        host.select(Page::Browser, "", false);
        for key in [1, 2] {
            host.guests.insert(
                key,
                Guest {
                    id: key + 10,
                    frame: None,
                    replaced: false,
                    loaded: true,
                    failed: false,
                    authenticated: false,
                    checking: false,
                    recheck: false,
                },
            );
        }
        host
    }

    #[test]
    fn hidden_code_keeps_pixels_but_defers_the_session_check_until_entry() {
        let mut host = fixture();
        let code = host.guests.remove(&1).unwrap();
        host.guests.insert(CODE, code);
        host.apps.code = LOCAL_T3_ORIGIN.into();
        host.warm = Warm::Loading(Bounds { x: 44, y: 0, width: 90, height: 80, scale: 1. });
        host.verifier = Some(warm::Verifier::new(13));
        let verified =
            || Event::Session { authenticated: true, one_time_token: false, environment_id: Some("fixture".into()) };
        host.verify_event(Event::State {
            url: LOCAL_T3_ORIGIN.into(),
            title: String::new(),
            loading: false,
            back: false,
            forward: false,
        });
        assert!(!host.verify_event(verified()));
        host.app_state(CODE, LOCAL_T3_ORIGIN, true);
        host.app_state(CODE, LOCAL_T3_ORIGIN, false);
        assert!(!host.event(11, Event::Frame(solid(90, 80, 50)), &mut vec![]));
        assert!(host.guests[&CODE].frame.is_some());
        assert!(!host.guests[&CODE].checking);
        assert!(!host.local.pending() && !host.apps.local_entry && host.visible.is_none());

        host.select(Page::Code, LOCAL_T3_ORIGIN, false);
        assert!(host.verifying_code());
        assert!(!host.guests[&CODE].checking);
        assert!(host.verify_event(verified()));
        assert!(host.guests[&CODE].checking);
        assert!(host.guests[&CODE].frame.is_some());
        assert!(!host.local.pending());
    }

    #[test]
    fn speculative_failure_drops_the_guest_and_does_not_retry() {
        let mut host = fixture();
        let code = host.guests.remove(&1).unwrap();
        host.guests.insert(CODE, code);
        host.apps.code = LOCAL_T3_ORIGIN.into();
        let area = Area { x: 44, y: 0, w: 90, h: 80 };
        host.warm = Warm::Loading(Bounds::new(area, 1.).unwrap());
        assert!(!host.event(11, Event::Error("offline".into()), &mut vec![]));
        host.prepare_code(LOCAL_T3_ORIGIN, area, 1.);
        assert!(matches!(host.warm, Warm::Done));
        assert!(!host.guests.contains_key(&CODE));
        assert!(!host.local.pending());
    }

    #[test]
    fn dismissal_restores_only_the_suspended_browser_guest() {
        let mut host = fixture();
        let mut canvas = Canvas::new();
        let area = Area { x: 0, y: 0, w: 100, h: 80 };
        let commit = WindowEvent::Ime(Ime::Commit("ї".into()));
        host.show(&mut canvas, Some((1, area)));
        host.suspend();
        host.show(&mut canvas, Some((1, area)));
        assert!(!host.window_event(&commit));

        host.focus(true);
        host.suspend();
        host.input(Input::Blur);
        host.suspend(); // Occlusion while the palette is open.
        assert!(!host.window_event(&commit));
        host.show(&mut canvas, Some((1, area)));
        assert!(host.window_event(&commit));

        host.suspend();
        host.show(&mut canvas, Some((2, area)));
        assert!(!host.window_event(&commit));
        host.show(&mut canvas, Some((1, area)));
        assert!(!host.window_event(&commit));

        host.focus(true);
        host.suspend();
        host.select(Page::Browser, "", false);
        host.show(&mut canvas, Some((1, area)));
        assert!(!host.window_event(&commit));
    }

    #[test]
    fn focus_loss_does_not_dismiss_a_code_failure() {
        let mut host = fixture();
        host.page = Some(Page::Code);
        host.apps.message = Some("T3 Code session check timed out");
        host.window_event(&WindowEvent::Focused(false));
        host.suspend();
        host.window_event(&WindowEvent::Focused(true));
        assert!(host.apps.message.is_some());
        host.leave();
        assert!(host.apps.message.is_none());
    }

    #[test]
    fn window_and_overlay_restore_code_focus_but_reject_the_old_clipboard() {
        let mut host = fixture();
        let mut canvas = Canvas::new();
        let area = Area { x: 1, y: 2, w: 100, h: 80 };
        canvas.start(120, 100, 1.);
        host.page = Some(Page::Code);
        let mut code = host.guests.remove(&1).unwrap();
        code.frame = Some(solid(100, 80, 255));
        host.guests.insert(CODE, code);
        host.show(&mut canvas, Some((CODE, area)));
        host.focus(true);
        let accepts_copy = |host: &mut Host| {
            let mut effects = vec![];
            let (pipe, _) = std::io::pipe().unwrap();
            let data = crate::ui::ClipboardData { mime: "text/plain".into(), pipe };
            host.event(11, Event::CopyData(vec![data]), &mut effects);
            matches!(effects.as_slice(), [Effect::CopyData(_)])
        };
        assert!(accepts_copy(&mut host));
        let before = host.paste_target().unwrap();
        host.window_event(&WindowEvent::Focused(false));
        assert!(host.paste_target().is_none());
        assert!(!accepts_copy(&mut host));
        host.window_event(&WindowEvent::Focused(true));
        let after = host.paste_target().unwrap();
        assert_ne!(before, after);
        host.suspend();
        assert!(!accepts_copy(&mut host));
        canvas.frame.fill(tiny_skia::Color::BLACK);
        host.draw_suspended(&mut canvas, area);
        assert_eq!(canvas.frame.pixel(0, 2).unwrap().red(), 0);
        assert_eq!(canvas.frame.pixel(1, 2).unwrap().red(), 255);
        assert_eq!(canvas.frame.pixel(101, 2).unwrap().red(), 0);
        assert!(host.paste_target().is_none());
        host.show(&mut canvas, Some((CODE, area)));
        assert_ne!(host.paste_target().unwrap(), after);
        host.signed_out(CODE);
        assert!(host.guests[&CODE].frame.is_none());
    }

    #[test]
    fn a_frame_survives_loading_hiding_and_resizing_but_not_another_origin() {
        let mut host = fixture();
        let mut canvas = Canvas::new();
        canvas.start(120, 100, 1.);
        let red = |canvas: &Canvas, x, y| canvas.frame.pixel(x, y).unwrap().red();
        let mut effects = vec![];
        let loading = || Event::State {
            url: "http://127.0.0.1:3773/settings".into(),
            title: String::new(),
            loading: true,
            back: false,
            forward: false,
        };
        host.show(&mut canvas, Some((1, Area { x: 10, y: 10, w: 60, h: 40 })));
        assert!(host.event(11, Event::Frame(solid(60, 40, 200)), &mut effects));
        // A route change, a reload and a forwarded command all report loading first.
        host.event(11, loading(), &mut effects);
        assert!(!host.event(11, Event::Document { same_origin: true }, &mut effects));
        host.send(1, Command::Reload);
        assert!(host.guests[&1].frame.is_some());

        // The window grew before the page painted at the new size.
        canvas.frame.fill(Color::BLACK);
        host.show(&mut canvas, Some((1, Area { x: 10, y: 10, w: 80, h: 50 })));
        assert_eq!([red(&canvas, 9, 10), red(&canvas, 10, 10), red(&canvas, 69, 49)], [0, 200, 200]);
        assert_eq!([red(&canvas, 89, 59), red(&canvas, 90, 59), red(&canvas, 89, 60)], [200, 0, 0]);
        // It shrank. The frame is cut at the bounds.
        canvas.frame.fill(Color::BLACK);
        host.show(&mut canvas, Some((1, Area { x: 10, y: 10, w: 30, h: 20 })));
        assert_eq!([red(&canvas, 39, 29), red(&canvas, 40, 29), red(&canvas, 39, 30)], [200, 0, 0]);

        // Another tab and back. The hidden tab accepts no frames and keeps its own.
        host.show(&mut canvas, Some((2, Area { x: 10, y: 10, w: 30, h: 20 })));
        assert!(!host.event(11, Event::Frame(solid(30, 20, 90)), &mut effects));
        canvas.frame.fill(Color::BLACK);
        host.show(&mut canvas, Some((1, Area { x: 10, y: 10, w: 30, h: 20 })));
        assert_eq!(red(&canvas, 10, 10), 200);

        // Another origin committed, also while the tab is hidden.
        assert!(host.event(11, Event::Document { same_origin: false }, &mut effects));
        assert!(host.guests[&1].frame.is_none());
        host.event(11, Event::Frame(solid(30, 20, 90)), &mut effects);
        host.show(&mut canvas, Some((2, Area { x: 10, y: 10, w: 30, h: 20 })));
        assert!(!host.event(11, Event::Document { same_origin: false }, &mut effects));
        assert!(host.guests[&1].frame.is_none());
    }

    #[test]
    fn a_frame_of_another_density_is_sampled_and_offscreen_bounds_are_cut() {
        let mut canvas = Canvas::new();
        canvas.start(40, 30, 2.);
        let red = |canvas: &Canvas, x, y| canvas.frame.pixel(x, y).unwrap().red();
        let mut frame = solid(10, 10, 50);
        frame.pixels.pixels_mut()[0] = tiny_skia::PremultipliedColorU8::from_rgba(255, 255, 255, 255).unwrap();
        canvas.frame.fill(Color::BLACK);
        // Painted at 1x, shown at 2x: every pixel covers two.
        paint(&mut canvas, &frame, Bounds { x: 4, y: 4, width: 30, height: 20, scale: 2. });
        let c = &canvas;
        assert_eq!([red(c, 4, 4), red(c, 5, 5), red(c, 6, 4), red(c, 4, 6)], [255, 255, 50, 50]);
        assert_eq!(
            [red(c, 23, 23), red(c, 24, 23), red(c, 33, 23), red(c, 34, 23), red(c, 33, 24)],
            [50, 50, 50, 0, 0]
        );
        frame.scale = 2.;
        paint(&mut canvas, &frame, Bounds { x: -5, y: -5, width: 100, height: 100, scale: 2. });
        let c = &canvas;
        assert_eq!([red(c, 0, 0), red(c, 4, 4), red(c, 5, 5), red(c, 39, 29)], [50, 50, 50, 50]);
        paint(&mut canvas, &frame, Bounds { x: 50, y: 50, width: 10, height: 10, scale: 2. });
    }

    #[test]
    fn clipboard_epoch_changes_on_click_tab_switch_and_navigation() {
        use winit::event::{DeviceId, ElementState, MouseButton};
        let mut host = fixture();
        let mut canvas = Canvas::new();
        let area = Area { x: 0, y: 0, w: 100, h: 80 };
        host.show(&mut canvas, Some((1, area)));
        host.focus(true);
        let before = host.paste_target().unwrap();
        let device_id = DeviceId::dummy();
        host.window_event(&WindowEvent::CursorMoved { device_id, position: (10., 10.).into() });
        for state in [ElementState::Pressed, ElementState::Released] {
            assert!(host.window_event(&WindowEvent::MouseInput { device_id, state, button: MouseButton::Middle }));
        }
        let after = host.paste_target().unwrap();
        assert_ne!(before, after);
        host.show(&mut canvas, Some((2, area)));
        host.show(&mut canvas, Some((1, area)));
        host.focus(true);
        let returned = host.paste_target().unwrap();
        assert_ne!(after, returned);
        host.send(1, Command::Reload);
        assert_ne!(host.paste_target().unwrap(), returned);
        let mut effects = vec![];
        host.copy(12, "hidden".into(), &mut effects);
        host.copy(11, "x".repeat(input::MAX_CLIPBOARD + 1), &mut effects);
        assert!(effects.is_empty());
    }
}

#[cfg(test)]
mod warm_tests;
