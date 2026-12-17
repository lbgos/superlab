use super::*;

// The hub reads the publisher after 3s, then 12s later. Only fetch its cached view.
const FIRST: Duration = Duration::from_secs(4);
const LAST: Duration = Duration::from_secs(16);
const COOLDOWN: Duration = Duration::from_secs(60);
const ALL: &str = "all"; // Account ids are 24 lowercase hex digits.

pub(super) struct Check {
    since: Instant,
    state: State,
    // Refresh-all can advance the snapshot timestamp without reading any account.
    waiting: BTreeMap<String, (String, Option<u64>)>,
    total: usize,
}

#[derive(Clone, Copy)]
enum State {
    First,
    Last,
    Done(&'static str, u32),
}

impl Check {
    fn due(&self) -> Instant {
        self.since
            + match self.state {
                State::First => FIRST,
                State::Last => LAST,
                State::Done(..) => COOLDOWN,
            }
    }
}

impl Snapshot {
    fn account(&self, id: &str) -> Option<&Account> {
        self.accounts.iter().find(|a| a.id == id)
    }
}

impl Check {
    // Compare against the request, even if a loading reply omitted the last timestamp.
    fn observe(&mut self, new: &Snapshot, id: &str) -> Option<State> {
        if id == ALL {
            self.waiting.retain(|key, (_, before)| {
                new.account(key).is_none_or(|a| a.status != "ok" || a.updated_at <= *before)
            });
            return (self.total > 0 && self.waiting.is_empty()).then_some(State::Done("New readings received", SUB));
        }
        let Some(account) = new.account(id) else {
            return Some(State::Done("Account unavailable", WARN));
        };
        let (status, updated) = self.waiting.get(id)?;
        if account.updated_at <= *updated && account.status == *status {
            return None;
        }
        match account.status.as_str() {
            "ok" if account.updated_at > *updated => Some(State::Done("New account data received", SUB)),
            "ok" => Some(State::Done("Account status changed", SUB)),
            "error" | "stale" => Some(State::Done("Could not refresh account data", WARN)),
            _ => None,
        }
    }
}

impl Quotas {
    pub fn enter(&mut self, now: Instant) {
        self.initial = Some((now + FIRST, now + LAST));
    }

    pub fn interrupt(&mut self) {
        self.reading = false;
        self.initial = None;
        // A route change discards the reply, but the hub may already have accepted the POST.
        self.refreshed(0, Value::Null, Instant::now());
    }

    pub fn read(&mut self) -> Option<Effect> {
        if self.reading || self.posting.is_some() {
            return None;
        }
        self.reading = true;
        Some(Effect::Get(QUOTAS.into()))
    }

    pub fn deadline(&self) -> Option<Instant> {
        if self.reading || self.posting.is_some() {
            return None;
        }
        self.checks.values().map(Check::due).chain(self.initial.map(|(due, _)| due)).min()
    }

    pub fn update(&mut self, status: u16, body: Value, now: Instant) {
        self.reading = false;
        let result = match status {
            200 => serde_json::from_value::<Snapshot>(body).map_err(|_| "Invalid quota response".into()),
            404 => Err("Quotas are not configured".into()),
            _ => Err(failure(status)),
        };
        let loading = result.as_ref().is_ok_and(|s| s.updated_at.is_none() && s.error.is_none());
        self.initial = self
            .initial
            .and_then(|(due, last)| (loading && now < last).then_some((if now >= due { last } else { due }, last)));
        let next = match result {
            Ok(snapshot) => Some(snapshot),
            Err(error) => {
                self.feed.failure = Some(error);
                None
            }
        };
        let usable = next.as_ref().filter(|s| s.updated_at.is_some() && s.error.is_none());
        self.checks.retain(|id, check| {
            if now >= check.since + COOLDOWN {
                return false;
            }
            if !matches!(check.state, State::Done(..)) {
                if let Some(state) = usable.and_then(|new| check.observe(new, id)) {
                    check.state = state;
                } else if now >= check.since + LAST {
                    check.state = if id == ALL && check.total > check.waiting.len() {
                        State::Done("Only some accounts reported new data", WARN)
                    } else if usable.is_some() {
                        State::Done("No new data reported", WARN)
                    } else {
                        State::Done("Could not verify the refresh", WARN)
                    };
                } else if now >= check.since + FIRST {
                    check.state = State::Last;
                }
            }
            true
        });
        if let Some(data) = next {
            if data.updated_at.is_none() {
                self.feed.failure =
                    data.error.or_else(|| self.feed.data.as_ref().map(|_| "Waiting for a snapshot".into()));
                return;
            }
            if !data.accounts.iter().any(|a| a.provider == self.provider) {
                self.provider.clear();
            }
            self.cached = false;
            self.feed.data = Some(data);
            self.feed.failure = None;
        }
    }

    pub(super) fn refreshing(&self) -> bool {
        self.posting.is_some() || self.checks.values().any(|c| !matches!(c.state, State::Done(..)))
    }

    pub(super) fn pending(&self, id: &str) -> bool {
        self.posting.as_deref() == Some(id)
            || self.checks.values().any(|c| !matches!(c.state, State::Done(..)) && c.waiting.contains_key(id))
    }

    pub(super) fn ready(&self, id: &str) -> bool {
        !self.cached
            && !self.reading
            && self.posting.is_none()
            && self.feed.failure.is_none()
            && !self.checks.contains_key(ALL)
            && !self.checks.contains_key(id)
    }

    pub(super) fn label(&self, id: &str) -> &'static str {
        if self.posting.as_deref() == Some(id) {
            "Sending…"
        } else if let Some(check) = self.checks.get(id) {
            if matches!(check.state, State::Done(..)) { "Cooldown" } else { "Checking…" }
        } else if id == ALL {
            "Refresh all"
        } else {
            "Refresh"
        }
    }

    // Keep the latest result visible when sorting moves its row below the fold.
    pub(super) fn latest(&self) -> Option<&str> {
        self.posting
            .as_deref()
            .or_else(|| self.checks.iter().max_by_key(|(_, check)| check.since).map(|(id, _)| id.as_str()))
    }

    pub(super) fn feedback(&self, p: &mut Page, id: &str) {
        let (msg, ink) = if self.posting.as_deref() == Some(id) {
            ("Requesting refresh…", SUB)
        } else if let Some(check) = self.checks.get(id) {
            let (msg, ink) = match check.state {
                State::Done(msg, ink) => (msg, ink),
                _ => ("Refresh requested", SUB),
            };
            if id == ALL && check.total > 0 {
                let fresh = check.total - check.waiting.len();
                p.note(&format!("{msg} · {fresh} of {} new readings", check.total), ink);
                return;
            }
            (msg, ink)
        } else {
            return;
        };
        if let Some(a) = self.feed.data.as_ref().and_then(|s| s.account(id)) {
            p.note(&format!("{} · {msg}", a.label), ink);
        } else {
            p.note(msg, ink);
        }
    }

    pub fn request(&mut self, id: Option<String>) -> Option<Effect> {
        let snapshot = self.feed.data.as_ref()?;
        let target = id.as_deref().unwrap_or(ALL);
        let allowed =
            id.as_deref().map_or(snapshot.can_refresh_all, |key| snapshot.account(key).is_some_and(|a| a.can_refresh));
        if !allowed || !self.ready(target) || snapshot.updated_at.is_none() {
            return None;
        }
        self.posting = Some(target.to_owned());
        Some(Effect::Post(REFRESH.into(), id.map_or(json!({}), |id| json!({"id":id}))))
    }

    pub fn refreshed(&mut self, status: u16, body: Value, now: Instant) {
        let Some(id) = self.posting.take() else { return };
        let state = match status {
            202 if body["status"] == "requested" => State::First,
            429 => State::Done("Rate limited. Try again in a minute.", WARN),
            409 => State::Done("Refresh unavailable", WARN),
            404 => State::Done("Quota source unavailable", WARN),
            0 => State::Done("Refresh unconfirmed.", WARN),
            _ => State::Done("Refresh request failed", critical()),
        };
        let mut waiting = BTreeMap::new();
        if matches!(state, State::First)
            && let Some(snapshot) = &self.feed.data
        {
            for a in snapshot.accounts.iter().filter(|a| a.can_refresh && (id == ALL || a.id == id)) {
                waiting.insert(a.id.clone(), (a.status.clone(), a.updated_at));
            }
        }
        self.checks.insert(id, Check { since: now, state, total: waiting.len(), waiting });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "111111111111111111111111";
    const B: &str = "222222222222222222222222";

    fn view(t: u64) -> Value {
        json!({"updated_at":t, "can_refresh_all":true, "stale":false, "accounts":[
            {"id":A,"label":"Claude 111111","provider":"claude","status":"ok","updated_at":50,
             "can_refresh":true,"can_reset":false,"windows":[{"label":"Weekly","remaining_pct":20.5}]},
            {"id":B,"label":"Codex 222222","provider":"codex","status":"loading","can_refresh":true,
             "can_reset":false,"windows":[]}
        ]})
    }

    #[test]
    fn cached_quota_does_not_post() {
        let mut q = Quotas::default();
        let at = Instant::now();
        q.update(200, view(100), at);
        q.cached = true;
        assert!(q.request(Some(A.into())).is_none());
        assert!(q.request(None).is_none());
        q.update(200, view(101), at);
        assert!(matches!(q.request(Some(A.into())), Some(Effect::Post(..))));
    }

    #[test]
    fn initial_view_failure_empty_and_stale_cache_are_distinct() {
        let now = Instant::now();
        let mut q = Quotas::default();
        q.enter(now);
        let mut blank = json!({"accounts":[],"stale":true,"can_refresh_all":false});
        q.update(200, blank.clone(), now);
        assert!(q.feed.data.is_none() && q.feed.failure.is_none());
        assert_eq!(q.deadline(), Some(now + FIRST));
        q.update(200, blank.clone(), now + FIRST);
        assert_eq!(q.deadline(), Some(now + LAST));
        blank["error"] = json!("Quota snapshot unavailable");
        q.update(200, blank.clone(), now + LAST);
        assert!(q.feed.data.is_none() && q.feed.failure.is_some() && q.deadline().is_none());
        q.update(200, json!({"updated_at":10,"accounts":[],"stale":false,"can_refresh_all":false}), now);
        assert!(q.feed.data.as_ref().unwrap().accounts.is_empty() && q.feed.failure.is_none());
        let mut snapshot = view(100);
        snapshot["stale"] = json!(true);
        snapshot["error"] = blank["error"].clone();
        q.update(200, snapshot, now);
        q.update(200, blank, now);
        q.update(502, Value::Null, now);
        let cached = q.feed.data.as_ref().unwrap();
        assert!(cached.stale && cached.error.is_some() && q.feed.failure.is_some());
        assert_eq!(cached.accounts[0].windows[0].pct(), Some(20.5));
        assert!(q.request(None).is_none());
    }

    #[test]
    fn accepted_refresh_observes_only_its_account_and_never_reposts() {
        let at = Instant::now();
        let mut q = Quotas::default();
        q.update(200, view(100), at);
        assert!(
            matches!(q.request(Some(A.into())),Some(Effect::Post(path,body)) if path==REFRESH && body==json!({"id":A}))
        );
        assert!(q.request(Some(B.into())).is_none());
        q.refreshed(202, json!({"status":"requested"}), at);
        assert_eq!(q.deadline(), Some(at + FIRST));
        assert!(q.request(Some(A.into())).is_none() && q.ready(B));
        assert!(matches!(q.read(), Some(Effect::Get(path)) if path==QUOTAS));
        assert!(q.deadline().is_none() && q.read().is_none());
        q.update(200, view(101), at + FIRST);
        assert_eq!(q.deadline(), Some(at + LAST));
        q.update(200, view(102), at + LAST);
        assert!(matches!(q.checks[A].state, State::Done("No new data reported", WARN)));
        assert_eq!(q.deadline(), Some(at + COOLDOWN));
        q.update(200, view(102), at + COOLDOWN);
        assert!(q.deadline().is_none() && q.ready(A));
    }

    #[test]
    fn loading_cannot_make_an_old_timestamp_look_new() {
        let at = Instant::now();
        let mut q = Quotas::default();
        q.update(200, view(100), at);
        q.request(Some(A.into())).unwrap();
        q.refreshed(202, json!({"status":"requested"}), at);
        let mut loading = view(101);
        loading["accounts"][0]["status"] = json!("loading");
        loading["accounts"][0]["updated_at"] = Value::Null;
        q.update(200, loading, at + FIRST);
        q.update(200, view(102), at + LAST);
        assert!(matches!(q.checks[A].state, State::Done("No new data reported", WARN)));
    }

    #[test]
    fn partial_refresh_all_stays_pending_until_the_final_check() {
        let at = Instant::now();
        let mut q = Quotas::default();
        q.update(200, view(100), at);
        q.request(None).unwrap();
        assert!(q.refreshing());
        q.refreshed(202, json!({"status":"requested"}), at);
        let mut partial = view(101);
        partial["accounts"][0]["updated_at"] = json!(101);
        q.update(200, partial.clone(), at + FIRST);
        assert!(q.refreshing() && !q.pending(A) && q.pending(B));
        assert_eq!(q.deadline(), Some(at + LAST));
        q.update(200, partial, at + LAST);
        assert!(!q.refreshing());
        assert!(matches!(q.checks[ALL].state, State::Done("Only some accounts reported new data", WARN)));
    }

    #[test]
    fn changed_status_ends_checks_and_rate_limit_blocks_only_its_target() {
        let at = Instant::now();
        let mut q = Quotas::default();
        q.update(200, view(100), at);
        q.request(Some(A.into())).unwrap();
        q.refreshed(429, Value::Null, at);
        assert!(!q.ready(A) && q.ready(B));
        assert_eq!(q.deadline(), Some(at + COOLDOWN));
        q.request(Some(B.into())).unwrap();
        q.refreshed(202, json!({"status":"requested"}), at);
        let mut snapshot = view(100);
        snapshot["accounts"][1]["status"] = json!("error");
        q.update(200, snapshot, at + FIRST);
        assert!(matches!(q.checks[B].state, State::Done(_, WARN)));
        assert_eq!(q.deadline(), Some(at + COOLDOWN));
        q.request(None).unwrap();
        q.refreshed(202, json!({"status":"requested"}), at + FIRST);
        q.update(200, view(101), at + FIRST + FIRST);
        assert!(matches!(q.checks[ALL].state, State::Last));
        let mut fresh = view(102);
        for a in fresh["accounts"].as_array_mut().unwrap() {
            a["status"] = json!("ok");
            a["updated_at"] = json!(102);
        }
        q.update(200, fresh, at + FIRST + LAST);
        assert!(matches!(q.checks[ALL].state, State::Done(_, SUB)));
        q.update(200, view(101), at + COOLDOWN);
        assert!(!q.ready(A) && !q.ready(B));
    }
}
