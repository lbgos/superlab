//! Normal instant-open installs cached views before the first draw. A restart
//! waits for session verification, then resumes the visible screens.
mod restart;
use super::*;
pub(super) use restart::Restart;
pub(crate) use restart::prepare_restart;
use serde::{Deserialize, Serialize};

// The whole page is a single snapshot. Check the UI state and the same
// report invariants used at ingestion before installing any part of it.
pub(crate) trait Valid {
    fn valid(&self) -> bool;
}

impl<T: Valid> Valid for Box<T> {
    fn valid(&self) -> bool {
        (**self).valid()
    }
}

fn checked<'de, T: Deserialize<'de> + Valid, D: serde::Deserializer<'de>>(d: D) -> Result<T, D::Error> {
    let value = T::deserialize(d)?;
    if value.valid() { Ok(value) } else { Err(serde::de::Error::custom("invalid cached view")) }
}

// Leave room for viewport and layout arithmetic even before the first clamp.
pub(crate) fn offset(value: i32) -> bool {
    (0..=i32::MAX / 4).contains(&value)
}

#[derive(Serialize, Deserialize)]
pub(crate) enum Last {
    #[serde(deserialize_with = "checked")]
    Fleet(Box<crate::view::Saved>),
    #[serde(deserialize_with = "checked")]
    Storage(crate::storage::Saved),
    #[serde(deserialize_with = "checked")]
    Backups(crate::backups::Saved),
    #[serde(deserialize_with = "checked")]
    Notes(crate::notes::Saved),
    #[serde(deserialize_with = "checked")]
    Ai(Box<crate::ai::Saved>),
    #[serde(deserialize_with = "checked")]
    Settings(crate::settings::Saved),
    #[serde(deserialize_with = "checked")]
    Forge(crate::forge::Saved),
    #[serde(deserialize_with = "checked")]
    Maintenance(crate::maintenance::Saved),
    Code,
    Browser,
    Bots,
    Home,
    Activity,
    Page(String),
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
pub(super) enum Session {
    Split { panes: Box<[Last; 2]>, right: bool, ratio: u16 },
    Single(Box<Last>),
}

impl Shell {
    fn snapshot(&mut self, restarting: bool) -> Last {
        if self.route.page == Page::LocalModels && (restarting || self.panes.other.is_some()) {
            Last::Page(self.route.page.entry().id.into())
        } else {
            (self.route.page.entry().snapshot)(self)
        }
    }

    fn session(&mut self, restarting: bool) -> Session {
        let active = self.snapshot(restarting);
        match self.with_other(|s| s.snapshot(restarting)) {
            Some(other) => Session::Split {
                panes: Box::new([active, other]),
                right: self.panes.right,
                ratio: self.panes.ratio.unwrap_or(500),
            },
            None => Session::Single(Box::new(active)),
        }
    }

    pub fn save_on_quit(&mut self) {
        let Some(binding) = self.binding.take() else { return };
        if self.login.is_some() || !self.settings.prefs().instant_open || !self.settings.prefs().resume {
            return;
        }
        let last = self.session(false);
        let _ = binding.save(&self.base, &last);
    }

    fn restore_page(&mut self, last: Last) -> Page {
        let screens = &mut self.screens;
        match last {
            Last::Fleet(saved) => {
                screens.fleet.restore(*saved);
                screens.fleet.page
            }
            Last::Storage(saved) => {
                screens.storage.restore(saved);
                Page::Storage
            }
            Last::Backups(saved) => {
                screens.backups.restore(saved);
                Page::Backups
            }
            Last::Notes(saved) => {
                screens.notes.restore(saved);
                Page::Notes
            }
            Last::Ai(saved) => {
                screens.ai.restore(*saved);
                Page::Agents
            }
            Last::Settings(saved) => {
                self.settings.restore(saved);
                Page::Settings
            }
            Last::Forge(saved) => {
                screens.forge.restore(saved);
                Page::Forge
            }
            Last::Maintenance(saved) => {
                screens.maintenance.restore(saved);
                Page::Maintenance
            }
            // Selecting Code would launch it. Leave that to a real click.
            Last::Code => Page::Code,
            Last::Browser => Page::Browser,
            Last::Bots => Page::Bots,
            Last::Home => Page::Home,
            Last::Activity => Page::Activity,
            Last::Page(id) => {
                mods::PAGES.iter().find(|e| e.id == id && e.page.enabled()).map_or(Page::Hosts, |e| e.page)
            }
        }
    }

    fn restore_session(&mut self, session: Session) {
        let (active, other) = match session {
            Session::Single(page) => (*page, None),
            Session::Split { panes, right, ratio } => {
                self.panes.right = right;
                self.panes.ratio = Some(ratio.clamp(100, 900));
                let [a, b] = *panes;
                (a, Some(b))
            }
        };
        let page = self.restore_page(active);
        if !page.enabled() {
            self.screens = Screens::default();
            self.route = Page::Hosts.into();
            return;
        }
        self.route = page.into();
        if let Some(other) = other {
            let fleet =
                (page.fleet() && matches!(other, Last::Fleet(_))).then(|| std::mem::take(&mut self.screens.fleet));
            let second = self.restore_page(other);
            if let Some(active) = fleet {
                self.panes.fleet = Some(Box::new(std::mem::replace(&mut self.screens.fleet, active)));
            }
            if second.enabled() && second != page && page != Page::Settings && second != Page::Settings {
                self.panes.other = Some(panes::Pane::new(second));
                self.host.browser.single_pane(true);
            } else {
                self.panes.fleet = None;
            }
        }
        let home = page == Page::Home || self.other_page() == Some(Page::Home);
        if home {
            self.screens.home.load_pins(self.settings.home_pins());
        }
        self.chrome.home = home || matches!(&self.screens.fleet.data, Some(Ok(fleet)) if fleet.status.home);
        self.chrome.local_models = page == Page::LocalModels || self.other_page() == Some(Page::LocalModels);
        if page == Page::Browser || self.other_page() == Some(Page::Browser) {
            // Paint tabs now. Starting either profile waits for session verification.
            self.host.select(guest::Page::Browser, &self.base, false);
        }
    }

    pub(super) fn restore(&mut self, binding: hub::Binding, session: Session) {
        self.binding = Some(binding);
        self.login = None;
        self.focus(false);
        self.restore_session(session);
    }

    fn resume_page(&mut self, restarting: bool) {
        match self.route.page {
            Page::Code if restarting || self.panes.other.is_some() => self.enter_route(true, false),
            Page::Browser => {
                self.host.pane_focus(Page::Browser, false);
                self.host.enter("");
            }
            Page::Code | Page::Bots => {}
            _ => {
                self.refresh_at = Some(Instant::now());
                self.refresh();
            }
        }
    }

    fn refresh_restored(&mut self, restarting: bool) {
        self.with_other(|s| s.resume_page(restarting));
        self.resume_page(restarting);
        if self.panes.other.is_some() {
            self.host.pane_focus(self.route.page, self.focused);
        }
        // A direct restore bypasses Fleet, which normally discovers the Home rail item.
        if !self.fleet() && self.route.page != Page::Home {
            self.worker.send(&self.resume_scope, Job::Request("GET", "/api/status".into(), Value::Null));
        }
    }

    pub(super) fn resume_reply(&mut self, result: Result<Option<hub::Binding>, Failure>) {
        match result {
            Ok(binding) if binding == self.binding && binding.is_some() => {
                self.resuming = false;
                self.refresh_restored(false);
            }
            Err(Failure::Unreachable | Failure::Unavailable) => {
                self.retry_at = Some(Instant::now() + Duration::from_secs(10));
            }
            _ => self.sign_out(true),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ai::Ai, view::View};
    use serde_json::json;

    #[test]
    fn layout_roundtrip_keeps_focus_width_and_legacy_sessions() {
        let config = Config { root: std::env::temp_dir(), hub: String::new(), code: None, bots: None, stdin: false };
        let mut s = Shell::new(config, std::sync::Arc::new(|_| true));
        s.route = Page::Notes.into();
        s.panes.other = Some(panes::Pane::new(Page::Home));
        s.panes.right = true;
        s.panes.ratio = Some(603);
        let json = serde_json::to_vec(&s.session(false)).unwrap();
        s.panes = Default::default();
        s.route = Page::Hosts.into();
        s.restore_session(serde_json::from_slice(&json).unwrap());
        assert_eq!(s.route.page, Page::Notes);
        assert_eq!(s.other_page(), Some(Page::Home));
        assert!(s.panes.right && s.chrome.home);
        assert_eq!(s.panes.ratio, Some(603));
        let old = serde_json::to_value(Last::Browser).unwrap();
        assert!(
            matches!(serde_json::from_value::<Session>(old).unwrap(),Session::Single(page) if matches!(*page,Last::Browser))
        );
    }

    #[test]
    fn cached_usage_indices_must_fit_the_controls() {
        let mut ai = Ai::default();
        let saved = serde_json::to_value(Last::Ai(Box::new(ai.save()))).unwrap();
        for (field, value) in [("period", 4), ("metric", 3), ("board", 3)] {
            let mut input = saved.clone();
            input["Ai"]["usage"][field] = json!(value);
            assert!(serde_json::from_value::<Last>(input).is_err(), "{field}");
        }
    }

    #[test]
    fn cached_history_must_be_safe_to_bin() {
        let saved = serde_json::to_value(Last::Fleet(Box::new(View::default().save()))).unwrap();
        for (from, to, interval) in [(1, 1, 1), (3, 1, 1), (0, 1, 0)] {
            let mut input = saved.clone();
            input["Fleet"]["data"] = json!({"status":{"generated_at":1,"hosts":[],"guests":[],"storage":[],"alerts":[]},
              "history":{"from":from,"to":to,"interval_secs":interval,"hosts":[]}});
            assert!(serde_json::from_value::<Last>(input).is_err(), "{from}..{to} step {interval}");
        }
    }
}
