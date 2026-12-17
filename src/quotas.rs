//! Provider quota accounts from the CLIProxy quota publisher in a Proxmox container. The
//! publisher writes a sanitized `/run/cliproxy-quota/snapshot.json` (0600 in a 0700 directory)
//! every five minutes and after a refresh, and takes refresh requests as one datagram on
//! `/run/cliproxy-quota/refresh.sock`: `all` or a 24-hex account id, no reply.
//!
//! The hub reaches both with two fixed `pct exec` commands over the paced SSH path: the
//! collector round reads the snapshot, and `POST /api/quotas/refresh` sends one datagram, then
//! reads again shortly after. No credential, management endpoint or upstream text is touched.
//! Every field is re-validated into an allowlisted DTO: provider, id, status and error come from
//! fixed sets, labels are rebuilt, numbers and timestamps are range-checked.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Result, anyhow, ensure};
use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::Notify;

use crate::fleet::{self, SshRound};
use crate::status::{Entry, Monitor};
use crate::{ApiError, AppState, now};

/// Matches the publisher: an account refreshed less than this long ago ignores a new request.
pub const COOLDOWN_SECS: u64 = 60;
/// The publisher writes at least every five minutes; older snapshots mean it stopped.
const PUBLISHER_MAX_AGE: u64 = 15 * 60;
/// Reads after an accepted refresh: a single account takes about a second, all of them longer.
const FOLLOW_UPS: [Duration; 2] = [Duration::from_secs(3), Duration::from_secs(12)];
const SEND_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_SNAPSHOT_BYTES: usize = 256 * 1024;
const MAX_ACCOUNTS: usize = 64;
const MAX_ITEMS: usize = 32;
const MAX_TEXT: usize = 48;
/// 2100-01-01; later timestamps are dropped.
const MAX_TS: i64 = 4_102_444_800;
const ALL: &str = "all";
const ID_LEN: usize = 24;
const ACCOUNT_ERRORS: [&str; 4] =
    ["Quota unavailable", "Sign-in required", "Sign-in or permission required", "Rate limited"];
const UNITS: [&str; 6] = ["credits", "USD", "EUR", "GBP", "tokens", "requests"];
const SNAPSHOT_UNAVAILABLE: &str = "Quota snapshot unavailable";

/// The publisher creates the directory, snapshot and socket as one user, so each must be owned by
/// the directory's owner. `stat` without `-L` reports a symlink as such.
const READ_SCRIPT: &str = r#"d=/run/cliproxy-quota; f=$d/snapshot.json; s=$(stat -c %a:%F:%u "$d") && u=${s##*:} && [ "$s" = "700:directory:$u" ] && [ "$(stat -c %a:%F:%h:%u "$f")" = "600:regular file:1:$u" ] && exec head -c 262145 "$f""#;
/// The target arrives on stdin, so the command line never carries request data. The publisher
/// makes the socket 0600.
const SEND_SCRIPT: &str = r#"import os,socket,stat,sys;t=sys.stdin.buffer.read(26);d="/run/cliproxy-quota";p=d+"/refresh.sock";s=os.lstat(d);k=os.lstat(p);ok=(t==b"all" or (len(t)==24 and set(t)<=set(b"0123456789abcdef"))) and stat.S_ISDIR(s.st_mode) and stat.S_IMODE(s.st_mode)==0o700 and stat.S_ISSOCK(k.st_mode) and stat.S_IMODE(k.st_mode)==0o600 and k.st_uid==s.st_uid;ok or sys.exit(3);socket.socket(socket.AF_UNIX,socket.SOCK_DGRAM).sendto(t,p)"#;

/// SSH alias of the Proxmox host and the CTID of the CLIProxy container.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuotaSsh {
    pub ssh_alias: String,
    pub ctid: u32,
}

impl QuotaSsh {
    pub fn validate(&self) -> Result<()> {
        ensure!(fleet::valid_alias(&self.ssh_alias), "quotas: invalid ssh alias");
        ensure!((100..=999_999_999).contains(&self.ctid), "quotas: CTID must be 100-999999999");
        Ok(())
    }

    fn read_command(&self) -> String {
        format!("pct exec {} -- sh -c '{READ_SCRIPT}'", self.ctid)
    }

    fn send_command(&self) -> String {
        format!("pct exec {} -- python3 -I -c '{SEND_SCRIPT}'", self.ctid)
    }

    fn run(&self, remote: &str, input: &[u8], round: &SshRound) -> Result<String> {
        self.validate()?;
        // stderr stays private: it can name hosts, users and paths.
        let o = round.run(input, |timeout| fleet::ssh_command(&self.ssh_alias, None, timeout, remote))?;
        ensure!(!o.timed_out, "timed out");
        ensure!(!o.truncated, "output too large");
        ensure!(o.exit_code == Some(0), "exit status {:?}", o.exit_code);
        Ok(o.stdout)
    }

    pub(crate) fn fetch(&self, round: &SshRound) -> Result<Snapshot> {
        let out = self.run(&self.read_command(), b"", round).map_err(|e| anyhow!("quota snapshot read: {e}"))?;
        parse(&out)
    }

    /// Sends one refresh datagram. The publisher works asynchronously and never replies.
    fn request(&self, target: &str, round: &SshRound) -> Result<()> {
        ensure!(valid_target(target), "invalid refresh target");
        let out =
            self.run(&self.send_command(), target.as_bytes(), round).map_err(|e| anyhow!("quota refresh: {e}"))?;
        ensure!(out.is_empty(), "quota refresh: unexpected output");
        Ok(())
    }
}

fn valid_id(s: &str) -> bool {
    s.len() == ID_LEN && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn valid_target(s: &str) -> bool {
    s == ALL || valid_id(s)
}

// ---------------------------------------------------------------------------
// Publisher schema (input). Unknown fields are ignored and never forwarded; a field of the
// wrong type rejects the snapshot.

#[derive(Deserialize)]
struct RawSnapshot {
    accounts: Vec<RawAccount>,
    updated_at: i64,
    #[serde(default)]
    stale: bool,
    #[serde(default)]
    can_refresh_all: bool,
}

#[derive(Deserialize)]
struct RawAccount {
    id: String,
    provider: String,
    #[serde(default)]
    plan: String,
    status: String,
    #[serde(default)]
    error: String,
    #[serde(default)]
    updated_at: i64,
    #[serde(default)]
    renewal_at: i64,
    credits: Option<f64>,
    resets_remaining: Option<i64>,
    #[serde(default)]
    manual_resets: Vec<RawReset>,
    extra_usage: Option<RawExtra>,
    #[serde(default)]
    model_count: i64,
    #[serde(default)]
    windows: Vec<RawWindow>,
    #[serde(default)]
    can_refresh: bool,
}

#[derive(Deserialize)]
struct RawReset {
    label: String,
    expires_at: i64,
}

#[derive(Deserialize)]
struct RawExtra {
    enabled: bool,
    spent: Option<f64>,
    limit: Option<f64>,
    #[serde(default)]
    unit: String,
}

#[derive(Deserialize)]
struct RawWindow {
    label: String,
    remaining_pct: Option<f64>,
    #[serde(default)]
    resets_at: i64,
    remaining: Option<f64>,
    limit: Option<f64>,
    #[serde(default)]
    unit: String,
}

// ---------------------------------------------------------------------------
// DTO (output)

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Provider {
    Claude,
    Codex,
    Mistral,
    OpencodeGo,
}

impl Provider {
    fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "claude" => Self::Claude,
            "codex" => Self::Codex,
            "mistral" => Self::Mistral,
            "opencode-go" => Self::OpencodeGo,
            _ => return None,
        })
    }

    fn name(self) -> &'static str {
        match self {
            Self::Claude => "Claude",
            Self::Codex => "Codex",
            Self::Mistral => "Mistral",
            Self::OpencodeGo => "OpenCode Go",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Ok,
    Error,
    Stale,
    Loading,
}

impl Status {
    fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "ok" => Self::Ok,
            "error" => Self::Error,
            "stale" => Self::Stale,
            "loading" => Self::Loading,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Reset {
    pub label: String,
    pub expires_at: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Extra {
    pub enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spent: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unit: Option<&'static str>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Window {
    pub label: String,
    /// Percent remaining, 0-100.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remaining_pct: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remaining: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unit: Option<&'static str>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Account {
    /// Opaque publisher id: 24 lowercase hex.
    pub id: String,
    pub provider: Provider,
    /// Provider name and the id prefix, rebuilt here.
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    pub status: Status,
    /// One of the publisher's fixed failure phrases.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub renewal_at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credits: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resets_remaining: Option<u64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub manual_resets: Vec<Reset>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extra_usage: Option<Extra>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_count: Option<u64>,
    pub windows: Vec<Window>,
    pub can_refresh: bool,
    /// Resets are never offered.
    pub can_reset: bool,
}

/// A validated publisher snapshot, as cached.
#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    pub accounts: Vec<Account>,
    /// When the publisher wrote it.
    pub updated_at: u64,
    /// The publisher shows at least one account's last good data after a failure.
    pub stale: bool,
    pub can_refresh_all: bool,
}

fn ts(t: i64) -> Option<u64> {
    (1..=MAX_TS).contains(&t).then_some(t as u64)
}

fn amount(n: Option<f64>) -> Option<f64> {
    n.filter(|n| n.is_finite() && *n >= 0.0)
}

fn unit(s: &str) -> Option<&'static str> {
    UNITS.into_iter().find(|u| *u == s)
}

/// Publisher labels and plans are fixed English phrases; anything else is masked.
fn text(s: &str) -> Option<String> {
    let s: String = s
        .trim()
        .chars()
        .take(MAX_TEXT)
        .map(|c| if c.is_ascii_alphanumeric() || " .-:/+()%#×·".contains(c) { c } else { '_' })
        .collect();
    (!s.is_empty()).then_some(s)
}

fn account(r: RawAccount) -> Option<Account> {
    let provider = Provider::parse(&r.provider)?;
    let status = Status::parse(&r.status)?;
    if !valid_id(&r.id) {
        return None;
    }
    let error = matches!(status, Status::Error | Status::Stale)
        .then(|| ACCOUNT_ERRORS.into_iter().find(|e| *e == r.error).unwrap_or(ACCOUNT_ERRORS[0]));
    let manual_resets = r
        .manual_resets
        .into_iter()
        .filter_map(|m| Some(Reset { label: text(&m.label)?, expires_at: ts(m.expires_at)? }))
        .take(MAX_ITEMS)
        .collect();
    let windows = r
        .windows
        .into_iter()
        .filter_map(|w| {
            Some(Window {
                label: text(&w.label)?,
                remaining_pct: w.remaining_pct.filter(|p| p.is_finite()).map(|p| p.clamp(0.0, 100.0)),
                resets_at: ts(w.resets_at),
                remaining: amount(w.remaining),
                limit: amount(w.limit),
                unit: unit(&w.unit),
            })
        })
        .take(MAX_ITEMS)
        .collect();
    Some(Account {
        label: format!("{} {}", provider.name(), &r.id[..6]),
        id: r.id,
        provider,
        plan: text(&r.plan),
        status,
        error,
        updated_at: ts(r.updated_at),
        renewal_at: ts(r.renewal_at),
        credits: amount(r.credits),
        resets_remaining: r.resets_remaining.filter(|n| (0..=1_000_000).contains(n)).map(|n| n as u64),
        manual_resets,
        extra_usage: r.extra_usage.map(|e| Extra {
            enabled: e.enabled,
            spent: amount(e.spent),
            limit: amount(e.limit),
            unit: unit(&e.unit),
        }),
        model_count: (1..=1_000_000).contains(&r.model_count).then_some(r.model_count as u64),
        windows,
        can_refresh: r.can_refresh,
        can_reset: false,
    })
}

/// Parses publisher output. Errors never echo its contents. Accounts with an unknown provider or
/// status, or a malformed or repeated id, are dropped.
pub fn parse(out: &str) -> Result<Snapshot> {
    ensure!(out.len() <= MAX_SNAPSHOT_BYTES, "quota snapshot too large");
    let raw: RawSnapshot = serde_json::from_str(out).map_err(|_| anyhow!("quota snapshot is not publisher JSON"))?;
    ensure!(raw.accounts.len() <= MAX_ACCOUNTS, "quota snapshot has more than {MAX_ACCOUNTS} accounts");
    let updated_at = ts(raw.updated_at).ok_or_else(|| anyhow!("quota snapshot has no valid time"))?;
    let mut accounts: Vec<Account> = Vec::with_capacity(raw.accounts.len());
    for a in raw.accounts.into_iter().filter_map(account) {
        if !accounts.iter().any(|b| b.id == a.id) {
            accounts.push(a);
        }
    }
    Ok(Snapshot { accounts, updated_at, stale: raw.stale, can_refresh_all: raw.can_refresh_all })
}

/// Records a read that started at `at`, keeping the newer snapshot when reads overlap.
pub(crate) fn store(e: &mut Entry<Snapshot>, at: u64, result: Result<Snapshot, String>) {
    if e.ok_at.is_some_and(|t| t > at) {
        return;
    }
    e.attempt_at = Some(at);
    match result {
        Ok(s) => {
            if e.data.as_ref().is_none_or(|old| s.updated_at >= old.updated_at) {
                e.data = Some(s);
            }
            e.ok_at = Some(at);
            e.error = None;
        }
        Err(err) => e.error = Some(err),
    }
}

// ---------------------------------------------------------------------------
// Refresh requests

/// Hub-side refresh state: one send at a time, cooldowns and the follow-up reader's wake-up.
#[derive(Default)]
pub struct Refresher {
    /// Target (`all` or an id) to when its last request was accepted.
    requested: Mutex<HashMap<String, u64>>,
    busy: AtomicBool,
    wake: Notify,
}

impl Refresher {
    fn requested(&self) -> HashMap<String, u64> {
        self.requested.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn mark(&self, target: &str, at: u64) {
        let mut map = self.requested.lock().unwrap_or_else(|e| e.into_inner());
        map.retain(|_, t| at < *t + COOLDOWN_SECS);
        map.insert(target.to_owned(), at);
    }
}

/// `id: None` asks about `all`. A request for all also cools every account, since the publisher
/// refreshes each of them.
fn cooling(requested: &HashMap<String, u64>, id: Option<&str>, updated_at: Option<u64>, now: u64) -> bool {
    let recent = |t: Option<&u64>| t.is_some_and(|t| now < t + COOLDOWN_SECS);
    recent(requested.get(ALL))
        || id.is_some_and(|id| recent(requested.get(id)))
        || updated_at.is_some_and(|t| now < t + COOLDOWN_SECS)
}

/// Reads the snapshot shortly after each accepted refresh. Requests that arrive meanwhile are
/// coalesced into one more pass, so reads stay bounded however often refresh is pressed.
pub(crate) async fn follow(m: Arc<Monitor>) {
    let Some(cfg) = m.settings.quotas.clone() else { return };
    let timeout = Duration::from_secs(m.settings.host_timeout_secs);
    loop {
        m.quota.wake.notified().await;
        for delay in FOLLOW_UPS {
            tokio::time::sleep(delay).await;
            let (at, cfg) = (now(), cfg.clone());
            let r = tokio::task::spawn_blocking(move || cfg.fetch(&SshRound::new(timeout, 1))).await;
            let r = r.map_err(|e| e.to_string()).and_then(|r| r.map_err(|e| format!("{e:#}")));
            store(&mut m.cache.write().unwrap_or_else(|e| e.into_inner()).quotas, at, r);
        }
    }
}

// ---------------------------------------------------------------------------
// HTTP

#[derive(Debug, Serialize)]
pub struct View {
    pub accounts: Vec<Account>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<u64>,
    pub stale: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<&'static str>,
    pub can_refresh_all: bool,
}

pub fn view(e: &Entry<Snapshot>, r: &Refresher, now: u64, max_age: u64) -> View {
    let error = e.error.as_ref().map(|_| SNAPSHOT_UNAVAILABLE);
    let Some(s) = &e.data else {
        return View { accounts: Vec::new(), updated_at: None, stale: true, error, can_refresh_all: false };
    };
    let busy = r.busy.load(Ordering::Acquire);
    let requested = r.requested();
    let old = now.saturating_sub(s.updated_at) > PUBLISHER_MAX_AGE;
    let accounts: Vec<Account> = s
        .accounts
        .iter()
        .cloned()
        .map(|mut a| {
            if old && a.status == Status::Ok {
                a.status = Status::Stale;
            }
            a.can_refresh = a.can_refresh && !busy && !cooling(&requested, Some(&a.id), a.updated_at, now);
            a
        })
        .collect();
    View {
        stale: s.stale || old || e.stale(now, max_age) || accounts.iter().any(|a| a.status == Status::Stale),
        accounts,
        updated_at: Some(s.updated_at),
        error,
        can_refresh_all: s.can_refresh_all && !busy && !cooling(&requested, None, None, now),
    }
}

pub fn router() -> Router<AppState> {
    Router::new().route("/api/quotas", get(quotas)).route("/api/quotas/refresh", post(refresh))
}

/// The cached snapshot; never contacts the host. 404 when quotas are not configured.
async fn quotas(State(s): State<AppState>) -> Result<Json<View>, ApiError> {
    let m = &s.monitor;
    if m.settings.quotas.is_none() {
        return Err(not_configured());
    }
    let entry = m.cache.read().unwrap_or_else(|e| e.into_inner()).quotas.clone();
    Ok(Json(view(&entry, &m.quota, now(), m.settings.max_age())))
}

fn not_configured() -> ApiError {
    ApiError::not_found("quotas are not configured")
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RefreshRequest {
    id: Option<String>,
}

/// Releases the single send slot when the send finishes, even if the client went away.
struct Claim(Arc<Monitor>);

impl Drop for Claim {
    fn drop(&mut self) {
        self.0.quota.busy.store(false, Ordering::Release);
    }
}

/// Asks the publisher to refresh one account or all of them. Answers once the datagram is sent;
/// the snapshot changes asynchronously.
async fn refresh(State(s): State<AppState>, body: Bytes) -> Result<(StatusCode, Json<Value>), ApiError> {
    let m = Arc::clone(&s.monitor);
    let Some(cfg) = m.settings.quotas.clone() else { return Err(not_configured()) };
    let req: RefreshRequest = if body.trim_ascii().is_empty() {
        RefreshRequest::default()
    } else {
        serde_json::from_slice(&body).map_err(|_| ApiError::bad_request("expected {} or {\"id\": \"<account id>\"}"))?
    };
    let target = match req.id {
        Some(id) if valid_id(&id) => id,
        Some(_) => return Err(ApiError::bad_request("invalid quota account id")),
        None => ALL.to_owned(),
    };
    if m.quota.busy.swap(true, Ordering::AcqRel) {
        return Err(ApiError::new(StatusCode::TOO_MANY_REQUESTS, "a quota refresh is already running"));
    }
    let claim = Claim(Arc::clone(&m));
    check(&m, &target, now())?;
    let r = tokio::task::spawn_blocking(move || {
        let r = cfg.request(&target, &SshRound::new(SEND_TIMEOUT, 1));
        if r.is_ok() {
            claim.0.quota.mark(&target, now());
            claim.0.quota.wake.notify_one();
        }
        drop(claim);
        r
    })
    .await
    .map_err(anyhow::Error::from)?;
    match r {
        Ok(()) => Ok((StatusCode::ACCEPTED, Json(json!({ "status": "requested" })))),
        Err(e) => {
            tracing::warn!("{e:#}");
            Err(ApiError::new(StatusCode::BAD_GATEWAY, "quota refresh request failed"))
        }
    }
}

/// Whether the cached snapshot allows refreshing `target` now. Called while holding the send slot.
fn check(m: &Monitor, target: &str, now: u64) -> Result<(), ApiError> {
    let cache = m.cache.read().unwrap_or_else(|e| e.into_inner());
    let Some(s) = &cache.quotas.data else {
        return Err(ApiError::new(StatusCode::CONFLICT, "quotas have not loaded yet"));
    };
    let (allowed, id, updated_at) = if target == ALL {
        (s.can_refresh_all, None, None)
    } else {
        let a =
            s.accounts.iter().find(|a| a.id == target).ok_or_else(|| ApiError::not_found("no such quota account"))?;
        (a.can_refresh, Some(target), a.updated_at)
    };
    if !allowed {
        return Err(ApiError::new(StatusCode::CONFLICT, "this quota cannot be refreshed"));
    }
    if cooling(&m.quota.requested(), id, updated_at, now) {
        return Err(ApiError::new(StatusCode::TOO_MANY_REQUESTS, "quota refreshed recently; try again in a minute"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_797_200_000;
    const C: &str = "0123456789abcdef01234567";
    const X: &str = "fedcba9876543210fedcba98";

    #[test]
    fn config_is_strict_and_commands_are_fixed() {
        let ok: QuotaSsh = serde_json::from_str(r#"{"ssh_alias":"hvx1","ctid":105}"#).unwrap();
        ok.validate().unwrap();
        for bad in [
            r#"{"ssh_alias":"-oProxyCommand=x","ctid":105}"#,
            r#"{"ssh_alias":"a b","ctid":105}"#,
            r#"{"ssh_alias":"hvx1","ctid":99}"#,
        ] {
            assert!(serde_json::from_str::<QuotaSsh>(bad).unwrap().validate().is_err(), "{bad}");
        }
        assert!(serde_json::from_str::<QuotaSsh>(r#"{"ssh_alias":"hvx1","ctid":105,"cmd":"x"}"#).is_err());
        assert!(serde_json::from_str::<QuotaSsh>(r#"{"ssh_alias":"hvx1","ctid":"105; rm"}"#).is_err());
        // Single-quoted for the remote shell: neither script may contain a quote of its own.
        assert!(!READ_SCRIPT.contains('\'') && !SEND_SCRIPT.contains('\''));
        let read = ok.read_command();
        assert!(read.starts_with("pct exec 105 -- sh -c '") && read.ends_with('\''));
        assert!(read.contains(r#""700:directory:$u""#) && read.contains(r#""600:regular file:1:$u""#));
        assert!(read.contains("head -c 262145") && MAX_SNAPSHOT_BYTES == 262_144);
        let send = ok.send_command();
        assert!(send.starts_with("pct exec 105 -- python3 -I -c '") && send.contains("SOCK_DGRAM"));
        assert!(send.contains("sys.stdin.buffer.read(26)"));
        for cmd in [&read, &send] {
            for banned in ["auth", "config.yaml", "management", "8317", "curl", "key"] {
                assert!(!cmd.contains(banned), "{banned} in {cmd}");
            }
        }
        assert!(valid_target("all") && valid_target(C));
        for bad in ["", "ALL", "all\n", &C[..23], &format!("{C}0"), &C.to_uppercase(), "0123456789abcdef0123456g"] {
            assert!(!valid_target(bad), "{bad:?}");
        }
    }

    /// Runs both scripts against a directory laid out like the publisher's: 0700 directory, 0600
    /// snapshot and 0600 socket, all owned by one user.
    #[test]
    fn scripts_refuse_anything_but_the_publisher_layout() {
        use std::fs::{self, Permissions};
        use std::io::Write;
        use std::os::unix::fs::{PermissionsExt, chown, symlink};
        use std::os::unix::net::UnixDatagram;
        use std::process::{Command, Stdio};

        let d = std::env::temp_dir().join(format!("sq-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir(&d).unwrap();
        let (snap, sock_path) = (d.join("snapshot.json"), d.join("refresh.sock"));
        let mode = |p: &std::path::Path, m: u32| fs::set_permissions(p, Permissions::from_mode(m)).unwrap();
        mode(&d, 0o700);
        fs::write(&snap, "{}").unwrap();
        mode(&snap, 0o600);
        let sock = UnixDatagram::bind(&sock_path).unwrap();
        sock.set_nonblocking(true).unwrap();
        mode(&sock_path, 0o600);
        let dir = d.to_str().unwrap();
        let read = || {
            let o = Command::new("sh").arg("-c").arg(READ_SCRIPT.replace("/run/cliproxy-quota", dir)).output().unwrap();
            o.status.success().then_some(o.stdout)
        };
        let send = |t: &str| {
            let mut c = Command::new("python3")
                .args(["-I", "-c", &SEND_SCRIPT.replace("/run/cliproxy-quota", dir)])
                .stdin(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            c.stdin.take().unwrap().write_all(t.as_bytes()).unwrap();
            let code = c.wait().unwrap().code();
            let mut buf = [0; 32];
            (code, sock.recv(&mut buf).ok().map(|n| String::from_utf8_lossy(&buf[..n]).into_owned()))
        };

        assert_eq!(read().as_deref(), Some(&b"{}"[..]));
        assert_eq!(send(ALL), (Some(0), Some(ALL.into())));
        assert_eq!(send(C), (Some(0), Some(C.into())));
        assert_eq!(send("../x"), (Some(3), None));

        mode(&snap, 0o640);
        assert_eq!(read(), None);
        mode(&snap, 0o600);
        fs::hard_link(&snap, d.join("link")).unwrap();
        assert_eq!(read(), None);
        fs::remove_file(d.join("link")).unwrap();
        fs::rename(&snap, d.join("real")).unwrap();
        symlink(d.join("real"), &snap).unwrap();
        assert_eq!(read(), None);
        fs::remove_file(&snap).unwrap();
        fs::rename(d.join("real"), &snap).unwrap();
        mode(&sock_path, 0o666);
        assert_eq!(send(ALL), (Some(3), None));
        mode(&sock_path, 0o600);
        mode(&d, 0o750);
        assert_eq!((read(), send(ALL)), (None, (Some(3), None)));
        mode(&d, 0o700);
        // SAFETY: geteuid has no preconditions.
        if unsafe { libc::geteuid() } == 0 {
            chown(&snap, Some(1), None).unwrap();
            assert_eq!(read(), None);
            chown(&snap, Some(0), None).unwrap();
            chown(&sock_path, Some(1), None).unwrap();
            assert_eq!(send(ALL), (Some(3), None));
            chown(&sock_path, Some(0), None).unwrap();
        }
        assert_eq!((read().is_some(), send(ALL)), (true, (Some(0), Some(ALL.into()))));
        fs::remove_dir_all(&d).unwrap();
    }

    /// Shaped like the publisher's `snapshot` (see quotapublisher/publisher.go), plus fields the
    /// hub must never forward.
    fn publisher(updated_at: u64) -> String {
        json!({
            "accounts": [
                {"id": C, "provider": "claude", "label": "Claude 012345 alice@example.com", "plan": "Max", "status": "ok",
                 "updated_at": updated_at - 30, "email": "alice@example.com", "auth_index": 7,
                 "extra_usage": {"enabled": true, "spent": 12.5, "limit": 50, "unit": "USD"},
                 "windows": [
                    {"label": "5 hours", "remaining_pct": 42.5, "resets_at": updated_at + 3600},
                    {"label": "Weekly", "remaining_pct": 140.0, "resets_at": -1},
                    {"label": "Fable weekly\u{7}<script>", "remaining_pct": -3}
                 ],
                 "can_refresh": true, "can_reset": true},
                {"id": X, "provider": "codex", "label": "Codex fedcba", "plan": "Pro", "status": "stale",
                 "error": "upstream said: token sk-SECRET expired", "updated_at": updated_at - 600,
                 "renewal_at": updated_at + 86_400, "credits": 3.25, "resets_remaining": 2,
                 "manual_resets": [{"label": "Rate limit reset", "expires_at": updated_at + 7200}, {"label": "", "expires_at": 5}],
                 "windows": [], "can_refresh": true, "can_reset": false},
                {"id": "aaaaaaaaaaaaaaaaaaaaaaaa", "provider": "mistral", "label": "Mistral aaaaaa", "status": "error",
                 "error": "Sign-in required", "model_count": 12, "windows": [], "can_refresh": true, "can_reset": false},
                {"id": "bbbbbbbbbbbbbbbbbbbbbbbb", "provider": "opencode-go", "label": "OpenCode Go bbbbbb", "status": "loading",
                 "credits": -1, "model_count": 0,
                 "windows": [{"label": "Monthly", "remaining": 4.5, "limit": 10, "unit": "requests"}],
                 "can_refresh": false, "can_reset": false},
                {"id": "cccccccccccccccccccccccc", "provider": "gemini", "label": "x", "status": "ok", "windows": [], "can_refresh": true, "can_reset": false},
                {"id": "../../etc/passwd", "provider": "claude", "label": "x", "status": "ok", "windows": [], "can_refresh": true, "can_reset": false},
                {"id": "dddddddddddddddddddddddd", "provider": "claude", "label": "x", "status": "exhausted", "windows": [], "can_refresh": true, "can_reset": false},
                {"id": C, "provider": "codex", "label": "dup", "status": "ok", "windows": [], "can_refresh": true, "can_reset": false}
            ],
            "updated_at": updated_at,
            "stale": true,
            "can_refresh_all": true,
            "management_key": "never"
        })
        .to_string()
    }

    #[test]
    fn parse_builds_an_allowlisted_dto() {
        let s = parse(&publisher(NOW)).unwrap();
        assert_eq!((s.updated_at, s.stale, s.can_refresh_all), (NOW, true, true));
        let ids: Vec<_> = s.accounts.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(ids, [C, X, "aaaaaaaaaaaaaaaaaaaaaaaa", "bbbbbbbbbbbbbbbbbbbbbbbb"]);
        let [claude, codex, mistral, go] = &s.accounts[..] else { panic!() };
        assert_eq!(
            (claude.label.as_str(), claude.provider, claude.plan.as_deref()),
            ("Claude 012345", Provider::Claude, Some("Max"))
        );
        assert_eq!(
            (claude.status, claude.error, claude.can_refresh, claude.can_reset),
            (Status::Ok, None, true, false)
        );
        assert_eq!(
            claude.extra_usage,
            Some(Extra { enabled: true, spent: Some(12.5), limit: Some(50.0), unit: Some("USD") })
        );
        let w = &claude.windows;
        assert_eq!((w[0].remaining_pct, w[0].resets_at), (Some(42.5), Some(NOW + 3600)));
        assert_eq!((w[1].remaining_pct, w[1].resets_at), (Some(100.0), None));
        assert_eq!((w[2].label.as_str(), w[2].remaining_pct), ("Fable weekly__script_", Some(0.0)));
        assert_eq!(
            (codex.label.as_str(), codex.status, codex.error),
            ("Codex fedcba", Status::Stale, Some("Quota unavailable"))
        );
        assert_eq!(
            (codex.credits, codex.resets_remaining, codex.renewal_at),
            (Some(3.25), Some(2), Some(NOW + 86_400))
        );
        assert_eq!(codex.manual_resets, vec![Reset { label: "Rate limit reset".into(), expires_at: NOW + 7200 }]);
        assert_eq!(
            (mistral.label.as_str(), mistral.error, mistral.model_count),
            ("Mistral aaaaaa", Some("Sign-in required"), Some(12))
        );
        assert_eq!(
            (go.label.as_str(), go.provider, go.status, go.can_refresh),
            ("OpenCode Go bbbbbb", Provider::OpencodeGo, Status::Loading, false)
        );
        assert_eq!((go.credits, go.model_count, go.error), (None, None, None));
        assert_eq!(
            (go.windows[0].remaining, go.windows[0].limit, go.windows[0].unit),
            (Some(4.5), Some(10.0), Some("requests"))
        );

        let out = serde_json::to_string(&s.accounts).unwrap();
        for leak in ["alice", "auth_index", "SECRET", "upstream", "<script>", "management", "passwd", "gemini"] {
            assert!(!out.contains(leak), "{leak} in {out}");
        }
        let v: Value = serde_json::from_str(&out).unwrap();
        // Empty optional fields are omitted, never null: the prototype's `manual_resets` is a defaulted Vec.
        assert!(v[0].get("manual_resets").is_none() && v[0].get("error").is_none() && v[0].get("renewal_at").is_none());
        assert_eq!(v[3]["provider"], "opencode-go");
        assert_eq!(v[1]["windows"], json!([]));
    }

    #[test]
    fn parse_rejects_bad_snapshots_without_echoing_them() {
        assert!(parse("").is_err());
        assert!(parse("{\"accounts\":[],\"updated_at\":0}").is_err());
        assert!(parse("{\"accounts\":[],\"updated_at\":99999999999}").is_err());
        assert!(
            parse(&format!(
                "{{\"accounts\":[],\"updated_at\":{NOW},\"extra\":\"{}\"}}",
                "x".repeat(MAX_SNAPSHOT_BYTES)
            ))
            .is_err()
        );
        let many: Vec<Value> =
            (0..=MAX_ACCOUNTS).map(|_| json!({"id": C, "provider": "claude", "status": "ok"})).collect();
        assert!(parse(&json!({"accounts": many, "updated_at": NOW}).to_string()).is_err());
        let err = parse(&publisher(NOW).replace("\"credits\":3.25", "\"credits\":\"sk-SECRET\"")).unwrap_err();
        assert!(!format!("{err:#}").contains("SECRET"), "{err:#}");
        let ok = parse(&json!({"accounts": [], "updated_at": NOW}).to_string()).unwrap();
        assert_eq!((ok.accounts.len(), ok.stale, ok.can_refresh_all), (0, false, false));
    }

    fn entry(s: Snapshot, ok_at: u64) -> Entry<Snapshot> {
        Entry { data: Some(s), ok_at: Some(ok_at), attempt_at: Some(ok_at), error: None }
    }

    #[test]
    fn view_marks_staleness_and_cooldowns() {
        let r = Refresher::default();
        let mut s = parse(&publisher(NOW)).unwrap();
        s.stale = false;
        let fresh = view(&entry(s.clone(), NOW), &r, NOW + 10, 150);
        // The Codex account itself is stale.
        assert!(fresh.stale && fresh.error.is_none() && fresh.can_refresh_all);
        assert_eq!(fresh.updated_at, Some(NOW));
        // Claude refreshed 30 s before the snapshot: still cooling 10 s after it.
        assert_eq!(fresh.accounts.iter().map(|a| a.can_refresh).collect::<Vec<_>>(), [false, true, true, false]);
        assert!(view(&entry(s.clone(), NOW), &r, NOW + 31, 150).accounts[0].can_refresh);

        r.mark(X, NOW + 40);
        let v = view(&entry(s.clone(), NOW), &r, NOW + 41, 150);
        assert_eq!(v.accounts.iter().map(|a| a.can_refresh).collect::<Vec<_>>(), [true, false, true, false]);
        assert!(v.can_refresh_all);
        r.mark(ALL, NOW + 50);
        let v = view(&entry(s.clone(), NOW), &r, NOW + 51, 150);
        assert!(!v.can_refresh_all && v.accounts.iter().all(|a| !a.can_refresh));
        let v = view(&entry(s.clone(), NOW), &r, NOW + 111, 150);
        assert!(v.can_refresh_all && v.accounts[1].can_refresh);

        r.busy.store(true, Ordering::Release);
        let v = view(&entry(s.clone(), NOW), &r, NOW + 200, 1000);
        assert!(!v.can_refresh_all && v.accounts.iter().all(|a| !a.can_refresh));
        r.busy.store(false, Ordering::Release);

        // The publisher stopped writing: good data turns stale.
        s.accounts.retain(|a| a.status == Status::Ok);
        let v = view(&entry(s.clone(), NOW + PUBLISHER_MAX_AGE), &r, NOW + PUBLISHER_MAX_AGE + 1, 150);
        assert!(v.stale && v.accounts[0].status == Status::Stale);
        // A failed read keeps the last data, flagged with a fixed message.
        let mut failed = entry(s.clone(), NOW);
        failed.error = Some("quota snapshot read: exit status Some(255)".into());
        let v = view(&failed, &r, NOW + 5, 150);
        assert!(v.stale && v.error == Some(SNAPSHOT_UNAVAILABLE) && v.accounts[0].status == Status::Ok);
        let none = view(&Entry::default(), &r, NOW, 150);
        assert!(none.stale && none.updated_at.is_none() && !none.can_refresh_all && none.error.is_none());
        let v = serde_json::to_value(&none).unwrap();
        assert_eq!(v, json!({"accounts": [], "stale": true, "can_refresh_all": false}));
    }

    #[test]
    fn store_keeps_the_newer_snapshot() {
        let newer = parse(&publisher(NOW)).unwrap();
        let older = parse(&publisher(NOW - 300)).unwrap();
        let mut e = Entry::default();
        store(&mut e, 100, Ok(newer.clone()));
        store(&mut e, 101, Ok(older));
        assert_eq!((e.data.as_ref().unwrap().updated_at, e.ok_at), (NOW, Some(101)));
        // A read that started before the last success cannot mark it failed.
        store(&mut e, 99, Err("late".into()));
        assert_eq!(e.error, None);
        store(&mut e, 102, Err("down".into()));
        assert_eq!((e.error.as_deref(), e.data.as_ref().map(|s| s.updated_at)), (Some("down"), Some(NOW)));
    }

    #[test]
    fn marks_expire() {
        let r = Refresher::default();
        r.mark(C, NOW);
        r.mark(X, NOW + COOLDOWN_SECS);
        assert_eq!(r.requested().into_keys().collect::<Vec<_>>(), [X.to_owned()]);
    }
}
