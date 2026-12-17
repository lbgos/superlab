use super::{CODE, Host, Page};
use crate::{
    engine::{Command, Profile},
    local_t3::{Event, LOCAL_T3_ORIGIN, Outcome, Trigger},
    paint::{Canvas, MINT, SUB, WARN},
    settings::config::{Accent, Background, Theme},
    ui::Area,
};
use percent_encoding::percent_decode_str;
use std::time::{Duration, Instant};
use url::Url;

pub(super) fn web_url(input: &str) -> Option<Url> {
    let url = Url::parse(input).ok()?;
    (matches!(url.scheme(), "http" | "https") && url.username().is_empty() && url.password().is_none()).then_some(url)
}

pub(super) fn pair_path(url: &Url) -> bool {
    percent_decode_str(url.path()).decode_utf8_lossy().trim_matches('/').eq_ignore_ascii_case("pair")
}

fn origin(raw: &str) -> Option<String> {
    let url = web_url(raw)?;
    (url.path() == "/" && url.query().is_none() && url.fragment().is_none()).then(|| url.origin().ascii_serialization())
}

// Stock T3 puts the environment and thread in the path. Carry only those
// routes, never a pairing URL, arbitrary navigation, query or fragment.
fn thread_route(configured: &str, raw: &str) -> Option<String> {
    fn id(segment: &str) -> bool {
        let decoded = percent_decode_str(segment).decode_utf8_lossy();
        (1..=200).contains(&decoded.len()) && decoded.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_:".contains(&b))
    }
    fn environment(segment: &str) -> bool {
        segment.len() == 36
            && segment
                .bytes()
                .enumerate()
                .all(|(i, b)| if matches!(i, 8 | 13 | 18 | 23) { b == b'-' } else { b.is_ascii_hexdigit() })
    }
    if raw.len() > 4096 {
        return None;
    }
    let mut url = web_url(raw)?;
    if url.origin().ascii_serialization() != configured {
        return None;
    }
    let segments: Vec<_> = url.path_segments()?.collect();
    let allowed = match segments.as_slice() {
        ["draft", draft] => id(draft),
        [env, thread] | ["threads", env, thread] => environment(env) && id(thread),
        ["linked", via, env, thread] => environment(via) && environment(env) && id(thread),
        _ => false,
    };
    url.set_query(None);
    url.set_fragment(None);
    allowed.then(|| url.into())
}

pub(super) struct Redemption {
    app: u64,
    deadline: Instant,
    next: Instant,
}

#[derive(Default)]
pub(super) struct Apps {
    pub code: String,
    route: Option<String>,
    resume: Option<String>,
    pub palette: Option<(Theme, Background, Accent)>,
    pub local_entry: bool,
    pub pair: Option<(Page, String)>,
    pub redeeming: Option<Redemption>,
    pub confirm: Option<u64>,
    pub probe: Option<u64>,
    pub(super) message: Option<&'static str>,
    // When the current document last answered a session check.
    checked: Option<Instant>,
}

// T3 is a single-page app: every route change reloads the frame state. A routine
// check after each one costs an isolated world and two requests on the page.
const RECHECK: Duration = Duration::from_secs(30);

impl Apps {
    pub fn origin(&self, id: u64) -> &str {
        debug_assert_eq!(id, CODE);
        &self.code
    }

    pub fn pair_owner(&self, raw: &str) -> Option<Page> {
        let url = web_url(raw)?;
        if !pair_path(&url) || (url.fragment().is_none() && url.query().is_none()) {
            return None;
        }
        // A hosted link adds another environment, and T3 accepts it only on a click in its own
        // page. A pairing page is never shown, so such a link has no owner. T3's Connections
        // settings take the host and the code instead.
        if url.query_pairs().any(|(key, _)| key == "host") {
            return None;
        }
        let owner = url.origin().ascii_serialization();
        (owner == self.code).then_some(Page::Code)
    }
}

#[derive(Clone, Copy)]
pub(super) enum Control {
    Confirm(u64, bool),
    RetryCode,
}

impl Host {
    pub fn set_origins(&mut self, code: &str) {
        self.set_origin(Page::Code, code);
    }

    pub(super) fn set_origin(&mut self, page: Page, raw: &str) {
        let Page::Code = page else { return };
        let id = CODE;
        let value = origin(raw).unwrap_or_default();
        if self.apps.origin(id) == value {
            return;
        }
        if self.redeeming(id) {
            self.apps.redeeming = None;
        }
        self.warm = super::Warm::New;
        self.close(id);
        self.cancel_local();
        self.apps.local_entry = false;
        self.controls.clear();
        self.apps.route = None;
        self.apps.resume = None;
        self.apps.code = value;
    }

    pub(crate) fn code_route(&self) -> Option<String> {
        let guest = self.guests.get(&CODE)?;
        (guest.authenticated && !guest.failed && !self.redeeming(CODE)).then(|| self.apps.route.clone()).flatten()
    }

    pub(crate) fn restore_code_route(&mut self, configured: &str, route: &str) {
        self.set_origins(configured);
        self.apps.resume = thread_route(&self.apps.code, route);
    }

    pub(super) fn open_app(&mut self, id: u64) {
        let origin = self.apps.origin(id).to_owned();
        let url = self.apps.resume.take().unwrap_or_else(|| format!("{origin}/"));
        let profile = Profile::T3(origin);
        self.apps.checked = None;
        self.open(id, profile, url);
    }

    // A local probe or pairing redemption always needs an answer from the current document.
    fn check_due(&self) -> bool {
        self.apps.probe.is_some()
            || self.apps.redeeming.is_some()
            || self.apps.message.is_some()
            || self.apps.checked.is_none_or(|at| at.elapsed() >= RECHECK)
    }

    fn redeeming(&self, id: u64) -> bool {
        self.apps.redeeming.as_ref().is_some_and(|pair| pair.app == id)
    }

    // The credential belongs only to the transient hidden target. Restart
    // replaces it with the clean app origin in the same browser partition.
    pub(super) fn end_pair(&mut self) {
        if let Some(pair) = self.apps.redeeming.take() {
            self.navigate_app(pair.app, Command::Restart);
        }
    }

    pub(super) fn poll_pair(&mut self) -> bool {
        let Some(pair) = &mut self.apps.redeeming else { return false };
        let now = Instant::now();
        if now >= pair.deadline {
            crate::code_timing::log("Code pairing timed out waiting for an authenticated session");
            self.apps.message = Some("T3 Code sign-in timed out");
            self.end_pair();
            return true;
        }
        let id = pair.app;
        if now >= pair.next && !self.guests[&id].checking {
            pair.next = now + Duration::from_secs(1);
            self.check_session(id);
        }
        false
    }

    pub(super) fn navigate_app(&mut self, id: u64, command: Command) {
        if matches!(command, Command::Pair(_)) {
            self.hide();
            self.controls.clear();
            let now = Instant::now();
            self.apps.redeeming = Some(Redemption {
                app: id,
                deadline: now + Duration::from_secs(15),
                next: now + Duration::from_secs(1),
            });
        }
        self.apps.checked = None;
        if let Some(guest) = self.guests.get_mut(&id) {
            guest.loaded = false;
            guest.checking = false;
            guest.recheck = false;
            guest.failed = false;
            guest.frame = None;
            guest.replaced = true;
            self.engine.send(guest.id, command);
        }
    }

    pub(super) fn pause_local(&mut self) {
        self.local.cancel();
        self.apps.probe = None;
        self.apps.confirm = None;
    }

    fn cancel_local(&mut self) {
        self.pause_local();
        self.apps.message = None;
    }

    pub(super) fn answer(&mut self, id: u64, allowed: bool) {
        if self.apps.confirm == Some(id) {
            self.apps.confirm = None;
            self.local.confirm(id, allowed);
        }
    }

    pub(super) fn check_session(&mut self, id: u64) {
        let Some(guest) = self.guests.get_mut(&id) else { return };
        if !guest.loaded || guest.failed {
            return;
        }
        // CheckSession has no request id. A new entry or local probe needs a reply
        // generated after that request, even when another check is in flight.
        if guest.checking {
            guest.recheck = true;
        } else {
            guest.checking = true;
            self.engine.send(guest.id, Command::CheckSession);
        }
    }

    pub(super) fn app_state(&mut self, id: u64, url: &str, loading: bool) -> bool {
        let same = web_url(url).is_some_and(|u| u.origin().ascii_serialization() == self.apps.origin(id));
        let guest = self.guests.get_mut(&id).unwrap();
        if !same {
            if !loading {
                crate::code_timing::log("Code page failed to load at the configured origin");
                self.app_error(id);
            }
            return !loading;
        }
        if !loading {
            self.apps.route = thread_route(&self.apps.code, url);
        }
        // The engine invalidates the isolated world and its outstanding check on navigation.
        if loading {
            guest.checking = false;
            guest.recheck = false;
        }
        let changed = guest.loaded == loading || guest.failed;
        guest.failed = false;
        guest.loaded = !loading;
        if !loading && changed && !matches!(self.warm, super::Warm::Loading(_)) && self.check_due() {
            self.check_session(id);
        }
        changed
    }

    pub(super) fn app_error(&mut self, id: u64) {
        if self.redeeming(id) {
            self.end_pair();
            return;
        }
        let guest = self.guests.get_mut(&id).unwrap();
        guest.loaded = false;
        guest.failed = true;
        guest.checking = false;
        guest.recheck = false;
        guest.frame = None;
        self.cancel_local();
    }

    fn finish_check(&mut self, id: u64) -> bool {
        let guest = self.guests.get_mut(&id).unwrap();
        if !std::mem::take(&mut guest.checking) {
            return false;
        }
        if std::mem::take(&mut guest.recheck) {
            self.check_session(id);
            return false;
        }
        guest.loaded
    }

    pub(super) fn session_error(&mut self, id: u64) {
        if self.finish_check(id)
            && id == CODE
            && let Some(probe) = self.apps.probe.take()
        {
            self.local.probe(probe, false, false, "");
        }
    }

    pub(super) fn session(&mut self, id: u64, authenticated: bool, token: bool, environment: Option<&str>) -> bool {
        if !self.finish_check(id) {
            return false;
        }
        self.apps.checked = Some(Instant::now());
        if let Some(pair) = self.apps.redeeming.as_ref().filter(|p| p.app == id) {
            if !authenticated || Instant::now() >= pair.deadline {
                return false;
            }
            if id == CODE && self.apps.local_entry && !self.local.redeemed(environment) {
                crate::code_timing::log("Code pairing could not verify the redeemed session");
                self.apps.message = Some("Could not verify local T3 Code");
            }
            self.end_pair();
            return true;
        }
        let guest = self.guests.get_mut(&id).unwrap();
        if guest.authenticated && !authenticated {
            self.signed_out(id);
            if id == CODE {
                // Show T3's own signed-out page instead of a blank frame, and ask
                // before signing in again now rather than on the next entry.
                self.navigate_app(CODE, Command::Restart);
                if self.apps.local_entry && self.page == Some(Page::Code) && self.apps.code == LOCAL_T3_ORIGIN {
                    self.local.enter(&self.apps.code, Trigger::Retry);
                }
            }
            return true;
        }
        // A manual sign-in can succeed after automatic pairing was refused.
        let recovered = authenticated && !guest.authenticated && self.apps.message.take().is_some();
        guest.authenticated = authenticated;
        if self.page == Some(Page::Code)
            && self.apps.code == LOCAL_T3_ORIGIN
            && let Some(probe) = self.apps.probe.take()
        {
            self.local.probe(probe, authenticated, token, environment.unwrap_or_default());
        }
        recovered
    }

    pub(super) fn signed_out(&mut self, id: u64) {
        if self.redeeming(id) {
            self.end_pair();
        }
        self.apps.checked = None;
        self.apps.route = None;
        let guest = self.guests.get_mut(&id).unwrap();
        guest.authenticated = false;
        guest.checking = false;
        guest.recheck = false;
        guest.frame = None;
        if self.apps.code == LOCAL_T3_ORIGIN {
            self.cancel_local();
            self.local.signed_out();
            self.controls.clear();
        }
    }

    pub(super) fn poll_local(&mut self) -> bool {
        if self.page != Some(Page::Code) || self.apps.code != LOCAL_T3_ORIGIN {
            return false;
        }
        let mut dirty = false;
        while let Some(event) = self.local.poll() {
            match event {
                Event::Probe { id } => {
                    self.apps.probe = Some(id);
                    self.check_session(CODE);
                }
                Event::Confirm { id } => {
                    self.apps.confirm = Some(id);
                    self.hide();
                    dirty = true;
                }
                Event::Pair(url) => {
                    self.navigate_app(CODE, Command::Pair(url.into_string()));
                    dirty = true;
                }
                Event::Finished(outcome) => {
                    self.apps.probe = None;
                    self.apps.message = match outcome {
                        Outcome::Offline => Some("Local T3 Code is offline"),
                        Outcome::SessionTimeout => Some("T3 Code session check timed out"),
                        Outcome::Unverified => Some("Automatic sign-in could not verify the local T3 Code executable"),
                        Outcome::NotT3 => Some("Could not verify the T3 Code session or environment"),
                        Outcome::MintFailed => Some("Could not create a T3 Code pairing link"),
                        Outcome::Error => Some("Local sign-in failed"),
                        Outcome::Unsupported => Some("Sign in to T3 Code manually"),
                        Outcome::SignedOut | Outcome::Declined | Outcome::SignedIn => None,
                    };
                    if let Some(message) = self.apps.message {
                        crate::code_timing::log(&format!("Code sign-in ({outcome:?}): {message}"));
                    }
                    dirty = true;
                }
            }
        }
        dirty
    }

    pub(super) fn control(&mut self, action: Control) {
        match action {
            Control::Confirm(id, allowed) => self.answer(id, allowed),
            Control::RetryCode => {
                self.controls.clear();
                self.cancel_local();
                self.navigate_app(CODE, Command::Restart);
                if self.apps.local_entry && self.apps.code == LOCAL_T3_ORIGIN {
                    self.local.enter(&self.apps.code, Trigger::Retry);
                }
            }
        }
    }

    fn button(&mut self, c: &mut Canvas, area: Area, label: &str, action: Control) {
        c.control(area, 6);
        c.text(area.x + 8, area.y + 21, 14, MINT, label, area.w - 8);
        self.controls.push((area, action));
    }

    pub(super) fn draw_code(&mut self, c: &mut Canvas, mut a: Area) -> Option<(u64, Area)> {
        let x = a.x + 18;
        let y = a.y + 18;
        if let Some(id) = self.apps.confirm {
            let popup = crate::popup::Popup::dialog(c, 64);
            popup.draw(c, "T3 Code", "Connect to local T3 Code?", 0, 0);
            let body = popup.body;
            c.text(body.x + 21, body.y + 36, 14, SUB, "Superlab will sign in again as you.", body.w - 42);
            let [cancel, ok] = popup.footer(c, "Connect");
            self.controls.extend([
                (popup.close, Control::Confirm(id, false)),
                (cancel, Control::Confirm(id, false)),
                (ok, Control::Confirm(id, true)),
            ]);
            return None;
        }
        let Some(guest) = self.guests.get(&CODE) else {
            c.text(x, y + 18, 16, SUB, "Set the T3 Code address in Settings.", a.w - 36);
            return None;
        };
        if guest.failed {
            c.text(x, y + 18, 16, WARN, "Could not load the T3 Code page", a.w - 36);
            self.button(c, Area { x: x - 8, y: y + 32, w: 78, h: 34 }, "Retry", Control::RetryCode);
            return None;
        }
        if self.verifying_code() {
            c.text(x, y + 18, 16, SUB, "Opening Code…", a.w - 36);
            return None;
        }
        let interrupted = self.apps.local_entry && self.local.interrupted();
        if let Some(message) = self.apps.message.or(interrupted.then_some("Local sign-in failed")) {
            if self.local.can_retry() {
                c.text(x, a.y + 21, 14, WARN, message, a.w - 100);
                self.button(c, Area { x: a.x + a.w - 74, y: a.y, w: 74, h: 32 }, "Retry", Control::RetryCode);
            } else {
                c.text(x, a.y + 21, 14, WARN, "Sign in to T3 Code manually", a.w - 36);
            }
            a.y += 34;
            a.h -= 34;
        } else if guest.frame.is_none() {
            c.text(x, y + 18, 16, SUB, "Opening Code…", a.w - 36);
        }
        Some((CODE, a))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signout_releases_the_pending_probe_and_a_probe_error_keeps_the_page() {
        let mut host = Host::new(std::env::temp_dir(), || {});
        host.apps.code = "https://code.example".into();
        host.page = Some(Page::Code);
        host.guests.insert(
            CODE,
            crate::guest::Guest {
                id: 1,
                frame: None,
                replaced: false,
                loaded: true,
                failed: false,
                authenticated: true,
                checking: true,
                recheck: true,
            },
        );
        host.signed_out(CODE);
        assert!(!host.session(CODE, true, false, None));
        assert!(!host.guests[&CODE].authenticated);
        host.check_session(CODE);
        assert!(host.guests[&CODE].checking && !host.guests[&CODE].recheck);
        host.session_error(CODE);
        let guest = &host.guests[&CODE];
        assert!(guest.loaded && !guest.failed && !guest.checking);
        host.check_session(CODE);
        host.session(CODE, true, false, None);
        assert!(host.guests[&CODE].authenticated);
    }

    #[test]
    fn route_changes_reuse_a_recent_session_check_unless_an_answer_is_needed() {
        let mut host = Host::new(std::env::temp_dir(), || {});
        host.apps.code = "https://code.example".into();
        host.page = Some(Page::Code);
        let guest = crate::guest::Guest {
            id: 1,
            frame: None,
            replaced: false,
            loaded: false,
            failed: false,
            authenticated: false,
            checking: false,
            recheck: false,
        };
        host.guests.insert(CODE, guest);
        let route = |host: &mut Host| {
            host.app_state(CODE, "https://code.example/settings", true);
            host.app_state(CODE, "https://code.example/settings", false);
            std::mem::take(&mut host.guests.get_mut(&CODE).unwrap().checking)
        };
        host.app_state(CODE, "https://code.example/", false);
        assert!(host.guests[&CODE].checking);
        assert!(!host.session(CODE, true, false, None));
        assert!(!route(&mut host));

        host.apps.probe = Some(7);
        assert!(route(&mut host));
        host.apps.probe = None;

        host.guests.get_mut(&CODE).unwrap().authenticated = false;
        host.apps.message = Some("Automatic sign-in failed");
        assert!(route(&mut host));
        host.guests.get_mut(&CODE).unwrap().checking = true;
        assert!(host.session(CODE, true, false, None));
        assert!(host.apps.message.is_none());
        assert!(!route(&mut host));

        host.apps.checked = Instant::now().checked_sub(RECHECK);
        assert!(route(&mut host));
        host.guests.get_mut(&CODE).unwrap().checking = true;
        assert!(host.session(CODE, false, false, None));
        assert!(!host.guests[&CODE].authenticated);
        assert!(route(&mut host));
    }

    #[test]
    fn a_revoked_local_session_reloads_code_and_asks_again() {
        let root = std::env::temp_dir().join(format!("superlab-apps-revoked-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let mut host = Host::new(root.clone(), || {});
        host.apps.code = LOCAL_T3_ORIGIN.into();
        host.apps.local_entry = true;
        host.page = Some(Page::Code);
        let guest = crate::guest::Guest {
            id: 1,
            frame: None,
            replaced: false,
            loaded: true,
            failed: false,
            authenticated: true,
            checking: true,
            recheck: false,
        };
        host.guests.insert(CODE, guest);
        assert!(host.session(CODE, false, true, Some("env")));
        let guest = &host.guests[&CODE];
        assert!(!guest.authenticated && !guest.loaded && !guest.failed);
        // A frame of the signed-in page that was still on its way is not shown.
        use crate::engine::{Event, Frame};
        host.visible = Some((1, crate::guest::Bounds { x: 0, y: 0, width: 8, height: 8, scale: 1. }));
        let frame = || Event::Frame(Frame { pixels: tiny_skia::Pixmap::new(8, 8).unwrap(), scale: 1. });
        let mut effects = Vec::new();
        assert!(!host.event(1, frame(), &mut effects));
        assert!(host.guests[&CODE].frame.is_none());
        host.event(1, Event::Document { same_origin: false }, &mut effects);
        assert!(host.event(1, frame(), &mut effects));
        assert!(host.guests[&CODE].frame.is_some());
        // A fresh local entry, which asks before minting because this was a sign-out.
        assert!(host.local.pending());
        host.local.cancel();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn restart_only_carries_same_origin_code_routes_and_drops_parameters() {
        let origin = "https://code.example";
        let env = "08ba051d-2ab1-4b66-94c0-54f3a23f3e21";
        for path in [
            format!("/{env}/mcp%3Alaunch%3A12aa84c6"),
            format!("/threads/{env}/mcp:thread"),
            format!("/linked/{env}/{env}/abc"),
            "/draft/abc".into(),
        ] {
            let clean = format!("{origin}{path}");
            assert_eq!(thread_route(origin, &format!("{clean}?token=sample#secret")), Some(clean));
        }
        for path in ["/pair/test", "/api/session", "/draft/a%2Fb", "/draft/x%3Dsecret", "/draft/x/y", "/token/value"] {
            assert!(thread_route(origin, &format!("{origin}{path}")).is_none());
        }
        assert!(thread_route(origin, "https://other.example/draft/abc").is_none());
        assert!(thread_route(origin, "https://user@code.example/draft/abc").is_none());
    }

    #[test]
    fn pair_owner_requires_the_configured_origin_and_pair_route() {
        let apps = Apps { code: "https://code.example".into(), ..Apps::default() };
        assert!(apps.pair_owner("https://code.example/%70air/#test").is_some_and(|p| p == Page::Code));
        for input in [
            "https://bots.example/%70air/#test",
            "https://code.example.evil.invalid/pair#test",
            "https://user@code.example/pair#test",
            "https://code.example:444/pair#test",
            "https://code.example/path#test",
            "https://code.example/pair?host=https%3A%2F%2Fagents.example#test",
            "javascript:void(0)",
        ] {
            assert!(apps.pair_owner(input).is_none());
        }
    }
}
