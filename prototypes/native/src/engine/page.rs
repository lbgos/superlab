use super::{Browser, Command, Event, Id, Output, Profile, Result, Viewport, policy};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use url::Url;

#[path = "dialogs.rs"]
pub(crate) mod dialogs;
#[path = "session.rs"]
mod session;

const LOAD: &str = "The page could not be loaded.";
const SESSION: &str = "Cannot verify the app session.";
const RENDER: &str = "Cannot render the browser frame.";
// One isolated world per document serves session checks and the clipboard. Chromium returns
// the same context for the same name, so a cached id only changes with the document.
pub(super) const WORLD: &str = "superlab";
const CLIPBOARD: usize = 4 << 20;
// A resized page that has not painted by then gets a new subscription, in case Chromium
// stopped reporting its damage. A subscription always starts with a frame. A large page on a
// busy machine takes most of this time to paint, and each subscription costs it one more frame.
const REPAINT: Duration = Duration::from_millis(500);
// A page that still has not painted is busy or stuck. The newest size is applied anyway.
const STUCK: Duration = Duration::from_secs(2);

/// The page lays out one size at a time and the next one waits for its frame. Sizes requested
/// meanwhile collapse into the newest, so a dragged window edge is followed at the pace the page
/// paints, however slow that is.
struct Resizing {
    since: Instant,
    resubscribed: bool,
    next: Option<Viewport>,
}

impl Resizing {
    fn deadline(&self) -> Instant {
        self.since + if self.resubscribed { STUCK } else { REPAINT }
    }
}

// The deepest focused element, through open shadow roots and same-origin frames,
// must accept typed text. Otherwise Blink would still deliver a textInput event.
const EDITABLE: &str = r#"(() => {
    if (!document.hasFocus()) return false;
    let e = document.activeElement;
    for (;;) {
        if (!e) return false;
        if (e.shadowRoot && e.shadowRoot.activeElement) { e = e.shadowRoot.activeElement; continue; }
        if (e.tagName === 'IFRAME' || e.tagName === 'FRAME') {
            let d = null;
            try { d = e.contentDocument; } catch {}
            if (!d) return false;
            e = d.activeElement;
            continue;
        }
        break;
    }
    // Remember the exact editor without retaining detached elements between requests.
    globalThis.superlabPasteTarget = new WeakRef(e);
    if (e.isContentEditable) return true;
    if (e.tagName === 'TEXTAREA') return !e.readOnly && !e.disabled;
    return e.tagName === 'INPUT' && !e.readOnly && !e.disabled
        && ['text', 'search', 'url', 'tel', 'email', 'password', 'number'].includes(e.type);
})()"#;

// The deepest focused element, as EDITABLE finds it, kept for a dictation that ends later.
const MARK: &str = r#"((id) => {
    let e = document.hasFocus() ? document.activeElement : null;
    while (e) {
        if (e.shadowRoot && e.shadowRoot.activeElement) { e = e.shadowRoot.activeElement; continue; }
        if (e.tagName !== 'IFRAME' && e.tagName !== 'FRAME') break;
        let d = null;
        try { d = e.contentDocument; } catch {}
        e = d && d.activeElement;
    }
    globalThis.superlabDictation = null;
    if (!e || e.matches('input[type=password]')) return null;
    if (!e.isContentEditable && !e.matches('input,textarea')) return 'page';
    globalThis.superlabDictation = { id, element: new WeakRef(e), document: new WeakRef(e.ownerDocument) };
    return 'editor';
})"#;

// Whether the marked element still has focus in the same document and takes text: 'lines' for
// a text area or rich editor, 'line' for a one-line field, otherwise false. Never a password.
const DICTATE: &str = r#"((id) => {
    const m = globalThis.superlabDictation;
    const marked = m && m.id === id && m.element && m.element.deref();
    if (!marked || !document.hasFocus() || !marked.isConnected || marked.ownerDocument !== m.document.deref()) return false;
    let e = document.activeElement;
    while (e) {
        if (e.shadowRoot && e.shadowRoot.activeElement) { e = e.shadowRoot.activeElement; continue; }
        if (e.tagName !== 'IFRAME' && e.tagName !== 'FRAME') break;
        let d = null;
        try { d = e.contentDocument; } catch {}
        e = d && d.activeElement;
    }
    if (e !== marked) return false;
    const last = s => Array.from(s.slice(-2)).pop() || '';
    if (e.isContentEditable) {
        const sel = e.ownerDocument.getSelection();
        if (!sel || !sel.rangeCount) return ['lines', ''];
        const range = e.ownerDocument.createRange();
        range.selectNodeContents(e);
        const at = sel.getRangeAt(0);
        try { range.setEnd(at.startContainer, at.startOffset); } catch { return ['lines', '']; }
        return ['lines', last(range.toString())];
    }
    let before = '';
    try { before = last(e.value.slice(0, e.selectionStart)); } catch {}
    if (e.tagName === 'TEXTAREA') return !e.readOnly && !e.disabled && ['lines', before];
    return e.tagName === 'INPUT' && !e.readOnly && !e.disabled
        && ['text', 'search', 'url', 'tel', 'email', 'number'].includes(e.type) && ['line', before];
})"#;

// Runs in an isolated world after page listeners on the target and document, so a
// page's own copy handler decides the text. Password fields never leave the page.
const ARM: &str = r#"(() => {
    const s = globalThis.superlabCopy ??= (() => {
        const s = { text: null };
        const take = e => {
            let a = document.activeElement;
            while (a && a.shadowRoot && a.shadowRoot.activeElement) a = a.shadowRoot.activeElement;
            if (a && a.tagName === 'INPUT' && a.type === 'password') return s.text = '';
            if (e.defaultPrevented) return s.text = e.clipboardData ? e.clipboardData.getData('text/plain') : '';
            let t = '';
            if (a && (a.tagName === 'INPUT' || a.tagName === 'TEXTAREA')) {
                try { t = a.value.slice(a.selectionStart, a.selectionEnd); } catch {}
            }
            s.text = t || String(getSelection());
        };
        addEventListener('copy', take);
        addEventListener('cut', take);
        return s;
    })();
    s.text = null;
})()"#;

enum Clip {
    PasteWorld(String),
    Paste(String),
    MarkWorld(u64),
    Marked(u64),
    DictateWorld(u64, String),
    Dictate(String),
    PngWorld(Vec<u8>),
    Png(Vec<u8>),
    CopyWorld(bool),
    CopyArm(bool, u64),
    CopyKey(u64),
    CopyRead,
    Drop,
}

pub(super) struct Page {
    pub id: Id,
    out: Output,
    pub url: String,
    pub target: String,
    pub session: String,
    pub subframes: HashSet<String>,
    /// Linked environments that issued this Code document an RPC ticket.
    pub(super) asset_origins: HashSet<url::Origin>,
    dialogs: dialogs::Dialogs,
    pub(super) drain: Option<dialogs::Drain>,
    pub frame_sessions: HashSet<String>,
    pub pairing: bool,
    /// An extension action popup, sized by its content and owned by a tab.
    pub popup: bool,
    pub owner: Option<Id>,
    /// User-initiated Page.windowOpen awaiting Target.targetCreated.
    pub window: Option<String>,
    title: String,
    pub(super) preloading: bool,
    pub(super) verifier: bool,
    session_pinned: bool,
    preload_script: Option<String>,
    preload_check: Option<u64>,
    capture_at: Option<Instant>,
    visible: bool,
    focused: bool,
    pub(super) document_blurred: bool,
    loading: bool,
    committed: bool,
    initial_loader: Option<String>,
    history: [Option<i64>; 2],
    viewport: Viewport,
    pub(super) pointer: super::input::Pointer,
    navigation: Option<u64>,
    check: Option<u64>,
    clip: Option<(u64, Clip)>,
    world: Option<u64>,
    check_world: Option<u64>,
    palette: Option<super::t3_theme::Palette>,
    theme_world: Option<u64>,
    // Input after a paste or copy waits for it, so the page sees the user's order.
    held: Vec<Command>,
    // A popup's current pixels, requested when its stream starts.
    capture: Option<u64>,
    // Scheme, host and port of the committed document.
    site: Option<String>,
    // Counts the documents whose frames no longer belong on screen.
    document: Arc<AtomicU64>,
    resizing: Option<Resizing>,
}

impl Page {
    pub(super) fn new(id: Id, out: Output, url: String, viewport: Viewport) -> Self {
        Self {
            id,
            out,
            url,
            target: String::new(),
            session: String::new(),
            subframes: HashSet::new(),
            asset_origins: HashSet::new(),
            dialogs: dialogs::Dialogs::default(),
            drain: None,
            frame_sessions: HashSet::new(),
            pairing: false,
            popup: false,
            owner: None,
            window: None,
            title: String::new(),
            preloading: false,
            verifier: false,
            session_pinned: false,
            preload_script: None,
            preload_check: None,
            capture_at: None,
            visible: true,
            focused: false,
            document_blurred: false,
            loading: true,
            committed: false,
            initial_loader: None,
            history: [None; 2],
            viewport,
            pointer: Default::default(),
            navigation: None,
            check: None,
            clip: None,
            world: None,
            check_world: None,
            palette: None,
            theme_world: None,
            held: Vec::new(),
            capture: None,
            site: None,
            document: Arc::default(),
            resizing: None,
        }
    }

    pub(super) fn popup(id: Id, out: Output, owner: Id, scale: f64) -> Self {
        let mut page = Self::new(id, out, String::new(), Viewport { width: 1, height: 1, scale });
        page.popup = true;
        page.owner = Some(owner);
        page.committed = true;
        page
    }

    pub(super) fn child(&self, id: Id, target: &str, opener: &Value) -> Self {
        let mut page = Self::new(id, self.out.clone(), String::new(), self.viewport);
        page.owner = Some(self.id);
        page.dialogs.inherit(target, &self.dialogs, opener.as_str().unwrap_or(&self.target));
        page.visible = false;
        page
    }

    pub(super) fn attach_window(&mut self, browser: &mut Browser, target: &str, dark: bool) -> Result<()> {
        self.target = target.to_owned();
        // Navigation is already in progress and Fetch is waiting for this actor.
        // Renderer calls must not block the actor before it releases the request.
        self.attach_existing(browser)?;
        self.prepare_space_frame(browser, &self.session)?;
        self.initial_loader = Some(String::new());
        browser.send(&self.session, "Page.setLifecycleEventsEnabled", json!({"enabled":true}))?;
        browser.send(&self.session, "Network.setBypassServiceWorker", json!({"bypass":true}))?;
        browser.send(&self.session, "Page.setInterceptFileChooserDialog", json!({"enabled":true,"cancel":true}))?;
        self.set_dark(browser, dark, true)?;
        self.resize(browser, self.viewport)
    }

    // Track security origins in each renderer before its first commit.
    fn prepare_space_frame(&self, browser: &mut Browser, session: &str) -> Result<()> {
        browser.send(
            session,
            "Target.setAutoAttach",
            // Chromium also pauses dedicated workers when waiting for frames,
            // even if the filter would hide their attachment notification.
            json!({"autoAttach":true,"waitForDebuggerOnStart":true,"flatten":true,
                "filter":[{"type":"iframe"},{"type":"worker"}]}),
        )?;
        if session == self.session && !self.popup {
            browser.send(
                session,
                "Page.addScriptToEvaluateOnNewDocument",
                json!({"source":include_str!("sidebar.js"), "worldName":WORLD, "runImmediately":true}),
            )?;
        }
        // Only the main Wayland surface includes Chrome's own authenticator sheet.
        // A screencast (including a window.open child) only contains the web page.
        if self.owner.is_some() || browser.surface.is_none() {
            browser.send(
                session,
                "Page.addScriptToEvaluateOnNewDocument",
                json!({"source":include_str!("passkeys.js")}),
            )?;
        }
        Ok(())
    }

    fn attach_existing(&mut self, browser: &mut Browser) -> Result<()> {
        let attached = browser.call("", "Target.attachToTarget", json!({"targetId":self.target,"flatten":true}))?;
        self.session = attached["sessionId"].as_str().ok_or(LOAD)?.to_owned();
        browser.send(&self.session, "Page.enable", json!({}))?;
        self.observe_cursor(browser)
    }

    pub(super) fn scale(&self) -> f64 {
        self.viewport.scale
    }

    /// Streams an extension popup Chromium opened for this page's tab.
    pub(super) fn attach_popup(&mut self, browser: &mut Browser, target: &str) -> Result<()> {
        self.target = target.to_owned();
        self.attach_existing(browser)?;
        // Width and height 0 keep Chromium's popup autosizing. Only the density changes.
        browser.send(
            &self.session,
            "Emulation.setDeviceMetricsOverride",
            json!({"width":0,"height":0,"deviceScaleFactor":self.viewport.scale,"mobile":false}),
        )?;
        browser.send(&self.session, "Emulation.setFocusEmulationEnabled", json!({"enabled":true}))?;
        browser.send(&self.session, "Page.setInterceptFileChooserDialog", json!({"enabled":true,"cancel":true}))?;
        self.stream_with_capture(browser)
    }

    /// The screencast only reports damage. A popup or a page behind a dialog
    /// may already have painted, so capture the first frame explicitly.
    fn stream_with_capture(&mut self, browser: &mut Browser) -> Result<()> {
        browser.send(&self.session, "Page.startScreencast", json!({"format":"png"}))?;
        self.capture = Some(browser.send(&self.session, "Page.captureScreenshot", json!({"format":"png"}))?);
        Ok(())
    }

    pub(super) fn emit(&self, event: Event) {
        self.out.send(self.id, event);
    }

    fn state(&self) {
        self.emit(Event::State {
            url: self.url.clone(),
            title: self.title.clone(),
            loading: self.loading,
            back: self.history[0].is_some(),
            forward: self.history[1].is_some(),
        });
    }

    pub(super) fn title(&mut self, info: &Value) {
        let Some(url) = info["url"].as_str().and_then(policy::page) else { return };
        if !self.committed || policy::pair(&url) || policy::display(url) != self.url {
            return;
        }
        let title = policy::title(info["title"].as_str().unwrap_or_default());
        if self.title != title {
            self.title = title;
            self.state();
        }
    }

    pub(super) fn external(&self, url: &str) {
        if let Some(address) = policy::external(url) {
            self.emit(Event::Open(address));
        }
    }

    /// Frames Chromium already sent stop here. Call before the event that retires them.
    fn retire_frames(&mut self) {
        self.site = None;
        self.document.fetch_add(1, Ordering::AcqRel);
    }

    pub(super) fn signout(&mut self) {
        self.asset_origins.clear();
        self.cancel_clipboard();
        self.check = None;
        self.theme_world = None;
        self.retire_frames();
        self.emit(Event::SignedOut);
    }

    pub(super) fn failed(&mut self) {
        if !self.session.is_empty() {
            self.session.clear();
            self.resizing = None;
            self.retire_frames();
            self.emit(Event::Error("The browser exited. Restart the page.".into()));
        }
    }

    /// Apps author their own palettes, so `auto` darkening applies only to Space pages.
    pub(super) fn set_dark(&self, browser: &mut Browser, dark: bool, auto: bool) -> Result<()> {
        let scheme = if dark { "dark" } else { "light" };
        browser.send(
            &self.session,
            "Emulation.setEmulatedMedia",
            json!({"features":[{"name":"prefers-color-scheme","value":scheme}]}),
        )?;
        if auto {
            // Blink respects authored color-scheme and handles plain pages, including
            // their default text and canvas, together. Older engines may ignore this.
            browser.send(&self.session, "Emulation.setAutoDarkModeOverride", json!({"enabled":dark}))?;
        }
        Ok(())
    }

    pub(super) fn start(
        &mut self,
        browser: &mut Browser,
        address: Url,
        app: bool,
        dark: bool,
        auto: bool,
    ) -> Result<()> {
        if !self.verifier
            && let Some(surface) = &browser.surface
        {
            surface.visible(self.id, false);
            if !app && self.session.is_empty() {
                self.visible = false;
            }
        }
        self.session.clear();
        self.preload_check = None;
        self.capture = None;
        self.capture_at = None;
        if self.verifier {
            self.visible = false;
        }
        if self.preloading {
            self.visible = false;
            // A page that never finishes loading must not run in the background indefinitely.
            self.capture_at = Some(Instant::now() + Duration::from_secs(4));
        }
        self.stopped(browser);
        self.subframes.clear();
        self.asset_origins.clear();
        self.frame_sessions.clear();
        self.dialogs = Default::default();
        self.document_blurred = false;
        self.history = [None; 2];
        self.check = None;
        self.clip = None;
        self.held.clear();
        self.world = None;
        self.check_world = None;
        self.theme_world = None;
        self.pointer = Default::default();
        self.resizing = None;
        // A new target starts from nothing, whatever origin the old one showed.
        self.retire_frames();
        self.emit(Event::Document { same_origin: false });
        // Hidden targets share the profile's cookies but do not belong to a
        // browser window, so pairing links stay out of history and tab restore.
        self.pairing = policy::pair(&address) && (address.query().is_some() || address.fragment().is_some());
        // Chromium refuses a hidden target until another target has existed in this browser.
        if self.pairing {
            let blank = browser.call("", "Target.createTarget", json!({"url":"about:blank","background":true}))?;
            browser.close(blank["targetId"].as_str().ok_or(LOAD)?);
        }
        let hidden = self.verifier || self.pairing;
        let mut options = json!({
            "url":"about:blank",
            "background":hidden || (!self.visible && (!app || browser.surface.is_none())),
            "hidden":hidden
        });
        if !app {
            // One top level per Space tab gives each pane a real viewport.
            // Chromium rejects even the presence of newWindow on hidden targets.
            options["newWindow"] = json!(true);
        }
        let target = browser.call("", "Target.createTarget", options)?;
        self.target = target["targetId"].as_str().ok_or(LOAD)?.to_owned();
        // Older Chromium builds may ignore an unknown createTarget option.
        if self.pairing && browser.call("", "Browser.getWindowForTarget", json!({"targetId":self.target})).is_ok() {
            return Err(policy::DENIED);
        }
        let attached = browser.call("", "Target.attachToTarget", json!({"targetId":self.target,"flatten":true}))?;
        self.session = attached["sessionId"].as_str().ok_or(LOAD)?.to_owned();
        browser.call(&self.session, "Page.enable", json!({}))?;
        if !app && let Some(surface) = &browser.surface {
            let (marker, bound) = surface.reserve(self.id).ok_or(RENDER)?;
            let expression = format!("document.title='{marker}'");
            browser.call(&self.session, "Runtime.evaluate", json!({"expression":expression}))?;
            bound.recv_timeout(Duration::from_secs(3)).map_err(|_| "Browser window did not bind")?;
        }
        self.observe_cursor(browser)?;
        // A screencast subscribed on about:blank can deliver a white frame
        // even after the first navigation commits. Wait for the new surface.
        // Direct Browser needs its Wayland window mapped and sized before
        // the first paint. An occluded window can stall that very paint,
        // leaving early pointer events targeting the startup window.
        self.initial_loader = (!self.pairing && !self.verifier && (app || browser.surface.is_none())).then(String::new);
        if self.initial_loader.is_some() {
            browser.call(&self.session, "Page.setLifecycleEventsEnabled", json!({"enabled":true}))?;
        }
        if self.preloading {
            let script = browser.call(
                &self.session,
                "Page.addScriptToEvaluateOnNewDocument",
                json!({"source":include_str!("preload.js")}),
            )?;
            self.preload_script = Some(script["identifier"].as_str().ok_or(LOAD)?.to_owned());
        }
        if !app {
            self.prepare_space_frame(browser, &self.session)?;
        }
        if app && !self.pairing {
            if !self.verifier {
                // Chromium reports failed WebSocket connections here without
                // subscribing to the traffic on the socket.
                browser.send(&self.session, "Log.enable", json!({}))?;
            }
            // Hash changes and history.pushState do not pass through Fetch.
            // Stop them before Chromium writes a credential to the durable tab.
            browser.call(
                &self.session,
                "Page.addScriptToEvaluateOnNewDocument",
                json!({"worldName":"superlab-navigation", "source":r#"
                    navigation.addEventListener('navigate', event => {
                        if (!event.cancelable) return;
                        const url = new URL(event.destination.url);
                        if (!url.search && !url.hash) return;
                        let path;
                        try { path = decodeURIComponent(url.pathname); } catch { return; }
                        if (/^[/\\]*pair[/\\]*$/i.test(path)) event.preventDefault();
                    });
                "#}),
            )?;
        }
        browser.call(&self.session, "Network.setBypassServiceWorker", json!({"bypass":true}))?;
        browser.call(&self.session, "Page.setInterceptFileChooserDialog", json!({"enabled":true,"cancel":true}))?;
        self.set_dark(browser, dark, auto)?;
        self.resize(browser, self.viewport)?;
        if self.visible {
            self.stream(browser)?;
            if self.focused && app && browser.surface.is_none() {
                browser.send(&self.session, "Emulation.setFocusEmulationEnabled", json!({"enabled":true}))?;
            }
        }
        self.navigate(browser, address)
    }

    pub(super) fn navigate(&mut self, browser: &mut Browser, address: Url) -> Result<()> {
        self.cancel_clipboard();
        self.url = policy::display(address.clone());
        self.title.clear();
        self.loading = true;
        self.committed = false;
        self.check = None;
        self.state();
        self.navigation = Some(browser.send(&self.session, "Page.navigate", json!({"url":address.as_str()}))?);
        Ok(())
    }

    fn resize(&mut self, browser: &mut Browser, viewport: Viewport) -> Result<()> {
        let scale = viewport.scale;
        if !(0.5..=8.0).contains(&scale)
            || viewport.width == 0
            || viewport.height == 0
            || viewport.width.saturating_mul(viewport.height) > 12_000_000
        {
            return Err(RENDER);
        }
        self.viewport = viewport;
        if self.verifier && browser.surface.is_some() {
            return Ok(());
        }
        if !self.verifier
            && self.owner.is_none()
            && !self.pairing
            && let Some(surface) = &browser.surface
        {
            if self.visible || self.preloading {
                surface.resize(self.id, viewport.width, viewport.height, scale);
            }
            return Ok(());
        }
        let css = |pixels| (f64::from(pixels) / scale).round().max(1.0) as u32;
        // The page lays out in CSS pixels. Keep the compositor and CDP pointer
        // coordinates in physical pixels, including fractional desktop scaling.
        browser.send(
            &self.session,
            "Emulation.setDeviceMetricsOverride",
            json!({"width":css(viewport.width), "height":css(viewport.height), "mobile":false,
                "deviceScaleFactor":scale, "scale":scale, "dontSetVisibleSize":true}),
        )?;
        browser.send(
            &self.session,
            "Emulation.setVisibleSize",
            json!({"width":viewport.width,"height":viewport.height}),
        )?;
        Ok(())
    }

    fn reactivate(&self, browser: &mut Browser) -> Result<()> {
        // Unfreezing leaves the WebContents hidden. A real tab
        // activation restores it even when keyboard focus leaves.
        if browser.surface.is_some() {
            let blank = browser.call("", "Target.createTarget", json!({"url":"about:blank"}))?;
            browser.send(&self.session, "Page.bringToFront", json!({}))?;
            browser.close(blank["targetId"].as_str().ok_or(LOAD)?);
        }
        Ok(())
    }

    fn stream(&self, browser: &mut Browser) -> Result<()> {
        if self.pairing {
            return Ok(());
        }
        if self.drain.is_none() {
            browser.send(&self.session, "Page.bringToFront", json!({}))?;
        }
        if self.initial_loader.is_some() {
            return Ok(());
        }
        if self.owner.is_none() && browser.surface.is_some() {
            // A recreated target can restore the previous profile's normal
            // window even with --start-fullscreen. The private xdg window
            // represents exactly the page, with no browser tab strip.
            let window = browser.call("", "Browser.getWindowForTarget", json!({"targetId":self.target}))?;
            trace!("Code window state {}", window["bounds"]["windowState"]);
            if window["bounds"]["windowState"] != "fullscreen" {
                browser.call(
                    "",
                    "Browser.setWindowBounds",
                    json!({
                        "windowId":window["windowId"],"bounds":{"windowState":"fullscreen"}
                    }),
                )?;
            }
            let surface = browser.surface.as_ref().unwrap();
            surface.resize(self.id, self.viewport.width, self.viewport.height, self.viewport.scale);
            surface.visible(self.id, !self.dialogs.casting);
            return Ok(());
        }
        // The compositor pushes damage, and one frame when the subscription starts.
        // No polling or screenshot timer.
        browser.send(&self.session, "Page.startScreencast", json!({"format":"png"}))?;
        Ok(())
    }

    pub(super) fn streaming(&self) -> bool {
        self.visible && !self.pairing && !self.session.is_empty() && self.initial_loader.is_none()
    }

    /// The stream follows the page's size. Only a page that can paint is waited for.
    fn apply(&mut self, browser: &mut Browser, viewport: Viewport) -> Result<()> {
        self.resizing = None;
        if self.preloading && self.capture_at.is_none() {
            self.preload_check = None;
            self.capture = None;
            browser.send(&self.session, "Page.setWebLifecycleState", json!({"state":"active"}))?;
            self.capture_at = Some(Instant::now() + Duration::from_millis(200));
        }
        self.resize(browser, viewport)?;
        if self.streaming() && (browser.surface.is_none() || self.owner.is_some()) {
            self.resizing = Some(Resizing { since: Instant::now(), resubscribed: false, next: None });
        }
        Ok(())
    }

    /// When a resize or pointer input that waits for Chromium needs `expire`.
    pub(super) fn deadline(&self) -> Option<Instant> {
        if self.session.is_empty() {
            return None;
        }
        self.resizing
            .as_ref()
            .map(Resizing::deadline)
            .into_iter()
            .chain(self.pointer.deadline())
            .chain(self.capture_at)
            .chain(self.dialogs.input_at)
            .min()
    }

    pub(super) fn expire(&mut self, browser: &mut Browser) -> Result<()> {
        if self.session.is_empty() {
            return Ok(());
        }
        if self.dialogs.input_at.is_some_and(|at| Instant::now() >= at) {
            self.flush_dialog_input(browser)?;
        }
        self.expire_input(browser)?;
        if self.capture_at.is_some_and(|at| Instant::now() >= at) {
            self.capture_at = None;
            // Missing or broken socket guards must never produce a cached frame.
            self.preload_check = Some(browser.send(
                &self.session,
                "Runtime.evaluate",
                json!({"expression":"window.__superlabActivateCode?.(false)","silent":true}),
            )?);
        }
        let Some(resizing) = self.resizing.as_mut().filter(|resizing| resizing.deadline() <= Instant::now()) else {
            return Ok(());
        };
        if !resizing.resubscribed {
            resizing.resubscribed = true;
            trace!("stream {} resubscribed", self.id);
            browser.send(&self.session, "Page.stopScreencast", json!({}))?;
            return self.stream(browser);
        }
        trace!("stream {} stuck", self.id);
        match self.resizing.take().and_then(|resizing| resizing.next) {
            Some(next) => self.apply(browser, next),
            None => Ok(()),
        }
    }

    fn frame(&mut self, browser: &mut Browser, data: String) -> Result<()> {
        if !self.visible && !self.preloading {
            return Ok(());
        }
        let scale = self.viewport.scale;
        // While a page changes size Chromium also sends its previous surface, scaled to fit the
        // new one. The host keeps the last true frame meanwhile. Popups size themselves.
        if !self.popup
            && let Some(size) = super::frames::size(&data)
        {
            // A native Wayland screenshot includes the last padding column or
            // row that Chromium crops with wp_viewport at fractional scales.
            if size != (self.viewport.width, self.viewport.height)
                && !((self.preloading || self.dialogs.casting)
                    && browser.surface.is_some()
                    && size.0.abs_diff(self.viewport.width) <= 1
                    && size.1.abs_diff(self.viewport.height) <= 1)
            {
                return Ok(());
            }
            if let Some(Resizing { next: Some(next), .. }) = self.resizing.take() {
                self.apply(browser, next)?;
            }
        }
        let job = super::frames::Job {
            data,
            scale,
            document: self.document.load(Ordering::Acquire),
            current: self.document.clone(),
        };
        self.out.frames.push(self.id, job);
        Ok(())
    }

    fn history(&mut self, browser: &mut Browser, profile: &Profile) -> Result<()> {
        if self.pairing {
            return Ok(());
        }
        let history = browser.call(&self.session, "Page.getNavigationHistory", json!({}))?;
        let index = history["currentIndex"].as_i64().ok_or(LOAD)?;
        let current = &history["entries"][index as usize];
        if let Some(url) = current["url"].as_str().and_then(policy::page)
            && !policy::pair(&url)
            && profile.allows(&url, true)
        {
            // An already navigating window can commit before Page.enable takes effect.
            // Its history still identifies the document that finished loading.
            if self.owner.is_some() && !self.popup && !self.committed && self.initial_loader.is_some() {
                self.committed = true;
                self.site = Some(policy::site(&url));
                self.url = policy::display(url.clone());
                self.emit(Event::Document { same_origin: false });
            }
            if policy::display(url) == self.url {
                self.title = policy::title(current["title"].as_str().unwrap_or_default());
            }
        }
        let neighbor = |mut i: i64| {
            let step = i - index;
            while history["entries"][usize::try_from(i).ok()?]["url"] == dialogs::TRANSITION {
                i += step;
            }
            let item = &history["entries"][usize::try_from(i).ok()?];
            let url = policy::page(item["url"].as_str()?)?;
            (profile.allows(&url, true) && !policy::pair(&url)).then(|| item["id"].as_i64()).flatten()
        };
        self.history = [neighbor(index - 1), neighbor(index + 1)];
        Ok(())
    }

    // A focus change can arrive while the isolated world is still being created.
    // Let its reply release other input in order, but discard the clipboard payload.
    fn cancel_clipboard(&mut self) {
        if let Some((_, step)) = &mut self.clip {
            // A dictation is always answered, even when focus or the document leaves first.
            let dictating = matches!(step, Clip::DictateWorld(..) | Clip::Dictate(_));
            *step = Clip::Drop;
            let before = self.held.len();
            self.held.retain(|cmd| !matches!(cmd, Command::Dictate(..)));
            for _ in 0..before - self.held.len() + usize::from(dictating) {
                self.emit(Event::Dictated(false));
            }
            self.held.retain(|cmd| {
                !matches!(cmd, Command::Paste(_) | Command::PastePng(_) | Command::Copy { .. } | Command::Mark(_))
            });
        }
    }

    pub(super) fn command(&mut self, browser: &mut Browser, profile: &Profile, cmd: Command) -> Result<()> {
        if matches!(
            cmd,
            Command::Focus(false)
                | Command::Visible(false)
                | Command::Navigate(_)
                | Command::Back
                | Command::Forward
                | Command::Reload
        ) {
            self.flush_dialog_input(browser)?;
            self.cancel_clipboard();
        }
        if self.clip.is_some()
            && !matches!(cmd, Command::CheckSession | Command::Answer { .. } | Command::LeaveQuestion(_))
        {
            // Only the newest held move matters.
            if matches!(cmd, Command::Move { .. }) && matches!(self.held.last(), Some(Command::Move { .. })) {
                self.held.pop();
            }
            self.held.push(cmd);
            return Ok(());
        }
        let session = &self.session;
        let clipboard = self.visible && self.focused && self.committed && !self.pairing;
        match cmd {
            Command::ReadScroll { url, until, reply } => {
                if profile.extensions()
                    && self.committed
                    && !self.loading
                    && self.url == url
                    && let Some(wait) = until.checked_duration_since(Instant::now())
                    && let Ok(metrics) = browser.call_within(session, "Page.getLayoutMetrics", json!({}), wait)
                {
                    let viewport = &metrics["cssVisualViewport"];
                    if let (Some(x), Some(y)) = (viewport["pageX"].as_f64(), viewport["pageY"].as_f64()) {
                        let _ = reply.send([x.round() as i32, y.round() as i32]);
                    }
                }
            }
            Command::RestoreScroll(url, [x, y]) => {
                // Never run in the site's world. Only numeric offsets reach the script.
                if profile.extensions()
                    && self.committed
                    && !self.loading
                    && self.url == url
                    && let Ok(world) = browser.call_within(
                        session,
                        "Page.createIsolatedWorld",
                        json!({"frameId":self.target, "worldName":WORLD}),
                        Duration::from_millis(100),
                    )
                    && let Some(context) = world["executionContextId"].as_u64()
                {
                    let _ = self.evaluate(
                        browser,
                        context,
                        &format!("window.scrollTo({{left:{x},top:{y},behavior:'instant'}})"),
                    );
                }
            }
            Command::LeaveQuestion(_) => {}
            Command::Answer { token, text, silence } => self.answer_dialog(browser, token, text, silence)?,
            Command::Navigate(_) => {}
            Command::Paste(text) => {
                if clipboard && !text.is_empty() && text.len() <= CLIPBOARD {
                    self.begin(browser, Clip::PasteWorld(text))?;
                }
            }
            #[cfg(feature = "code-bench")]
            Command::MeasureComposer(insert) => {
                if !crate::shell::bench::live()
                    || !clipboard
                    || profile.origin() != Some(crate::local_t3::LOCAL_T3_ORIGIN)
                {
                    return Ok(());
                }
                // The result is just a boolean. Don't touch drafts, send keys
                // outside the composer, or clear any pre-existing character.
                let check=r#"(()=>{
                    if (location.origin!=='http://127.0.0.1:3773' || !document.hasFocus()) return false;
                    const editor=document.querySelector('[contenteditable=true][aria-label^="Message "]');
                    if(!editor || !editor.getClientRects().length) return false;
                    if (INSERT){
                        if(editor.textContent.length || window.__slMeasuring) return false;
                        editor.focus();
                        if(document.activeElement!==editor) return false;
                        window.__slMeasuring=editor;
                    }else{
                        if(editor!==window.__slMeasuring || document.activeElement!==editor || editor.textContent!=='a') return false;
                        delete window.__slMeasuring;
                    }
                    return true;
                })()"#.replace("INSERT", if insert {"true"} else {"false"});
                let ok = browser.call(session, "Runtime.evaluate", json!({"expression":check,"returnByValue":true}))?;
                if ok["result"]["value"] == true {
                    let (key, code, text) = if insert { ("a", "KeyA", "a") } else { ("Backspace", "Backspace", "") };
                    eprintln!("BENCH key {}", crate::code_timing::now());
                    crate::code_timing::key();
                    for down in [true, false] {
                        self.input(
                            browser,
                            Command::Key {
                                key: key.into(),
                                code: code.into(),
                                text: text.into(),
                                down,
                                repeat: false,
                                modifiers: 0,
                            },
                        )?;
                    }
                }
            }
            Command::Mark(id) => {
                if clipboard {
                    self.begin(browser, Clip::MarkWorld(id))?;
                }
            }
            Command::Dictate(id, text) => {
                if clipboard && !text.is_empty() && text.len() <= CLIPBOARD {
                    self.begin(browser, Clip::DictateWorld(id, text))?;
                } else {
                    self.emit(Event::Dictated(false));
                }
            }
            Command::PastePng(png) => {
                if clipboard && super::paste::valid(&png) {
                    self.begin(browser, Clip::PngWorld(png))?;
                }
            }
            Command::Copy { cut } => {
                if clipboard {
                    // The keyboard path below already returns the text.
                    if let Some(surface) = &browser.surface {
                        surface.cancel_button_copy();
                    }
                    self.begin(browser, Clip::CopyWorld(cut))?;
                }
            }
            Command::T3Palette(palette) => {
                self.palette = Some(palette);
                self.apply_palette(browser, profile);
            }
            Command::CheckSession => {
                if self.check_session(browser, profile).is_err() {
                    self.emit(Event::SessionError);
                }
            }
            Command::Back | Command::Forward => {
                let index = usize::from(matches!(cmd, Command::Forward));
                if let Some(entry) = self.history[index] {
                    browser.send(session, "Page.navigateToHistoryEntry", json!({"entryId":entry}))?;
                }
            }
            Command::Reload => {
                browser.send(session, "Page.reload", json!({}))?;
            }
            Command::Stop => {
                browser.send(session, "Page.stopLoading", json!({}))?;
                self.loading = false;
                self.state();
            }
            Command::Visible(show) => {
                if show && self.preloading {
                    self.preloading = false;
                    self.capture = None;
                    self.capture_at = None;
                    if let Some(id) = self.preload_script.take() {
                        browser.send(
                            &self.session,
                            "Page.removeScriptToEvaluateOnNewDocument",
                            json!({"identifier":id}),
                        )?;
                        self.preload_check = Some(browser.send(
                            &self.session,
                            "Runtime.evaluate",
                            json!({"expression":"window.__superlabActivateCode?.(true)","silent":true}),
                        )?);
                    }
                    browser.send(&self.session, "Page.setWebLifecycleState", json!({"state":"active"}))?;
                    self.reactivate(browser)?;
                }
                if self.visible != show {
                    self.visible = show;
                    if show {
                        self.stream(browser)?;
                    } else {
                        self.release_held(browser)?;
                        self.pointer.hide();
                        self.focused = false;
                        if self.owner.is_none()
                            && let Some(surface) = &browser.surface
                        {
                            surface.focus(self.id, false);
                        } else {
                            browser.send(&self.session, "Page.stopScreencast", json!({}))?;
                        }
                        // A hidden page paints nothing to wait for. Keep it at the newest size.
                        if let Some(Resizing { next: Some(next), .. }) = self.resizing.take() {
                            self.resize(browser, next)?;
                        }
                    }
                }
            }
            Command::Resize(viewport) => match &mut self.resizing {
                Some(resizing) => resizing.next = Some(viewport),
                None => self.apply(browser, viewport)?,
            },
            cmd @ (Command::Move { .. } | Command::Button { .. } | Command::Scroll { .. })
                if self.owner.is_none() && browser.surface.is_some() && self.modal_pointer(&cmd) =>
            {
                self.dialog_input(browser, cmd)?
            }
            Command::Move { x, y, .. } if self.owner.is_none() && browser.surface.is_some() => {
                browser.surface.as_ref().unwrap().pointer(self.id, x, y, None, None)
            }
            Command::Button { x, y, button, down, .. } if self.owner.is_none() && browser.surface.is_some() => {
                let copy = (button == 0 && down && clipboard).then(|| {
                    let out = self.out.clone();
                    let id = self.id;
                    Box::new(move |data| out.send(id, Event::CopyData(data))) as crate::guest_surface::ButtonCopy
                });
                browser.surface.as_ref().unwrap().pointer(self.id, x, y, Some((button, down)), copy)
            }
            Command::Scroll { x, y, dx, dy, .. } if self.owner.is_none() && browser.surface.is_some() => {
                let scale = self.viewport.scale;
                let surface = browser.surface.as_ref().unwrap();
                // A divider may have moved beneath a stationary pointer.
                surface.pointer(self.id, x, y, None, None);
                surface.scroll(dx / scale, dy / scale);
            }
            // CDP dispatches keys to the renderer, bypassing Chromium's own
            // authenticator dialog. Only the private Wayland seat can type there.
            cmd @ (Command::Key { .. } | Command::Text(_))
                if self.document_blurred
                    && self.owner.is_none()
                    && browser.surface.is_some()
                    && profile.extensions()
                    && !self.dialogs.casting =>
            {
                if self.focused && self.visible {
                    let surface = browser.surface.as_ref().unwrap();
                    match cmd {
                        Command::Key { key, down: true, modifiers, .. } if modifiers & 7 == 0 => {
                            surface.dialog_key(&key, modifiers & 8 != 0);
                        }
                        Command::Text(text) if text.is_ascii() => {
                            for ch in text.chars() {
                                surface.dialog_key(ch.encode_utf8(&mut [0; 4]), false);
                            }
                        }
                        _ => {}
                    }
                }
            }
            Command::Focus(focused) => {
                self.focused = focused;
                if self.owner.is_none()
                    && let Some(surface) = &browser.surface
                {
                    surface.focus(self.id, focused);
                    if !focused {
                        self.release_held(browser)?;
                    }
                    return Ok(());
                }
                if !focused {
                    self.release_held(browser)?;
                }
                // The opener can replace the inherited blank document while
                // focus is in flight. Chromium can crash both renderers when
                // focus emulation targets that discarded document. The tab is
                // already brought to front. Apply focus on its first commit.
                if self.owner.is_none() || self.popup || !self.url.is_empty() {
                    browser.send(&self.session, "Emulation.setFocusEmulationEnabled", json!({"enabled":focused}))?;
                }
            }
            cmd @ (Command::Move { .. }
            | Command::Button { .. }
            | Command::Scroll { .. }
            | Command::Key { .. }
            | Command::Text(_)) => self.dialog_input(browser, cmd)?,
            Command::Basic(..) | Command::Close | Command::Restart | Command::Pair(_) => unreachable!(),
        }
        Ok(())
    }

    fn world(&self, browser: &mut Browser) -> Result<u64> {
        browser.send(&self.session, "Page.createIsolatedWorld", json!({"frameId":self.target,"worldName":WORLD}))
    }

    fn begin(&mut self, browser: &mut Browser, step: Clip) -> Result<()> {
        match self.world {
            Some(context) => self.clipboard(browser, step, &json!({"executionContextId":context})),
            None => {
                self.clip = Some((self.world(browser)?, step));
                Ok(())
            }
        }
    }

    fn evaluate(&self, browser: &mut Browser, context: u64, expression: &str) -> Result<u64> {
        browser.send(
            &self.session,
            "Runtime.evaluate",
            json!({"expression":expression,"contextId":context,"returnByValue":true,"silent":true}),
        )
    }

    // Each step answers the previous reply. A newer clipboard command or a navigation drops the rest.
    fn clipboard(&mut self, browser: &mut Browser, step: Clip, result: &Value) -> Result<()> {
        let context = result["executionContextId"].as_u64();
        let value = &result["result"]["value"];
        let next = match step {
            Clip::PasteWorld(text) => {
                let Some(context) = context else { return Ok(()) };
                self.world = Some(context);
                Some((self.evaluate(browser, context, EDITABLE)?, Clip::Paste(text)))
            }
            Clip::Paste(text) => {
                if value == true {
                    browser.send(&self.session, "Input.insertText", json!({"text":text}))?;
                }
                None
            }
            Clip::MarkWorld(id) => {
                let Some(context) = context else { return Ok(()) };
                self.world = Some(context);
                Some((self.evaluate(browser, context, &format!("{MARK}({id})"))?, Clip::Marked(id)))
            }
            Clip::Marked(id) => {
                match value.as_str() {
                    Some("page") => self.emit(Event::Marked(id, super::VoiceFocus::Page)),
                    Some("editor") => self.emit(Event::Marked(id, super::VoiceFocus::Editor)),
                    _ => {}
                }
                None
            }
            Clip::DictateWorld(id, text) => {
                let Some(context) = context else {
                    self.emit(Event::Dictated(false));
                    return Ok(());
                };
                self.world = Some(context);
                Some((self.evaluate(browser, context, &format!("{DICTATE}({id})"))?, Clip::Dictate(text)))
            }
            Clip::Dictate(text) => {
                let before = value[1].as_str().and_then(|s| s.chars().next_back());
                let text = match value[0].as_str() {
                    Some("lines") => Some(crate::dictation::spaced(before, text)),
                    Some("line") => Some(crate::dictation::spaced(before, crate::dictation::one_line(&text))),
                    _ => None,
                };
                if let Some(text) = &text {
                    browser.send(&self.session, "Input.insertText", json!({"text":text}))?;
                }
                self.emit(Event::Dictated(text.is_some()));
                None
            }
            Clip::PngWorld(png) => {
                let Some(context) = context else { return Ok(()) };
                self.world = Some(context);
                Some((self.evaluate(browser, context, EDITABLE)?, Clip::Png(png)))
            }
            Clip::Png(png) => {
                if value == true
                    && let Some(context) = self.world
                {
                    let request = super::paste::deliver(browser, &self.session, context, png)?;
                    Some((request, Clip::Drop))
                } else {
                    None
                }
            }
            Clip::CopyWorld(cut) => {
                let Some(context) = context else { return Ok(()) };
                self.world = Some(context);
                Some((self.evaluate(browser, context, ARM)?, Clip::CopyArm(cut, context)))
            }
            Clip::CopyArm(cut, context) => {
                // Blink maps Ctrl+C and Ctrl+X to its copy and cut commands, after page key handlers.
                let (key, code, vk) = if cut { ("x", "KeyX", 88) } else { ("c", "KeyC", 67) };
                let mut last = 0;
                for kind in ["rawKeyDown", "keyUp"] {
                    last = browser.send(
                        &self.session,
                        "Input.dispatchKeyEvent",
                        json!({"type":kind,"key":key,"code":code,"modifiers":2,"windowsVirtualKeyCode":vk}),
                    )?;
                }
                Some((last, Clip::CopyKey(context)))
            }
            Clip::CopyKey(context) => {
                Some((self.evaluate(browser, context, "globalThis.superlabCopy?.text ?? null")?, Clip::CopyRead))
            }
            Clip::Drop => None,
            Clip::CopyRead => {
                if let Some(text) = value.as_str().filter(|t| !t.is_empty() && t.len() <= CLIPBOARD) {
                    self.emit(Event::Copy(text.to_owned()));
                }
                None
            }
        };
        self.clip = next;
        Ok(())
    }

    fn release(&mut self, browser: &mut Browser, profile: &Profile) -> Result<()> {
        while self.clip.is_none() && !self.held.is_empty() {
            let cmd = self.held.remove(0);
            self.command(browser, profile, cmd)?;
        }
        Ok(())
    }

    pub(super) fn packet(&mut self, browser: &mut Browser, profile: &Profile, mut packet: Value) -> Result<()> {
        if packet["method"] == "Page.screencastFrame" {
            // Acknowledge first, so Chromium can capture the next frame while this one decodes.
            browser.send(
                &self.session,
                "Page.screencastFrameAck",
                json!({"sessionId":packet["params"]["sessionId"]}),
            )?;
            // A streamed frame is at least as new as the capture.
            self.capture = None;
            if self.committed
                && let Value::String(data) = packet["params"]["data"].take()
            {
                self.frame(browser, data)?;
            }
            return Ok(());
        }
        if packet["id"].as_u64().is_some_and(|id| self.capture == Some(id)) {
            self.capture = None;
            if self.preloading {
                browser.send(&self.session, "Page.setWebLifecycleState", json!({"state":"frozen"}))?;
            }
            if let Value::String(data) = packet["result"]["data"].take() {
                self.frame(browser, data)?;
            } else if self.preloading {
                return Err(RENDER);
            }
            return Ok(());
        }
        if let Some(id) = packet["id"].as_u64() {
            if self.renderer_ready(browser, id)? || self.input_reply(browser, id, &packet)? {
                return Ok(());
            }
            let result = &packet["result"];
            if self.preload_check == Some(id) {
                self.preload_check = None;
                if result["result"]["value"] != true {
                    if self.preloading {
                        return Err(LOAD);
                    }
                    // Activation itself failed. The preload script has been
                    // removed, so a fresh document has the native WebSocket.
                    let origin = profile.origin().ok_or(LOAD)?;
                    return self.navigate(browser, profile.navigation(origin, false)?);
                }
                if self.preloading {
                    self.capture =
                        Some(browser.send(&self.session, "Page.captureScreenshot", json!({"format":"png"}))?);
                }
                return Ok(());
            }
            if self.clip.as_ref().is_some_and(|(pending, _)| *pending == id) {
                let (_, step) = self.clip.take().unwrap();
                if packet.get("error").is_none() {
                    self.clipboard(browser, step, result)?;
                } else {
                    self.world = None;
                }
                return self.release(browser, profile);
            }
            if self.check_world == Some(id) {
                self.check_world = None;
                let context = result["executionContextId"].as_u64();
                self.world = context;
                if context.is_none_or(|context| self.evaluate_session(browser, profile, context).is_err()) {
                    self.emit(Event::SessionError);
                }
                return Ok(());
            }
            if self.check == Some(id) {
                self.check = None;
                if packet.get("error").is_some() {
                    self.world = None;
                }
                if self.checked(browser, profile, result).is_err() {
                    self.theme_world = None;
                    self.emit(Event::SessionError);
                }
                return Ok(());
            }
            if self.navigation == Some(id) {
                self.navigation = None;
                if packet.get("error").is_some()
                    || result["errorText"].as_str().is_some_and(|e| e != "net::ERR_ABORTED")
                {
                    self.loading = false;
                    self.state();
                    return Err(LOAD);
                }
            }
            return Ok(());
        }
        let p = &packet["params"];
        let session = packet["sessionId"].as_str().unwrap_or_default();
        if packet["method"] == "Page.frameNavigated" {
            if session == self.session {
                self.bind_cursor(browser)?;
            }
            if profile.extensions() && !self.popup {
                if self.drain.as_ref().is_some_and(|stop| {
                    stop.request.is_none() && (p["frame"]["id"] == self.target || p["frame"]["id"] == stop.frame)
                }) {
                    self.stopped(browser);
                }
                if p["frame"]["id"] == self.target {
                    self.forget_dialog(browser, None, None)?;
                    self.dialog_surface(browser, false)?;
                    self.dialogs = Default::default();
                    self.document_blurred = false;
                } else if let Some(id) = p["frame"]["id"].as_str() {
                    self.forget_dialog(browser, Some(id), None)?;
                    self.dialogs.remove(id);
                }
                self.dialogs.committed(session, &p["frame"]);
            }
        }
        let main = p["frameId"] == self.target;
        // A blocked request can stop loading before a racing question.
        // Keep the brief cancellation window until a navigation commits.
        // An inherited blank replacement reports only a stop, no commit.
        if main
            && (packet["method"] == "Page.navigatedWithinDocument"
                || (self.owner.is_some() && self.url.is_empty() && packet["method"] == "Page.frameStoppedLoading"))
        {
            self.dialogs.leaving = None;
        }
        match packet["method"].as_str().unwrap_or_default() {
            "Target.attachedToTarget" => {
                if let Some(child) = p["sessionId"].as_str() {
                    if p["targetInfo"]["type"] == "iframe" {
                        self.frame_sessions.insert(child.to_owned());
                        browser.send(child, "Page.enable", json!({}))?;
                        self.prepare_space_frame(browser, child)?;
                    }
                    browser.send(child, "Runtime.runIfWaitingForDebugger", json!({}))?;
                }
            }
            "Target.detachedFromTarget" => {
                if let Some(child) = p["sessionId"].as_str() {
                    self.frame_sessions.remove(child);
                    self.detach_renderer(browser, child)?;
                }
            }
            "Page.frameAttached" => {
                if let Some(id) = p["frameId"].as_str() {
                    self.subframes.insert(id.to_owned());
                }
            }
            // A swap keeps the frame alive in another renderer. It may
            // navigate again before a new parent-side attach notification.
            "Page.frameDetached" if p["reason"] != "swap" => {
                if let Some(id) = p["frameId"].as_str() {
                    self.forget_dialog(browser, Some(id), None)?;
                    self.dialogs.remove(id);
                    self.subframes.remove(id);
                }
            }
            "Inspector.targetCrashed" | "Inspector.detached" if self.frame_sessions.contains(session) => {
                self.detach_renderer(browser, session)?;
            }
            "Page.javascriptDialogOpening" => self.open_dialog(browser, profile, p, session)?,
            "Page.javascriptDialogClosed" if session == self.session => {
                self.dialog_closed(browser, p["frameId"].as_str())?
            }
            _ if session != self.session => {}
            "Log.entryAdded" if profile.origin().is_some() => {
                let entry = &p["entry"];
                // Never copy Chromium's diagnostic: it can contain a ticket URL.
                if entry["source"] == "network"
                    && entry["level"] == "error"
                    && entry["text"].as_str().is_some_and(|s| s.starts_with("WebSocket connection to "))
                {
                    // Freezing the speculative page can close its socket. Keep
                    // that distinct from a failure in the active client.
                    crate::code_timing::log(if self.preloading {
                        "Code preload WebSocket interrupted"
                    } else {
                        "Code WebSocket connection failed"
                    });
                }
            }
            "Page.frameStartedNavigating" if main => self.leave_dialogs(browser)?,
            "Page.frameStartedLoading" if main => {
                self.cancel_clipboard();
                self.loading = true;
                self.check = None;
                self.state();
            }
            "Page.frameNavigated" if p["frame"]["id"] == self.target && !self.popup => {
                self.asset_origins.clear();
                self.committed = false;
                self.check = None;
                self.cancel_clipboard();
                self.world = None;
                self.check_world = None;
                self.theme_world = None;
                self.title.clear();
                if let Some(mut url) =
                    p["frame"]["url"].as_str().and_then(policy::page).filter(|u| profile.allows(u, true))
                {
                    if let Some(fragment) = p["frame"]["urlFragment"].as_str().and_then(|s| s.strip_prefix('#')) {
                        url.set_fragment(Some(fragment));
                    }
                    self.committed = true;
                    if let Some(loader) = &mut self.initial_loader {
                        p["frame"]["loaderId"].as_str().ok_or(LOAD)?.clone_into(loader);
                    }
                    // The old document stays on screen until the new one paints, as long as
                    // both belong to one origin. Another origin never shows the previous pixels.
                    let site = policy::site(&url);
                    let same_origin = self.site.as_ref() == Some(&site);
                    if !same_origin {
                        self.retire_frames();
                    }
                    self.site = Some(site);
                    if self.owner.is_some() && self.url.is_empty() {
                        browser.send(
                            &self.session,
                            "Emulation.setFocusEmulationEnabled",
                            json!({"enabled":self.focused}),
                        )?;
                    }
                    self.emit(Event::Document { same_origin });
                    self.url = policy::display(url);
                    self.state();
                } else {
                    self.retire_frames();
                    if p["frame"]["unreachableUrl"].is_string() {
                        self.loading = false;
                        self.state();
                        return Err(LOAD);
                    }
                    self.emit(Event::Document { same_origin: false });
                }
            }
            "Page.lifecycleEvent"
                if main && self.committed
                    && self.initial_loader.as_ref().is_some_and(|loader| p["loaderId"] == *loader)
                    // Empty documents may never report a first paint. A lazy preview
                    // can also keep Code from reaching networkIdle until the Wayland
                    // surface is shown and Chromium can see the frame's viewport.
                    && (matches!(p["name"].as_str(), Some("firstPaint" | "networkIdle"))
                        || (p["name"] == "networkAlmostIdle" && browser.surface.is_some()
                            && profile.origin().is_some() && !self.subframes.is_empty())) =>
            {
                self.initial_loader = None;
                browser.send(&self.session, "Page.setLifecycleEventsEnabled", json!({"enabled":false}))?;
                if self.visible {
                    self.stream(browser)?;
                }
            }
            "Page.navigatedWithinDocument" if main => {
                self.cancel_clipboard();
                if let Some(url) = p["url"].as_str().and_then(policy::page).filter(|u| profile.allows(u, true)) {
                    self.committed = true;
                    self.url = policy::display(url);
                    self.history(browser, profile)?;
                    self.state();
                }
            }
            // A popup target exists before its document. Subscribe again to the loaded surface.
            "Page.frameStoppedLoading" if main && self.popup => {
                browser.send(&self.session, "Page.stopScreencast", json!({}))?;
                self.stream_with_capture(browser)?;
            }
            "Page.frameStoppedLoading"
                if main && self.owner.is_some() && !self.committed && self.initial_loader.is_some() =>
            {
                self.history(browser, profile)?;
                if self.committed {
                    self.loading = false;
                    self.state();
                    self.initial_loader = None;
                    browser.send(&self.session, "Page.setLifecycleEventsEnabled", json!({"enabled":false}))?;
                    if self.visible {
                        self.stream(browser)?;
                    }
                }
            }
            "Page.frameStoppedLoading" if main && self.committed => {
                // Give the SPA its first render after load. Capture once, then freeze;
                // a continuously animating page must never be streamed while speculative.
                if let Some(at) = &mut self.capture_at {
                    *at = (*at).min(Instant::now() + Duration::from_millis(1600));
                }
                self.loading = false;
                self.history(browser, profile)?;
                self.state();
            }
            "Page.windowOpen" if profile.extensions() && !self.popup => {
                self.window = p["url"]
                    .as_str()
                    .filter(|url| {
                        p["userGesture"] == true
                            && self.visible
                            && (url.is_empty()
                                || *url == "about:blank"
                                || policy::http(url).is_some_and(|u| profile.allows(&u, true)))
                    })
                    .map(str::to_owned);
            }
            "Page.windowOpen" if p["userGesture"] == true => {
                if let Some(url) = p["url"].as_str() {
                    self.external(url);
                }
            }
            "Runtime.bindingCalled" => self.cursor(p),
            "Inspector.targetCrashed" | "Inspector.detached" if !self.popup => self.failed(),
            _ => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancel_drops_the_pending_and_queued_clipboard_but_keeps_the_reply_barrier() {
        let engine = super::super::Engine::new(std::env::temp_dir(), || {});
        let mut page = Page::new(7, engine.out.clone(), String::new(), Viewport { width: 80, height: 40, scale: 1. });
        for step in [Clip::PasteWorld("text".into()), Clip::Png(vec![1]), Clip::CopyRead] {
            page.clip = Some((4, step));
            page.held = vec![
                Command::PastePng(vec![2]),
                Command::Paste("more".into()),
                Command::Copy { cut: true },
                Command::Focus(false),
            ];
            page.cancel_clipboard();
            assert!(matches!(page.clip, Some((4, Clip::Drop))));
            assert!(matches!(page.held.as_slice(), [Command::Focus(false)]));
        }
    }
}
