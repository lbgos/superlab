//! A profile owns one Chromium process. A host tab owns one page target.
//! Only the UI thread calls Engine. Pipe I/O, decoding and shutdown run off the render path.
//! Space profiles run Chromium extensions in the same browser; app profiles never do.

#[path = "engine/blocking.rs"]
mod blocking;
#[path = "engine/cdp.rs"]
mod cdp;
#[path = "engine/cursor.rs"]
mod cursor;
#[path = "engine/extensions.rs"]
mod extensions;
#[path = "engine/frames.rs"]
mod frames;
#[path = "engine/input.rs"]
mod input;
#[path = "engine/page.rs"]
mod page;
#[path = "engine/paste.rs"]
mod paste;
#[path = "engine/policy.rs"]
mod policy;
#[path = "engine/requests.rs"]
mod requests;
#[path = "engine/t3_theme.rs"]
pub mod t3_theme;
#[path = "engine/webstore.rs"]
mod webstore;

use cdp::{Browser, Message};
#[allow(unused_imports)]
pub use extensions::{CANCELED, Extension, ExtensionEvent, ExtensionRequest};
use page::Page;
pub(crate) use page::dialogs::plain as dialog_text;
use serde_json::Value;
use std::{
    cell::RefCell,
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::Instant,
};
use tiny_skia::Pixmap;

/// Whether `ExtensionRequest::InstallStore` installs verified Chrome Web Store packages.
/// Native controls for Web Store installs stay hidden while this is false.
pub const WEB_STORE_INSTALLS: bool = true;

#[derive(Clone, PartialEq, Eq, Hash)]
pub enum Profile {
    Space(String),
    T3(String),
}

#[derive(Clone, Copy)]
pub struct Viewport {
    pub width: u32,
    pub height: u32,
    pub scale: f64,
}

pub struct Basic {
    pub origin: String,
    request: String,
    serial: u64,
}

pub(crate) const MAX_PROMPT: usize = 1 << 20;

pub enum Question {
    Basic(Basic),
    Script { token: u64, origin: String, message: String, default: Option<String>, alert: bool, repeated: bool },
}

pub enum Command {
    LeaveQuestion(u64),
    Answer {
        token: u64,
        text: Option<String>,
        silence: bool,
    },
    Basic(Basic, Option<[String; 2]>),
    Navigate(String),
    Back,
    Forward,
    Reload,
    Stop,
    Restart,
    Close,
    Visible(bool),
    Resize(Viewport),
    Focus(bool),
    Move {
        x: f64,
        y: f64,
        modifiers: u8,
    },
    Button {
        x: f64,
        y: f64,
        button: u8,
        down: bool,
        count: u8,
        modifiers: u8,
    },
    Scroll {
        x: f64,
        y: f64,
        dx: f64,
        dy: f64,
        modifiers: u8,
    },
    Key {
        key: String,
        code: String,
        text: String,
        down: bool,
        repeat: bool,
        modifiers: u8,
    },
    Text(String),
    /// Native clipboard text from an explicit paste. Inserted only into the focused editable field.
    Paste(String),
    /// A PNG from an explicit paste, delivered as the page's own paste event into the focused editable field.
    PastePng(Vec<u8>),
    /// Runs the page's copy or cut command and answers with `Event::Copy`.
    Copy {
        cut: bool,
    },
    /// Remembers the element that has focus as dictation target `n` when the dictation key goes down.
    Mark(u64),
    /// Types dictated text only if target `n` still has focus and takes text. Answers with `Event::Dictated`.
    Dictate(u64, String),
    #[cfg(feature = "code-bench")]
    MeasureComposer(bool),
    ReadScroll {
        url: String,
        until: Instant,
        reply: mpsc::Sender<[i32; 2]>,
    },
    RestoreScroll(String, [i32; 2]),
    CheckSession,
    T3Palette(t3_theme::Palette),
    Pair(String),
}

/// The page's pixels, opaque, as Chromium last painted them.
pub struct Frame {
    pub pixels: Pixmap,
    /// Device pixels per CSS pixel the page was rendered at.
    pub scale: f64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum VoiceFocus {
    Editor,
    Page,
}

pub enum Event {
    Question(Question),
    DialogClosed(u64),
    /// What was focused when Right Ctrl went down. Private or inaccessible elements never qualify.
    Marked(u64, VoiceFocus),
    /// Sent on damage only. The host keeps the last one until the page says otherwise.
    Frame(Frame),
    /// The page committed another document. Earlier frames stay valid only on the same origin.
    Document {
        same_origin: bool,
    },
    State {
        url: String,
        title: String,
        loading: bool,
        back: bool,
        forward: bool,
    },
    Open(String),
    /// A live Chromium window, already attached to its opener's profile.
    Window(Id),
    Error(String),
    /// Plain text the page placed on its clipboard after `Command::Copy`.
    Copy(String),
    /// Representations offered by a focused guest clipboard write on Wayland.
    CopyData(Vec<crate::ui::ClipboardData>),
    /// Whether `Command::Dictate` typed its text.
    Dictated(bool),
    /// A window closed itself, or an extension has no popup.
    Closed,
    /// The cursor the page shows under the pointer changed.
    Cursor(winit::window::CursorIcon),
    SignedOut,
    SessionError,
    Session {
        authenticated: bool,
        one_time_token: bool,
        environment_id: Option<String>,
    },
    TabIndicator(TabIndicator),
}

pub enum TabIndicator {
    Playing(bool),
    Icon(String),
}

type Id = u64;
type Result<T> = std::result::Result<T, &'static str>;
type Inbox<T> = Arc<Mutex<Vec<T>>>;

#[derive(Clone)]
struct Output {
    serial: Arc<AtomicU64>,
    inbox: Inbox<(Id, Event)>,
    extensions: Inbox<(String, ExtensionEvent)>,
    frames: Arc<frames::Frames>,
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl Output {
    fn key(&self) -> Id {
        self.serial.fetch_add(1, Ordering::Relaxed) + 1
    }

    fn send(&self, id: Id, event: Event) {
        let mut queue = self.inbox.lock().unwrap();
        let wake = queue.is_empty();
        queue.push((id, event));
        drop(queue);
        if wake {
            (self.wake)();
        }
    }

    /// Only the newest frame of a page is kept. `current` counts the documents whose frames
    /// were invalidated, so a frame decoded late never follows the event that retired it.
    fn frame(&self, id: Id, frame: Frame, document: u64, current: &AtomicU64) {
        let mut queue = self.inbox.lock().unwrap();
        if current.load(Ordering::Acquire) != document {
            return;
        }
        let wake = queue.is_empty();
        queue.retain(|(tab, e)| *tab != id || !matches!(e, Event::Frame(_)));
        queue.push((id, Event::Frame(frame)));
        drop(queue);
        if wake {
            (self.wake)();
        }
    }

    fn extension(&self, space: &str, event: ExtensionEvent) {
        self.extensions.lock().unwrap().push((space.to_owned(), event));
        (self.wake)();
    }
}

use crate::settings::connected::Request as SettingsRequest;
const SETTINGS: Id = u64::MAX - 1;

enum Opening {
    Settings(SettingsRequest),
    Normal,
    Preload,
    Verifier,
}

struct Worker {
    tx: mpsc::Sender<Message>,
    join: JoinHandle<()>,
}

pub struct Engine {
    root: PathBuf,
    out: Output,
    browser_dark: bool,
    direct_drawing: bool,
    browser_direct: bool,
    workers: RefCell<HashMap<Profile, Worker>>,
    tabs: RefCell<HashMap<Id, (Id, Profile)>>,
    decoder: RefCell<Option<JoinHandle<()>>>,
}

impl Engine {
    pub fn new(root: PathBuf, wake: impl Fn() + Send + Sync + 'static) -> Self {
        let out = Output {
            serial: Arc::default(),
            inbox: Arc::default(),
            extensions: Arc::default(),
            frames: Arc::default(),
            wake: Arc::new(wake),
        };
        Self {
            root,
            out,
            decoder: RefCell::default(),
            browser_dark: false,
            direct_drawing: true,
            browser_direct: true,
            workers: RefCell::default(),
            tabs: RefCell::default(),
        }
    }

    /// Every profile follows prefers-color-scheme. Only Spaces also darken unstyled pages.
    pub fn set_browser_dark(&mut self, dark: bool) {
        if self.browser_dark == dark {
            return;
        }
        self.browser_dark = dark;
        for worker in self.workers.get_mut().values() {
            let _ = worker.tx.send(Message::Dark(dark));
        }
    }

    pub fn blocking(&self, space: &str, sites: Option<&[String]>, start: bool) {
        let profile = Profile::Space(space.to_owned());
        if start || self.workers.borrow().contains_key(&profile) {
            let _ = self.worker(&profile).send(Message::Blocking(sites.map(<[String]>::to_vec)));
        }
    }

    pub fn drawing(&mut self, code: bool, browser: bool) {
        if (self.direct_drawing, self.browser_direct) == (code, browser) {
            return;
        }
        for (profile, worker) in self.workers.get_mut() {
            let (old, new) = match profile {
                Profile::T3(_) => (self.direct_drawing, code),
                Profile::Space(_) => (self.browser_direct, browser),
            };
            if old != new {
                let _ = worker.tx.send(Message::Drawing(new));
            }
        }
        self.direct_drawing = code;
        self.browser_direct = browser;
    }

    pub fn direct(&self, canvas: &mut crate::paint::Canvas, id: Id, area: [i32; 4]) -> bool {
        self.tabs.borrow().get(&id).is_some_and(|(key, _)| canvas.guest_surface(*key, area))
    }

    fn worker(&self, profile: &Profile) -> mpsc::Sender<Message> {
        if self.decoder.borrow().is_none() {
            let decoder = self.out.clone();
            *self.decoder.borrow_mut() = thread::Builder::new().spawn(move || decoder.frames.run(&decoder)).ok();
        }
        let mut workers = self.workers.borrow_mut();
        let worker = workers.entry(profile.clone()).or_insert_with(|| {
            let (tx, rx) = mpsc::channel();
            let mut actor = Actor {
                root: self.root.clone(),
                dark: self.browser_dark,
                profile: profile.clone(),
                out: self.out.clone(),
                pages: HashMap::new(),
                browser: None,
                try_wayland: if profile.extensions() { self.browser_direct } else { self.direct_drawing },
                tx: tx.clone(),
                serial: 0,
                settings: None,
                extensions: extensions::State::default(),
                exceptions: Some(vec![]),
            };
            Worker { tx, join: thread::spawn(move || actor.run(rx)) }
        });
        worker.tx.clone()
    }

    pub fn open(&self, id: Id, profile: Profile, url: String, viewport: Viewport) {
        self.open_page(id, profile, url, viewport, Opening::Normal);
    }

    pub fn preload(&self, id: Id, profile: Profile, url: String, viewport: Viewport) {
        self.open_page(id, profile, url, viewport, Opening::Preload);
    }

    /// A blank hidden document in the Code partition runs the existing isolated
    /// session check while the app itself remains frozen.
    pub fn verifier(&self, id: Id, origin: &str) {
        let viewport = Viewport { width: 1, height: 1, scale: 1. };
        self.open_page(id, Profile::T3(origin.into()), format!("{origin}/"), viewport, Opening::Verifier);
    }

    pub fn stop_profiles(&mut self, code: bool) {
        let keep = |p: &Profile| matches!(p, Profile::T3(_)) != code;
        self.tabs.get_mut().retain(|_, (_, p)| keep(p));
        self.workers.get_mut().retain(|p, worker| {
            if keep(p) {
                return true;
            }
            let _ = worker.tx.send(Message::Quit);
            false
        });
        if self.workers.get_mut().is_empty() {
            self.out.frames.stop();
            if let Some(decoder) = self.decoder.take() {
                let _ = decoder.join();
            }
            self.out.frames = Arc::default();
        }
    }

    pub fn close_settings(&self) {
        if self.tabs.borrow().contains_key(&SETTINGS) {
            self.send(SETTINGS, Command::Close);
        }
    }

    pub fn settings(&self, origin: &str, request: SettingsRequest) {
        let Ok(profile) = Profile::T3(origin.into()).normalized() else { return };
        let viewport = Viewport { width: 1, height: 1, scale: 1. };
        let key = self.tabs.borrow_mut().entry(SETTINGS).or_insert_with(|| (self.out.key(), profile.clone())).0;
        // Navigate to T3's metadata document. Its real response establishes
        // the origin's network address space for Chromium's WebSocket checks.
        let _ = self.worker(&profile).send(Message::Open(
            key,
            format!("{origin}/.well-known/t3/environment"),
            viewport,
            Opening::Settings(request),
        ));
    }

    fn open_page(&self, id: Id, profile: Profile, url: String, viewport: Viewport, opening: Opening) {
        self.send(id, Command::Close);
        let key = self.out.key();
        let normalized = profile.clone().normalized();
        self.tabs.borrow_mut().insert(id, (key, normalized.clone().unwrap_or(profile)));
        let profile = match normalized {
            Ok(profile) => profile,
            Err(error) => return self.out.send(key, Event::Error(error.into())),
        };
        let _ = self.worker(&profile).send(Message::Open(key, url, viewport, opening));
    }

    pub fn send(&self, id: Id, cmd: Command) {
        if crate::trace::on() {
            let name = match &cmd {
                Command::Move { .. } => "move",
                Command::Button { .. } => "button",
                Command::Scroll { .. } => "scroll",
                Command::Key { .. } => "key",
                Command::Text(_) => "text",
                Command::Resize(_) => "resize",
                Command::Visible(_) => "visible",
                Command::Focus(_) => "focus",
                _ => "command",
            };
            trace!("send {id} {name}");
        }
        let mut tabs = self.tabs.borrow_mut();
        let close = matches!(cmd, Command::Close);
        if let Some((key, profile)) = tabs.get(&id)
            && let Some(worker) = self.workers.borrow().get(profile)
        {
            if matches!(profile, Profile::T3(_)) {
                match cmd {
                    Command::Key { down: true, .. } => crate::code_timing::key(),
                    Command::Visible(show) => crate::code_timing::visible(show),
                    _ => {}
                }
            }
            let _ = worker.tx.send(Message::Command(*key, cmd));
        }
        if close {
            tabs.remove(&id);
        }
    }

    /// Extension management for one Space. Each request comes from an explicit native action.
    /// `Action.popup` is a new host id that then behaves like a tab without navigation.
    pub fn extensions(&self, space: &str, request: ExtensionRequest) {
        let profile = match Profile::Space(space.into()).normalized() {
            Ok(profile) => profile,
            Err(error) => {
                let event = match request {
                    ExtensionRequest::InstallStore(id) => ExtensionEvent::StoreResult { id, result: Err(error) },
                    _ => ExtensionEvent::Error(error),
                };
                return self.out.extension(space, event);
            }
        };
        let request = match request {
            ExtensionRequest::Action { tab, extension, popup } => {
                self.send(popup, Command::Close);
                let key = self.out.key();
                let owner = self.tabs.borrow().get(&tab).filter(|(_, p)| *p == profile).map(|(key, _)| *key);
                self.tabs.borrow_mut().insert(popup, (key, profile.clone()));
                let Some(owner) = owner.filter(|_| extensions::valid_id(&extension)) else {
                    return self.out.send(key, Event::Closed);
                };
                ExtensionRequest::Action { tab: owner, extension, popup: key }
            }
            request => request,
        };
        let _ = self.worker(&profile).send(Message::Extension(request));
    }

    #[cfg(test)]
    fn drain(&self) -> Vec<(Id, Event)> {
        let mut next = self.tabs.borrow().keys().copied().max().unwrap_or(0);
        self.drain_windows(&mut next)
    }

    pub fn drain_windows(&self, next: &mut Id) -> Vec<(Id, Event)> {
        let mut tabs = self.tabs.borrow_mut();
        std::mem::take(&mut *self.out.inbox.lock().unwrap())
            .into_iter()
            .filter_map(|(key, mut event)| {
                let (&id, (_, profile)) = tabs.iter().find(|(_, (k, _))| *k == key)?;
                // A redirect, message and close can all arrive before the next UI tick.
                // Bind the window before translating any later events in this batch.
                if let Event::Window(child) = event {
                    let profile = profile.clone();
                    *next += 1;
                    tabs.insert(*next, (child, profile));
                    event = Event::Window(*next);
                }
                Some((id, event))
            })
            .collect()
    }

    /// Events per Space name, in order.
    pub fn drain_extensions(&self) -> Vec<(String, ExtensionEvent)> {
        std::mem::take(&mut *self.out.extensions.lock().unwrap())
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        for worker in self.workers.get_mut().values() {
            let _ = worker.tx.send(Message::Quit);
        }
        for (_, worker) in self.workers.get_mut().drain() {
            let _ = worker.join.join();
        }
        self.out.frames.stop();
        if let Some(decoder) = self.decoder.take() {
            let _ = decoder.join();
        }
    }
}

struct Actor {
    root: PathBuf,
    dark: bool,
    profile: Profile,
    out: Output,
    pages: HashMap<Id, Page>,
    browser: Option<Browser>,
    try_wayland: bool,
    tx: mpsc::Sender<Message>,
    serial: u64,
    settings: Option<(Id, SettingsRequest, Option<u64>)>,
    extensions: extensions::State,
    exceptions: Option<Vec<String>>,
}

impl Actor {
    fn run(&mut self, rx: mpsc::Receiver<Message>) {
        if self.profile.extensions() {
            extensions::sweep(&self.store());
        }
        // A dialog loop can block even Target.closeTarget. Never wait on
        // the pipe here: other tabs and Fetch still need this actor.
        let mut stopping = HashMap::<Id, Command>::new();
        loop {
            // Due timers run ahead of the next message, so a busy channel cannot hold them back.
            if self.deadline().is_some_and(|deadline| deadline <= Instant::now()) {
                self.expire();
            }
            let next_stop = stopping
                .keys()
                .map(|id| {
                    (
                        self.pages
                            .get(id)
                            .and_then(|p| p.drain.as_ref())
                            .map_or_else(Instant::now, |stop| stop.deadline),
                        *id,
                    )
                })
                .min();
            let due = next_stop.map(|(time, _)| time);
            let incoming = match self.deadline().into_iter().chain(due).min() {
                Some(_) if due.is_some_and(|t| t <= Instant::now()) => None,
                Some(deadline) => match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                    Ok(message) => Some(message),
                    Err(mpsc::RecvTimeoutError::Timeout) => None,
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                },
                None => match rx.recv() {
                    Ok(message) => Some(message),
                    Err(_) => break,
                },
            };
            let message = match incoming {
                Some(Message::Command(
                    id,
                    cmd @ (Command::LeaveQuestion(_)
                    | Command::Navigate(_)
                    | Command::Back
                    | Command::Forward
                    | Command::Reload
                    | Command::Close),
                )) => {
                    if let Some(next) = stopping.get_mut(&id) {
                        if !matches!(cmd, Command::LeaveQuestion(_)) {
                            if let Some(page) = self.pages.get_mut(&id) {
                                page.destination(&self.profile, &cmd);
                            }
                            *next = cmd;
                        }
                        continue;
                    }
                    if let Some(page) = self.pages.get_mut(&id)
                        && let Some(browser) = self.browser.as_mut()
                        && page.interrupt(browser, &cmd)
                    {
                        page.destination(&self.profile, &cmd);
                        stopping.insert(id, cmd);
                        continue;
                    }
                    Message::Command(id, cmd)
                }
                Some(Message::Packet(serial, ref packet))
                    if serial == self.serial
                        && !stopping.is_empty()
                        && let Some(request) = packet["id"].as_u64()
                        && let Some(&id) = stopping
                            .keys()
                            .find(|id| self.pages.get(id).and_then(|p| p.drain.as_ref()?.request) == Some(request)) =>
                {
                    if let (Some(page), Some(browser)) = (self.pages.get_mut(&id), self.browser.as_mut()) {
                        page.stopped(browser);
                    }
                    Message::Command(id, stopping.remove(&id).unwrap())
                }
                Some(message) => message,
                None => {
                    let Some((_, id)) = next_stop.filter(|(until, _)| *until <= Instant::now()) else {
                        continue;
                    };
                    if let (Some(page), Some(browser)) = (self.pages.get_mut(&id), self.browser.as_mut()) {
                        page.stopped(browser);
                    }
                    Message::Command(id, stopping.remove(&id).unwrap())
                }
            };
            let (id, result) = match message {
                Message::Drawing(direct) => {
                    self.try_wayland = direct;
                    crate::code_timing::log(if direct { "Drawing Direct" } else { "Drawing Compatible" });
                    if self.browser.is_some() {
                        self.restart();
                    }
                    continue;
                }
                Message::Blocking(exceptions) => {
                    if self.exceptions != exceptions {
                        self.exceptions = exceptions;
                        if let Some(browser) = &mut self.browser
                            && browser.configure_blocker(self.exceptions.as_deref()).is_err()
                        {
                            self.out.extension(self.space(), ExtensionEvent::Error(blocking::ERROR));
                        }
                    }
                    continue;
                }
                Message::Dark(dark) => {
                    self.dark = dark;
                    let auto = self.profile.extensions();
                    if let Some(browser) = &mut self.browser {
                        for page in self.pages.values().filter(|page| !page.session.is_empty() && !page.popup) {
                            if let Err(error) = page.set_dark(browser, dark, auto) {
                                self.out.send(page.id, Event::Error(error.into()));
                            }
                        }
                    }
                    continue;
                }
                Message::Open(id, url, viewport, opening) => {
                    let mut page = Page::new(id, self.out.clone(), url, viewport);
                    page.preloading = matches!(opening, Opening::Preload);
                    page.verifier = matches!(opening, Opening::Verifier);
                    if let Opening::Settings(request) = opening {
                        self.settings = Some((id, request, None));
                        if self.pages.contains_key(&id) {
                            self.run_settings();
                            continue;
                        }
                    }
                    self.pages.insert(id, page);
                    (id, self.start(id, None))
                }
                Message::Command(id, Command::Basic(challenge, answer)) => {
                    if challenge.serial == self.serial
                        && self.pages.contains_key(&id)
                        && let Some(browser) = &mut self.browser
                    {
                        let response = match answer {
                            Some([username, password]) => serde_json::json!({
                                "response":"ProvideCredentials","username":username,"password":password
                            }),
                            None => serde_json::json!({"response":"CancelAuth"}),
                        };
                        let _ = browser.send(
                            "",
                            "Fetch.continueWithAuth",
                            serde_json::json!({
                                "requestId":challenge.request, "authChallengeResponse":response
                            }),
                        );
                    }
                    continue;
                }
                Message::Command(id, Command::Close) => {
                    self.close(id);
                    continue;
                }
                Message::Command(id, Command::Pair(url)) => (id, self.start(id, Some(url))),
                Message::Command(id, Command::Restart) => (id, self.start(id, None)),
                Message::Command(id, Command::Navigate(raw)) if !self.pages.get(&id).is_some_and(|p| p.popup) => {
                    (id, self.navigate(id, &raw))
                }
                Message::Command(id, cmd) => {
                    let Some(page) = self.pages.get_mut(&id) else { continue };
                    match self.browser.as_mut() {
                        Some(browser) if !page.session.is_empty() => (id, page.command(browser, &self.profile, cmd)),
                        _ => continue,
                    }
                }
                Message::Extension(request) => {
                    self.extension(request);
                    continue;
                }
                Message::Unpacked(store, result) => {
                    self.unpacked(store, result);
                    continue;
                }
                Message::Packet(serial, packet) if serial == self.serial => {
                    self.packet(packet);
                    continue;
                }
                Message::Disconnected(serial) if serial == self.serial && self.browser.is_some() => {
                    if self.fallback("Chromium debugging pipe disconnected") {
                        continue;
                    }
                    self.browser = None;
                    for (id, cmd) in stopping.drain() {
                        if matches!(cmd, Command::Close) {
                            self.close(id);
                        }
                    }
                    self.reset_extensions();
                    let popups: Vec<_> = self.pages.values().filter(|p| p.popup).map(|p| p.id).collect();
                    for id in popups {
                        self.close_popup(id);
                    }
                    for page in self.pages.values_mut() {
                        page.failed();
                    }
                    continue;
                }
                Message::Quit => break,
                _ => continue,
            };
            if let Err(error) = result {
                if self.settings.as_ref().is_some_and(|s| s.0 == id) {
                    self.settings = None;
                }
                self.out.send(id, Event::Error(error.into()));
            }
        }
        self.discard_reviews();
    }

    fn close(&mut self, id: Id) {
        if self.settings.as_ref().is_some_and(|s| s.0 == id) {
            self.settings = None;
        }
        let Some(page) = self.pages.remove(&id) else { return };
        let owned: Vec<_> = self.pages.values().filter(|p| p.owner == Some(id)).map(|p| p.id).collect();
        for popup in owned {
            self.close_popup(popup);
        }
        self.extensions.forget(id);
        if !self.pages.values().any(|p| !p.popup) && !self.extensions.busy() {
            self.pages.clear();
            self.browser = None;
            self.reset_extensions();
        } else if let Some(browser) = &mut self.browser
            && !page.target.is_empty()
        {
            browser.close(&page.target);
        }
    }

    fn close_popup(&mut self, id: Id) {
        if let Some(page) = self.pages.remove(&id) {
            if let Some(browser) = &mut self.browser
                && !page.target.is_empty()
            {
                browser.close(&page.target);
            }
            self.out.send(id, Event::Closed);
        }
    }

    // A crashed guest or a failed window setup gets one clean restart using
    // the existing headless path. Never replay pairing links or pending input.
    fn fallback(&mut self, reason: &str) -> bool {
        if !self.browser.as_ref().is_some_and(|b| b.surface.is_some()) {
            return false;
        }
        let label = if self.profile.origin().is_some() { "Code" } else { "Browser" };
        trace!("{label} fallback {reason}");
        crate::code_timing::log(&format!("{label} fallback {reason}"));
        self.try_wayland = false;
        self.restart();
        true
    }

    fn restart(&mut self) {
        let popups: Vec<_> = self.pages.values().filter(|p| p.popup).map(|p| p.id).collect();
        for id in popups {
            self.close_popup(id);
        }
        self.browser = None;
        if let Some((_, _, seq)) = &mut self.settings {
            *seq = None;
        }
        let mut pages = self
            .pages
            .values_mut()
            .map(|p| {
                p.target.clear();
                (p.verifier, p.id)
            })
            .collect::<Vec<_>>();
        // Hidden verifier targets require an existing normal target.
        pages.sort_unstable();
        for (_, id) in pages {
            if let Err(error) = self.start(id, None) {
                self.out.send(id, Event::Error(error.into()));
            }
        }
    }

    fn launch(&mut self) -> Result<&mut Browser> {
        if self.browser.is_none() {
            self.reset_extensions();
            let app = self.profile.origin().is_some();
            let label = if app { "Code" } else { "Browser" };
            let mut direct = if self.try_wayland {
                match crate::guest_surface::Session::open(false, app) {
                    Ok(pair) => Some(pair),
                    Err(reason) => {
                        crate::code_timing::log(&format!("{label} fallback {reason}"));
                        trace!("{label} fallback {reason}");
                        None
                    }
                }
            } else {
                None
            };
            loop {
                self.serial += 1;
                let trying = direct.is_some();
                let gpu = direct.as_ref().is_some_and(|(s, _)| !s.software);
                match Browser::launch(
                    &self.root,
                    &self.profile.partition(),
                    app,
                    self.exceptions.as_deref(),
                    self.serial,
                    self.tx.clone(),
                    direct.take(),
                ) {
                    Err(reason) if trying => {
                        trace!("{label} fallback launch failed: {reason}");
                        crate::code_timing::log(&format!("{label} fallback launch failed: {reason}"));
                        if gpu {
                            direct = crate::guest_surface::Session::open(true, app).ok();
                        }
                        self.try_wayland = direct.is_some();
                    }
                    result => {
                        self.browser = Some(result?);
                        break;
                    }
                }
            }
            if self.profile.extensions() {
                self.restore();
            }
        }
        Ok(self.browser.as_mut().unwrap())
    }

    fn address(&mut self, raw: &str, pairing: bool) -> Result<url::Url> {
        let url = self.profile.navigation(raw, pairing)?;
        if url.scheme() == policy::EXTENSION && !self.installed(url.host_str().unwrap_or_default())? {
            return Err(policy::DENIED);
        }
        Ok(url)
    }

    fn navigate(&mut self, id: Id, raw: &str) -> Result<()> {
        if !self.pages.get(&id).is_some_and(|p| !p.session.is_empty()) || self.browser.is_none() {
            return Ok(());
        }
        let address = self.address(raw, false)?;
        let browser = self.browser.as_mut().unwrap();
        self.pages.get_mut(&id).unwrap().navigate(browser, address)
    }

    fn start(&mut self, id: Id, pairing: Option<String>) -> Result<()> {
        let Some(page) = self.pages.get(&id) else { return Ok(()) };
        if page.popup {
            return Ok(());
        }
        // A fresh target re-runs the app bootstrap even if the current page
        // is already on /pair and only the fragment would change.
        let address = match pairing {
            Some(url) => self.profile.navigation(&url, true)?,
            None if page.pairing => self.profile.navigation(self.profile.origin().ok_or(policy::DENIED)?, false)?,
            None => {
                let url = page.url.clone();
                self.launch()?;
                self.address(&url, false)?
            }
        };
        let (app, dark, auto) = (self.profile.origin().is_some(), self.dark, self.profile.extensions());
        self.launch()?;
        let browser = self.browser.as_mut().unwrap();
        let page = self.pages.get_mut(&id).unwrap();
        let old = std::mem::take(&mut page.target);
        let result = page.start(browser, address, app, dark, auto);
        if !old.is_empty() {
            browser.close(&old);
        }
        if let Err(reason) = result
            && self.fallback(reason)
        {
            return Ok(());
        }
        result
    }

    fn run_settings(&mut self) {
        let Some((id, request, sequence)) = &mut self.settings else { return };
        let Some(page) = self.pages.get(id) else { return };
        let Some(browser) = &mut self.browser else { return };
        let Some(origin) = self.profile.origin() else { return };
        let Ok(world) = browser.call(
            &page.session,
            "Page.createIsolatedWorld",
            serde_json::json!({"frameId":page.target,"worldName":"superlab-settings"}),
        ) else {
            return;
        };
        *sequence = browser
            .send(
                &page.session,
                "Runtime.evaluate",
                serde_json::json!({
                    "contextId":world["executionContextId"],"expression":request.script(origin),
                    "awaitPromise":true,"returnByValue":true,"silent":true
                }),
            )
            .ok();
    }

    fn packet(&mut self, packet: Value) {
        if let Some((id, _, seq)) = &self.settings
            && let Some(page) = self.pages.get(id)
            && packet["sessionId"] == page.session
        {
            if seq.is_none() && packet["method"] == "Page.loadEventFired" {
                self.run_settings();
            } else if seq.is_some() && *seq == packet["id"].as_u64() {
                let (_, request, _) = self.settings.take().unwrap();
                let values = serde_json::from_value(packet["result"]["result"]["value"].clone()).unwrap_or_default();
                let _ = request.reply.send(values);
                (self.out.wake)();
                return;
            }
        }
        if self.extensions.packet(&packet) {
            self.extension_packet(packet);
            return;
        }
        let Some(browser) = &mut self.browser else { return };
        if browser.gpu_reply(&packet, !self.profile.extensions()) {
            return;
        }
        let params = &packet["params"];
        let method = packet["method"].as_str().unwrap_or_default();
        if browser.surface.is_some()
            && ((matches!(method, "Target.targetCrashed" | "Target.targetDestroyed")
                && self.pages.values().any(|p| !p.popup && p.owner.is_none() && p.target == params["targetId"]))
                || (method == "Inspector.targetCrashed"
                    && self.pages.values().any(|p| p.session == packet["sessionId"])))
        {
            self.fallback(method);
            return;
        }
        match method {
            "Fetch.requestPaused" if self.profile.extensions() && params["resourceType"] != "Document" => {
                // Only intercept Space data requests to handle authentication challenges.
                let _ = browser.send("", "Fetch.continueRequest", serde_json::json!({"requestId":params["requestId"]}));
            }
            "Fetch.requestPaused" => self.paused(params),
            "Fetch.authRequired" if self.profile.extensions() => {
                // Bind the prompt to the actual server and main frame. Never let an embedded
                // third party, proxy or cross-origin data request solicit a password.
                let auth = &params["authChallenge"];
                if auth["source"] == "Server"
                    && auth["scheme"] == "basic"
                    && let Some(request) = params["requestId"].as_str()
                    && let Some(url) = params["request"]["url"].as_str().and_then(policy::http)
                    && let Some(origin) = auth["origin"].as_str().and_then(policy::http)
                    && origin.origin() == url.origin()
                    && let Some(page) = self.pages.values().find(|p| !p.popup && p.target == params["frameId"])
                    && (params["resourceType"] == "Document"
                        || policy::http(&page.url).is_some_and(|u| u.origin() == url.origin()))
                {
                    page.emit(Event::Question(Question::Basic(Basic {
                        origin: url.origin().ascii_serialization(),
                        request: request.to_owned(),
                        serial: self.serial,
                    })));
                    return;
                }
                let _ = browser.send(
                    "",
                    "Fetch.continueWithAuth",
                    serde_json::json!({"requestId":params["requestId"], "authChallengeResponse":{"response":"CancelAuth"}}),
                );
            }
            "Target.targetCreated" | "Target.targetInfoChanged" => {
                let info = &params["targetInfo"];
                let Some(target) = info["targetId"].as_str() else { return };
                if let Some(page) = self.pages.values_mut().find(|p| p.target == target) {
                    page.title(info);
                    return;
                }
                if self.profile.extensions() {
                    if method == "Target.targetCreated"
                        && info["type"] == "page"
                        && let Some(opener) = self.pages.values_mut().find(|p| p.target == info["openerId"] && !p.popup)
                        && let Some(url) = opener.window.take()
                    {
                        if info["canAccessOpener"] == true {
                            // Keep the original browsing context. Reopening the URL loses
                            // window.opener, named windows, POST bodies and postMessage.
                            let id = self.out.key();
                            let mut child = opener.child(id, target, &info["openerFrameId"]);
                            if child.attach_window(browser, target, self.dark).is_ok() {
                                opener.emit(Event::Window(id));
                                self.pages.insert(id, child);
                            } else {
                                browser.close(target);
                            }
                            return;
                        }
                        opener.external(&url);
                    }
                    self.stray(info, method == "Target.targetCreated");
                } else if method == "Target.targetCreated" && info["type"] == "page" {
                    browser.close(target);
                }
            }
            "Target.targetCrashed" | "Target.targetDestroyed" => {
                let target = params["targetId"].as_str().unwrap_or_default();
                self.extensions.destroyed(target);
                if let Some(page) = self.pages.values().find(|p| p.target == target) {
                    if page.popup || (page.owner.is_some() && method == "Target.targetDestroyed") {
                        let id = page.id;
                        self.close_popup(id);
                    } else if let Some(page) = self.pages.values_mut().find(|p| p.target == target) {
                        page.failed();
                    }
                }
            }
            _ => {
                if method == "Page.windowOpen"
                    && let Some(url) = params["url"].as_str()
                {
                    self.extensions.window_open(url);
                    // A popup has no tab strip of its own. Its links open Space tabs.
                    if params["userGesture"] == true
                        && self.pages.values().any(|p| p.popup && p.session == packet["sessionId"])
                    {
                        if let Some(url) = policy::external(url) {
                            self.out.extension(self.space(), ExtensionEvent::Open(url));
                        }
                        return;
                    }
                }
                if let Some(session) = packet["sessionId"].as_str()
                    && let Some(page) =
                        self.pages.values_mut().find(|p| p.session == session || p.frame_sessions.contains(session))
                    && let Err(error) = page.packet(browser, &self.profile, packet)
                {
                    self.out.send(page.id, Event::Error(error.into()));
                }
            }
        }
    }

    // Only pages that expire() can serve, so a timer never fires without effect.
    fn deadline(&self) -> Option<Instant> {
        let pages = self.pages.values().filter(|_| self.browser.is_some());
        let setup =
            self.browser.as_ref().and_then(|b| b.surface.as_ref()).and_then(crate::guest_surface::Session::deadline);
        let gpu =
            self.browser.as_ref().and_then(Browser::gpu_deadline).filter(|_| self.pages.values().any(Page::streaming));
        pages.filter_map(Page::deadline).chain(self.extensions.deadline()).chain(setup).chain(gpu).min()
    }

    fn expire(&mut self) {
        if self
            .browser
            .as_ref()
            .and_then(|b| b.surface.as_ref())
            .and_then(crate::guest_surface::Session::deadline)
            .is_some_and(|t| t <= Instant::now())
        {
            self.fallback("4s timeout waiting for first direct guest buffer");
            return;
        }
        self.extension_timers();
        let Some(browser) = &mut self.browser else { return };
        if self.pages.values().any(Page::streaming) {
            browser.check_gpu();
        }
        for page in self.pages.values_mut() {
            if let Err(error) = page.expire(browser) {
                self.out.send(page.id, Event::Error(error.into()));
            }
        }
    }
}

#[cfg(test)]
#[path = "engine/tests.rs"]
mod tests;
