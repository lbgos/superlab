use super::{Browser, Event, Page, Profile, Result, json, policy};
use crate::engine::{Command, MAX_PROMPT, Question};
use serde_json::Value;
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

pub(super) const TRANSITION: &str = "data:,#interrupted";
pub(in crate::engine) const DISMISS: &str = "https://dialog.invalid/";

struct Document {
    origin: String,
    session: String,
    parent: Option<String>,
    seen: bool,
    silent: bool,
}

struct Pending {
    token: u64,
    frame: String,
    session: String,
}

#[derive(Default)]
pub(super) struct Dialogs {
    frames: HashMap<String, Document>,
    pending: Option<Pending>,
    // Even an automatic reply can race another renderer's opening.
    open: Option<String>,
    last_cancel: Option<(String, Instant)>,
    resume: Option<(u64, String)>,
    pub(super) casting: bool,
    queued: Vec<Command>,
    buttons: u8,
    pub(super) input_at: Option<Instant>,
    last_frame: Option<(String, Instant)>,
    pub(super) leaving: Option<Instant>,
}

// Untrusted site text is displayed only in the message or input area. Never
// allow control characters or direction overrides to rearrange dialog chrome.
pub(crate) fn plain(text: &str) -> String {
    // Unicode General_Category=Cf, including directional overrides and tags.
    let mut chars = text.chars().take(2048).filter(|&ch| {
        !matches!(
            ch as u32, 0xad | 0x600..=0x605 | 0x61c | 0x6dd | 0x70f | 0x890..=0x891 | 0x8e2 |
            0x180e | 0x200b..=0x200f | 0x202a..=0x202e | 0x2060..=0x2064 | 0x2066..=0x206f |
            0xfeff | 0xfff9..=0xfffb | 0x110bd | 0x110cd | 0x13430..=0x1343f | 0x1bca0..=0x1bca3 |
            0x1d173..=0x1d17a | 0xe0001 | 0xe0020..=0xe007f
        )
    });
    let mut clean: String = chars
        .by_ref()
        .take(512)
        .map(|c| if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') { ' ' } else { c })
        .collect();
    if chars.next().is_some() {
        clean.push('…');
    }
    if clean.trim().is_empty() {
        clean.clear();
    }
    clean
}

impl Dialogs {
    // The URL in the dialog event can be about:srcdoc or an ordinary
    // looking URL in a sandbox. Use the committing frame's security origin.
    pub(super) fn committed(&mut self, session: &str, frame: &Value) {
        let Some(id) = frame["id"].as_str() else { return };
        let raw = frame["securityOrigin"].as_str().unwrap_or_default();
        let origin =
            policy::http(raw).map(|url| url.origin().ascii_serialization()).unwrap_or_else(|| "Opaque origin".into());
        self.frames.insert(
            id.to_owned(),
            Document {
                origin,
                parent: frame["parentId"].as_str().map(str::to_owned),
                session: session.to_owned(),
                seen: false,
                silent: false,
            },
        );
    }

    pub(super) fn inherit(&mut self, target: &str, parent: &Self, opener: &str) {
        if let Some(doc) = parent.frames.get(opener) {
            self.frames.insert(
                target.to_owned(),
                Document {
                    origin: doc.origin.clone(),
                    parent: None,
                    session: doc.session.clone(),
                    seen: false,
                    silent: false,
                },
            );
        }
    }

    pub(super) fn detach(&mut self, session: &str) {
        self.frames.retain(|_, doc| doc.session != session);
    }

    pub(super) fn remove(&mut self, frame: &str) {
        self.frames.remove(frame);
    }
}

// Do not interrupt a previous dialog's caller. Wait briefly for the
// next iteration before asking V8 to unwind this renderer.
pub(in crate::engine) struct Drain {
    pub(super) frame: String,
    pub(in crate::engine) request: Option<u64>,
    pub(in crate::engine) deadline: Instant,
    cover: Option<String>,
    escape_at: Option<Instant>,
    transitioning: bool,
}

impl Page {
    // A Wayland pointer message can reach Chrome before the pipe has
    // dismissed the modal. Keep these presses and their matching releases
    // on the same pipe as the cancellation, even when the loop ends.
    pub(super) fn modal_pointer(&mut self, cmd: &Command) -> bool {
        if let Command::Button { button, down, .. } = cmd {
            let bit = 1u8.checked_shl(u32::from(*button)).unwrap_or(0);
            if !down {
                let held = self.dialogs.buttons & bit != 0;
                self.dialogs.buttons &= !bit;
                return held;
            }
            if self.dialogs.resume.is_some() {
                self.dialogs.buttons |= bit;
            }
        }
        self.dialogs.resume.is_some() || self.dialogs.buttons != 0
    }

    pub(super) fn dialog_input(&mut self, browser: &mut Browser, cmd: Command) -> Result<()> {
        // Chromium drops input dispatched during a modal. When dismissing
        // a stream of them, send input directly behind the next dismissal.
        if self.dialogs.resume.is_some() {
            self.dialogs.input_at.get_or_insert_with(|| Instant::now() + Duration::from_millis(250));
            self.dialogs.queued.push(cmd);
            return Ok(());
        }
        self.input(browser, cmd)
    }

    pub(super) fn flush_dialog_input(&mut self, browser: &mut Browser) -> Result<()> {
        self.dialogs.input_at = None;
        for cmd in std::mem::take(&mut self.dialogs.queued) {
            self.input(browser, cmd)?;
        }
        Ok(())
    }

    // The direct Wayland buffer includes Chromium's own dialog. Expose
    // only the page pixels until the browser and renderer are both clear.
    pub(super) fn dialog_surface(&mut self, browser: &mut Browser, active: bool) -> Result<()> {
        if self.owner.is_some() || self.dialogs.casting == active || browser.surface.is_none() {
            return Ok(());
        }
        self.dialogs.casting = active;
        if active {
            self.stream_with_capture(browser)?;
        } else {
            self.capture = None;
            browser.send(&self.session, "Page.stopScreencast", json!({}))?;
        }
        if self.visible {
            browser.surface.as_ref().unwrap().visible(self.id, !active);
        }
        Ok(())
    }

    pub(super) fn open_dialog(
        &mut self,
        browser: &mut Browser,
        profile: &Profile,
        p: &Value,
        session: &str,
    ) -> Result<()> {
        let kind = p["type"].as_str().unwrap_or_default();
        if !profile.extensions() || self.popup || kind == "beforeunload" {
            browser.send(
                session,
                "Page.handleJavaScriptDialog",
                json!({"accept":profile.extensions() && kind=="beforeunload"}),
            )?;
            return Ok(());
        }
        let id = p["frameId"].as_str().unwrap_or_default();
        let default = p["defaultPrompt"].as_str().unwrap_or_default();
        if self.visible {
            self.dialog_surface(browser, true)?;
        }
        if self.dialogs.open.replace(id.to_owned()).is_some() {
            // Chromium replaces the first callback, then clears the second
            // on the first close. Starting a no-content navigation also
            // cancels that orphan in the browser without replacing the page.
            self.forget_dialog(browser, None, None)?;
            browser.send(session, "Page.navigate", json!({"url":DISMISS}))?;
            return Ok(());
        }
        // A popup can commit before its renderer has enabled Page. Blink
        // then reports the first question without a frameNavigated event.
        // Read the committed origin from the browser process. The popup's
        // inherited about:blank and a sandboxed HTTP URL can both mislead.
        if self.owner.is_some()
            && id == self.target
            && self.dialogs.frames.get(id).is_none_or(|doc| doc.session != session)
            && let Some(url) = p["url"].as_str().and_then(policy::http)
        {
            let storage = browser.call_within(
                session,
                "Storage.getStorageKeyForFrame",
                json!({"frameId":id}),
                Duration::from_millis(150),
            );
            let origin = storage
                .as_ref()
                .ok()
                .and_then(|s| s["storageKey"].as_str())
                .and_then(policy::http)
                .filter(|key| key.origin() == url.origin())
                .map(|key| key.origin().ascii_serialization());
            self.dialogs.committed(session, &json!({"id":id,"securityOrigin":origin}));
            self.dialogs.leaving = None;
        }
        if let Some(stop) = &mut self.drain
            && stop.frame == id
            && let Some(doc) = self.dialogs.frames.get(id)
        {
            let inherited = doc.session != self.session && self.target == id;
            if !stop.transitioning && stop.request.is_none() {
                stop.request = Some(browser.send(&doc.session, "Runtime.terminateExecution", json!({}))?);
                stop.deadline = Instant::now() + Duration::from_secs(3);
                if inherited {
                    // Disconnect a borrowed native function from the initial
                    // blank without navigating the opener.
                    browser.send(session, "Page.navigate", json!({"url":"data:,"}))?;
                }
            }
            // An async handler can run for thousands of native calls before
            // it crosses V8's interrupt check. Once the owner has submitted
            // a new address, isolate the old renderer before that handoff.
            if stop.escape_at.is_some_and(|at| Instant::now() >= at) && !inherited && self.target == id {
                stop.escape_at = None;
                stop.transitioning = true;
                stop.request = None;
                browser.send(session, "Page.navigate", json!({"url":TRANSITION}))?;
            }
            // Blink may make hundreds of native calls before the next V8
            // interrupt check. Keep Chromium from painting each dialog in
            // its own window while our tab is leaving. The shell can hide
            // and reshow this tab between the first two iterations.
            if !inherited
                && self.visible
                && stop.cover.is_none()
                && let Ok(cover) = browser.call_within(
                    "",
                    "Target.createTarget",
                    json!({"url":"about:blank"}),
                    Duration::from_millis(150),
                )
            {
                stop.cover = cover["targetId"].as_str().map(str::to_owned);
            }
        }
        // A sibling's timer can already be queued when the page thaws.
        // Decline that concurrent question instead of passing on the press.
        let concurrent = id != self.target
            && self
                .dialogs
                .last_frame
                .as_ref()
                .is_some_and(|(last, at)| last != id && at.elapsed() < Duration::from_millis(25));
        if self.visible
            && self.drain.is_none()
            && !concurrent
            && self.dialogs.leaving.is_none_or(|until| Instant::now() >= until)
            && default.len() <= MAX_PROMPT
            && matches!(kind, "alert" | "confirm" | "prompt")
            && let Some(doc) = self.dialogs.frames.get(id)
            && doc.origin.len() <= 280
            && !doc.silent
            && (doc.origin == "Opaque origin"
                || !self.dialogs.frames.values().any(|other| other.silent && other.origin == doc.origin))
        {
            let token = self.out.key();
            let repeated = doc.seen
                || (doc.origin != "Opaque origin"
                    && self.dialogs.frames.values().any(|other| other.seen && other.origin == doc.origin));
            let mut origin = doc.origin.clone();
            if origin == "Opaque origin" {
                // Only walk Chromium's committed parent chain.
                let mut ancestor = doc;
                while let Some(parent) = ancestor.parent.as_ref().and_then(|id| self.dialogs.frames.get(id)) {
                    if parent.origin != "Opaque origin" {
                        origin.push_str(" · ");
                        origin.push_str(&parent.origin);
                        break;
                    }
                    ancestor = parent;
                }
            }
            // A modal blocks only its own renderer. Keep its parent from
            // destroying the asker until Chromium releases the callback.
            if id != self.target {
                browser.send(session, "Emulation.setFocusEmulationEnabled", json!({"enabled":false}))?;
                browser.send(session, "Page.setWebLifecycleState", json!({"state":"frozen"}))?;
            }
            self.dialogs.frames.get_mut(id).unwrap().seen = true;
            self.dialogs.pending = Some(Pending { token, frame: id.into(), session: session.into() });
            self.emit(Event::Question(Question::Script {
                token,
                origin,
                message: plain(p["message"].as_str().unwrap_or_default()),
                default: (kind == "prompt").then(|| default.into()),
                alert: kind == "alert",
                repeated,
            }));
        } else {
            let cancel = |b: &mut Browser| b.send(session, "Page.handleJavaScriptDialog", json!({"accept":false}));
            if self.dialogs.queued.is_empty() {
                cancel(browser)?;
            } else {
                browser.batch(|b| {
                    cancel(b)?;
                    self.flush_dialog_input(b)
                })?;
            }
            self.dialogs.last_cancel = Some((id.to_owned(), Instant::now()));
            self.wait_for_renderer(browser, id)?;
        }
        Ok(())
    }

    fn wait_for_renderer(&mut self, browser: &mut Browser, frame: &str) -> Result<()> {
        if self.dialogs.resume.is_none()
            && let Some(doc) = self.dialogs.frames.get(frame)
        {
            // A browser-side close doesn't tell us when Blink is done.
            // A Page command on the asking renderer waits for the JS task.
            let session = if frame == self.target { &self.session } else { &doc.session };
            let id = browser.send(session, "Page.getFrameTree", json!({}))?;
            self.dialogs.resume = Some((id, session.clone()));
        }
        Ok(())
    }

    pub(super) fn renderer_ready(&mut self, browser: &mut Browser, id: u64) -> Result<bool> {
        if self.dialogs.resume.as_ref().is_none_or(|(request, _)| *request != id) {
            return Ok(false);
        }
        self.dialogs.resume = None;
        if self.dialogs.open.is_none() {
            self.dialog_surface(browser, false)?;
        }
        self.flush_dialog_input(browser)?;
        Ok(true)
    }

    pub(super) fn detach_renderer(&mut self, browser: &mut Browser, session: &str) -> Result<()> {
        self.forget_dialog(browser, None, Some(session))?;
        if let Some((id, owner)) = &self.dialogs.resume
            && owner == session
        {
            self.renderer_ready(browser, *id)?;
        }
        self.dialogs.detach(session);
        Ok(())
    }

    pub(super) fn dialog_closed(&mut self, browser: &mut Browser, frame: Option<&str>) -> Result<()> {
        if frame.is_none() || self.dialogs.open.as_deref() == frame {
            self.dialogs.open = None;
            self.forget_dialog(browser, frame, None)?;
            if self.dialogs.resume.is_none() {
                self.dialog_surface(browser, false)?;
            }
        }
        Ok(())
    }

    pub(super) fn answer_dialog(
        &mut self,
        browser: &mut Browser,
        token: u64,
        text: Option<String>,
        silence: bool,
    ) -> Result<()> {
        if let Some(q) = &self.dialogs.pending
            && q.token == token
        {
            if let Some(doc) = self.dialogs.frames.get_mut(&q.frame) {
                doc.silent |= silence;
            }
            browser.send(
                &q.session,
                "Page.handleJavaScriptDialog",
                json!({"accept":text.is_some(),"promptText":text.unwrap_or_default()}),
            )?;
            if silence {
                self.wait_for_renderer(browser, &q.frame.clone())?;
            }
            self.forget_dialog(browser, None, None)?;
        }
        Ok(())
    }

    pub(super) fn cancel_dialog(&mut self, browser: &mut Browser) -> Result<()> {
        if let Some(q) = &self.dialogs.pending {
            self.answer_dialog(browser, q.token, None, false)?;
        }
        Ok(())
    }

    pub(super) fn forget_dialog(
        &mut self,
        browser: &mut Browser,
        frame: Option<&str>,
        renderer: Option<&str>,
    ) -> Result<()> {
        if let Some(q) = &self.dialogs.pending
            && frame.is_none_or(|f| q.frame == f)
            && renderer.is_none_or(|s| self.dialogs.frames.get(&q.frame).is_some_and(|d| d.session == s))
        {
            let q = self.dialogs.pending.take().unwrap();
            self.emit(Event::DialogClosed(q.token));
            if q.frame != self.target {
                self.dialogs.last_frame = Some((q.frame, Instant::now()));
                browser.send(&q.session, "Page.setWebLifecycleState", json!({"state":"active"}))?;
                if self.visible && self.owner.is_none() && browser.surface.is_some() {
                    self.reactivate(browser)?;
                } else if self.focused {
                    browser.send(&q.session, "Emulation.setFocusEmulationEnabled", json!({"enabled":true}))?;
                }
            }
        }
        Ok(())
    }

    pub(in crate::engine) fn destination(&mut self, profile: &Profile, cmd: &Command) {
        if let Some(stop) = &mut self.drain {
            stop.escape_at = match cmd {
                Command::Navigate(raw)
                    if profile.navigation(raw, false).is_ok_and(|url| matches!(url.scheme(), "http" | "https")) =>
                {
                    Some(Instant::now() + Duration::from_millis(360))
                }
                _ => None,
            };
        }
    }

    pub(in crate::engine) fn stopped(&mut self, browser: &mut Browser) {
        if let Some(target) = self.drain.take().and_then(|s| s.cover) {
            browser.close(&target);
            if self.visible {
                let _ = browser.send(&self.session, "Page.bringToFront", json!({}));
            }
        }
    }

    // Keep answering the modal loop until V8 acknowledges termination.
    // Navigation before that acknowledgement can strand a modal in Blink.
    pub(in crate::engine) fn interrupt(&mut self, browser: &mut Browser, cmd: &Command) -> bool {
        if let Command::LeaveQuestion(token) = cmd
            && self.dialogs.pending.as_ref().is_none_or(|q| q.token != *token)
        {
            return false;
        }
        if matches!(cmd, Command::Back | Command::Forward)
            && self.history[usize::from(matches!(cmd, Command::Forward))].is_none()
        {
            return false;
        }
        let frame = self.dialogs.pending.as_ref().map(|q| q.frame.clone()).or_else(|| {
            self.dialogs.last_cancel.take().filter(|(_, at)| at.elapsed() < Duration::from_millis(50)).map(|(id, _)| id)
        });
        if self.leave_dialogs(browser).is_err() {
            return false;
        }
        if let Some(frame) = frame {
            self.drain = Some(Drain {
                frame,
                request: None,
                deadline: Instant::now() + Duration::from_millis(35),
                cover: None,
                escape_at: None,
                transitioning: false,
            });
            return true;
        }
        false
    }

    pub(super) fn leave_dialogs(&mut self, browser: &mut Browser) -> Result<()> {
        // Cover a dialog racing the navigation, even when Chromium never
        // reports a stop or commit (e.g. an abandoned response).
        self.dialogs.leaving = Some(Instant::now() + Duration::from_millis(250));
        self.cancel_dialog(browser)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn untrusted_text_stays_bounded_and_on_its_own_line() {
        let text = plain(&format!("a\n\r\u{202e}\u{2067}<b>{}", "字".repeat(100000)));
        assert!(text.starts_with("a  <b>"));
        assert_eq!(text.chars().count(), 513);
        assert!(text.ends_with('…'));
    }

    #[test]
    fn use_frame_security_origin_even_for_srcdoc_and_sandbox() {
        let mut d = Dialogs::default();
        d.committed("a", &json!({"id":"one","url":"about:srcdoc","securityOrigin":"https://Example.com:443"}));
        d.committed("b", &json!({"id":"two","url":"https://example.com/","securityOrigin":"://"}));
        assert_eq!(d.frames["one"].origin, "https://example.com");
        assert_eq!(d.frames["two"].origin, "Opaque origin");
        d.detach("b");
        assert!(!d.frames.contains_key("two"));
    }
}
