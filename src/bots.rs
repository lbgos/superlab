//! The owner's bots from their rejects instance. Off unless `SUPERLAB_BOTS_CONFIG` names an
//! owner-only JSON config. curl POSTs `{}` to three fixed read endpoints and GETs one bot's bounded
//! chat thread or an older page of it, all of which need only the `orchestration:read` scope, with
//! the auth header from an owner-only file that curl reads itself (`--header @FILE`); this process
//! never reads it. Replies are cut to an allowlist of fields and redacted before they reach the
//! console. Persona, memory, message previews, bridge prompts, tool work and attachments never
//! leave this module, and no reply is kept on disk.
//!
//! Owner replies ([`send`]) are off unless the config also names `owner_header_file`, a separate
//! credential with `orchestration:operate`. The read-only credential is never used for them.

mod live;
mod native;
mod send;
mod timeline;
mod upstream;
mod ws;

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::thread::ScopedJoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use axum::extract::Query;
use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::advice::{owner_only, run_bounded, trusted_exe};
use crate::{ApiError, AppState};
use send::{Begin, Outcome, Refusal, SendRequest};

pub const CONFIG_ENV: &str = "SUPERLAB_BOTS_CONFIG";
/// The console POSTs empty JSON here. Native also uses list for viewing and leaving a chat.
const LIST: &str = "/api/bots/list";
const READINESS: &str = "/api/bots/readiness";
const BRIDGE: &str = "/api/bots/bridge/state";
/// A bot's chat is `GET {THREADS}{id}/bounded`: the latest ten user turns, which marks nothing seen.
/// Older turns come from `GET {THREADS}{id}/history?cursor=…&view=conversation`.
const THREADS: &str = "/api/orchestration/threads/";
const PROTOCOL_HEADER: &str = "x-t3-orchestration-protocol: 2";
/// Mints a short-lived ticket for one RPC WebSocket with the owner credential.
const RPC_TICKET: &str = "/api/auth/websocket-ticket/rpc";
const RPC_SOCKET: &str = "/ws?orchestrationProtocol=2&wsTicket=";
const REPLY_BYTES: u64 = 4 << 20;
/// Extra time curl gets past its own `--max-time` before it is killed.
const GRACE: Duration = Duration::from_secs(5);
/// Console polls within this window share one upstream fetch.
const CACHE: Duration = Duration::from_secs(10);
const MAX_BOTS: usize = 200;
const MAX_CHECKS: usize = 20;
const MAX_ENVIRONMENTS: usize = 50;
const MAX_GRANTS: usize = 50;
const DETAIL_CHARS: usize = 300;
/// The most messages one window or page keeps. Upstream windows hold at most 500 turn items, so
/// this cuts nothing in practice; a cut window drops its cursor rather than skip messages.
const MAX_MESSAGES: usize = 500;
/// Upstream history cursors are base64url JSON of at most this length.
const MAX_CURSOR: usize = 4096;
const MESSAGE_LINES: usize = 400;
const MESSAGE_CHARS: usize = 8000;
/// Message ids that start with this are the server's own turns (compaction, keep-warm, memory
/// flush, kickoff, redirect, example), never shown.
const INTERNAL_PREFIX: &str = "bots:";
/// Upkeep turns whose whole run, the bot's answer included, is hidden.
const UPKEEP_PREFIXES: [&str; 3] = ["bots:compact:", "bots:keepwarm:", "bots:flush:"];

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Absolute path to curl.
    pub curl: PathBuf,
    /// Absolute path to openssl for native HTTPS sockets. Explicit for HTTPS dispatch.
    #[serde(default)]
    pub openssl: Option<PathBuf>,
    /// Origin of the owner's rejects server: `https://host[:port]`, or `http://` on loopback.
    pub base_url: String,
    /// Owner-only file with one `Authorization: Bearer …` line for a session that holds only
    /// `orchestration:read`. curl reads it; this process does not.
    pub header_file: PathBuf,
    /// PEM bundle that signs a private HTTPS origin.
    #[serde(default)]
    pub ca_file: Option<PathBuf>,
    /// Origin of the full bots UI that the console links to.
    #[serde(default)]
    pub ui_url: Option<String>,
    /// Owner-only file with one `Authorization: Bearer …` line for a separate session that holds
    /// only `orchestration:operate`, used only to send the owner's replies.
    /// curl reads it; this process does not. The web console still needs loopback HTTP.
    #[serde(default)]
    pub owner_header_file: Option<PathBuf>,
    pub timeout_secs: u64,
}

pub struct Bots {
    config: Config,
    base: String,
    ui: Option<String>,
    /// `host:port` of the loopback origin for the reply socket; `None` when replies are off.
    socket: Option<String>,
    cache: Mutex<Option<(Instant, Snapshot)>>,
    sends: Mutex<send::Ledger>,
}

impl Bots {
    /// Loads the config named by `SUPERLAB_BOTS_CONFIG`; `None` when unset.
    pub fn from_env() -> Result<Option<Arc<Self>>> {
        std::env::var_os(CONFIG_ENV).map(|p| Self::load(Path::new(&p)).map(Arc::new)).transpose()
    }

    pub fn load(path: &Path) -> Result<Self> {
        let mut file = owner_only(path).context("bots config")?;
        let mut raw = Vec::new();
        (&mut file).take(64 << 10).read_to_end(&mut raw)?;
        let c: Config = serde_json::from_slice(&raw).context("parse bots config")?;
        let read = upstream::header_metadata(&c.header_file).context("bots header_file")?;
        trusted_exe(&c.curl).context("bots curl")?;
        if let Some(ca) = &c.ca_file {
            ensure!(
                ca.is_absolute() && std::fs::metadata(ca).is_ok_and(|m| m.is_file()),
                "bots ca_file must be an absolute path to a file"
            );
        }
        ensure!((1..=30).contains(&c.timeout_secs), "timeout_secs must be 1..=30");
        let base = origin(&c.base_url).context("bots base_url")?;
        let ui = c.ui_url.as_deref().map(origin).transpose().context("bots ui_url")?;
        if let Some(path) = &c.openssl {
            trusted_exe(path).context("bots openssl")?;
        }
        let socket = match &c.owner_header_file {
            Some(owner) => {
                let meta = upstream::header_metadata(owner).context("bots owner_header_file")?;
                ensure!(
                    (meta.dev(), meta.ino()) != (read.dev(), read.ino()),
                    "owner_header_file must be a separate credential from header_file"
                );
                if let Some(authority) = base.strip_prefix("http://") {
                    let port = if crate::config::strip_port(authority) == authority { ":80" } else { "" };
                    Some(format!("{authority}{port}"))
                } else {
                    ensure!(c.openssl.is_some(), "HTTPS replies need an explicit openssl executable");
                    None
                }
            }
            None => None,
        };
        Ok(Self { config: c, base, ui, socket, cache: Mutex::new(None), sends: Mutex::default() })
    }

    /// Runs curl against the fixed origin under the timeout and reply cap, with no redirects, using
    /// the read-only credential.
    fn curl(&self, path: &str, request: Request<'_>) -> Result<Vec<u8>> {
        self.curl_with(&self.config.header_file, path, request)
    }

    fn curl_with(&self, header_file: &Path, path: &str, request: Request<'_>) -> Result<Vec<u8>> {
        let (mut cmd, body) = self.curl_request(header_file, request);
        cmd.arg("--fail").arg(format!("{}{path}", self.base));
        run_bounded(cmd, body, REPLY_BYTES, Duration::from_secs(self.config.timeout_secs) + GRACE)
    }

    fn curl_request<'a>(&self, header_file: &Path, request: Request<'a>) -> (Command, &'a [u8]) {
        let c = &self.config;
        let mut header = std::ffi::OsString::from("@");
        header.push(header_file);
        let proto = if self.base.starts_with("https://") { "=https" } else { "=http" };
        let mut cmd = Command::new(&c.curl);
        cmd.env_clear()
            .arg("--disable")
            .args(["--silent", "--globoff", "--proto", proto, "--proto-redir", proto, "--max-redirs", "0"])
            .args(["--max-time", &c.timeout_secs.to_string(), "--max-filesize", &REPLY_BYTES.to_string()]);
        if let Some(ca) = &c.ca_file {
            cmd.arg("--cacert").arg(ca);
        }
        cmd.arg("--header").arg(header).args(["--header", "Accept: application/json"]);
        let body: &[u8] = match request {
            Request::JsonPost(body) => {
                cmd.args(["--header", "Content-Type: application/json", "--data-binary", "@-"]);
                body
            }
            Request::BarePost => {
                cmd.args(["--header", "Content-Type:", "--data-binary", "@-"]);
                b""
            }
            Request::OrchestrationGet => {
                cmd.args(["--header", PROTOCOL_HEADER]);
                b""
            }
        };
        (cmd, body)
    }

    fn call(&self, path: &'static str) -> Result<Value> {
        let raw = self.curl(path, Request::JsonPost(b"{}")).context(path)?;
        serde_json::from_slice(&raw).with_context(|| format!("{path} reply"))
    }

    /// An orchestration read of one chat thread. Errors name no id, URL or reply content.
    fn thread_get(&self, path: &str, what: &'static str) -> Result<Value> {
        let raw = self.curl(path, Request::OrchestrationGet).context(what)?;
        serde_json::from_slice(&raw).map_err(|_| anyhow::anyhow!("{what} reply is not JSON"))
    }

    /// The selected bot's latest chat window, or with `before` the page older than that cursor.
    /// Only an id in the current bot list is fetched, and nothing of it is cached.
    fn conversation(&self, id: &str, before: Option<&str>) -> Result<Conversation, ConversationError> {
        if !plain_id(id) {
            return Err(ConversationError::BadId);
        }
        if before.is_some_and(|c| !cursor_token(c)) {
            return Err(ConversationError::BadCursor);
        }
        let snap = self.snapshot().map_err(ConversationError::Upstream)?;
        let bot = snap.bots.iter().find(|b| b.id == id).ok_or(ConversationError::UnknownBot)?;
        let reduced = match before {
            None => {
                let raw = self.thread_get(&format!("{THREADS}{}/bounded", segment(id)), "bounded thread");
                reduce_conversation(&raw.map_err(ConversationError::Upstream)?, bot, &snap.bots)
            }
            Some(cursor) => {
                let path = format!("{THREADS}{}/history?cursor={cursor}&view=conversation", segment(id));
                reduce_page(
                    &self.thread_get(&path, "thread history").map_err(ConversationError::Upstream)?,
                    bot,
                    &snap.bots,
                )
            }
        };
        reduced.ok_or(ConversationError::Drift)
    }

    /// Sends one owner message after checking the bot against a list fetched now. A repeated
    /// `clientMessageId` is never sent twice at once, and an accepted one is not sent again.
    fn send(&self, req: &SendRequest) -> Result<Outcome, Refusal> {
        send::validate(req)?;
        let (Some(owner), Some(authority)) = (&self.config.owner_header_file, &self.socket) else {
            return Err(Refusal::Off);
        };
        let bots = match self.call(LIST) {
            Ok(list) => reduce(&list, None, None, None).bots,
            Err(e) => {
                tracing::warn!("bots send: {e:#}");
                return Ok(Outcome::NotDispatched("Could not read the bot list.".into()));
            }
        };
        let bot = bots.iter().find(|b| b.id == req.bot).ok_or(Refusal::UnknownBot)?;
        if bot.stopped {
            return Err(Refusal::Stopped);
        }
        let ledger = || self.sends.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Begin::Accepted(sequence) = ledger().begin(req, Instant::now())? {
            return Ok(Outcome::Accepted { sequence });
        }
        let outcome = self.dispatch(owner, authority, req);
        ledger().finish(&req.client_message_id, &outcome, Instant::now());
        Ok(outcome)
    }

    /// One RPC exchange: mint a ticket with the owner credential, open the socket, send the
    /// request, read until its exit. Anything that fails before the request is written was not
    /// dispatched by this attempt. Later failures leave delivery unconfirmed.
    fn dispatch(&self, owner: &Path, authority: &str, req: &SendRequest) -> Outcome {
        let not_sent = |what: &str, e: anyhow::Error| {
            tracing::warn!("bots send: {what}: {e:#}");
            Outcome::NotDispatched(what.into())
        };
        let maybe_sent = |e: anyhow::Error| {
            tracing::warn!("bots send: {e:#}");
            Outcome::Unknown("no reply from the bots server; the message may have been sent".into())
        };
        let ticket = match self
            .curl_with(owner, RPC_TICKET, Request::BarePost)
            .context("rpc ticket")
            .and_then(|raw| ticket(&raw))
        {
            Ok(t) => t,
            Err(e) => return not_sent("the bots server did not open a session", e),
        };
        let deadline = Instant::now() + Duration::from_secs(self.config.timeout_secs);
        let mut socket = match ws::Socket::connect(authority, &format!("{RPC_SOCKET}{ticket}"), deadline) {
            Ok(s) => s,
            Err(e) => return not_sent("the bots server could not be reached", e),
        };
        drop(ticket);
        if let Err(e) = socket.send_text(&send::dispatch_frame(req)) {
            return maybe_sent(e);
        }
        loop {
            let text = match socket.recv_text() {
                Ok(t) => t,
                Err(e) => return maybe_sent(e),
            };
            let Ok(reply) = serde_json::from_str::<Value>(&text) else {
                return maybe_sent(anyhow::anyhow!("reply is not JSON"));
            };
            let messages = match reply {
                Value::Array(all) => all,
                one => vec![one],
            };
            if let Some(outcome) = messages.iter().find_map(send::settle) {
                socket.close();
                return outcome;
            }
        }
    }

    /// The reduced snapshot, fetched at most once per [`CACHE`]; callers wait for a fetch in flight.
    /// Readiness and bridge are optional: when either fails the rest is still served.
    fn snapshot(&self) -> Result<Snapshot> {
        let mut cache = self.cache.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some((_, snap)) = cache.as_ref().filter(|(at, _)| at.elapsed() < CACHE) {
            return Ok(snap.clone());
        }
        let (list, readiness, bridge) = std::thread::scope(|s| {
            let readiness = s.spawn(|| self.call(READINESS));
            let bridge = s.spawn(|| self.call(BRIDGE));
            (self.call(LIST), joined(readiness), joined(bridge))
        });
        let optional = |r: Result<Value>| r.inspect_err(|e| tracing::warn!("bots: {e:#}")).ok();
        let mut snap = reduce(&list?, optional(readiness).as_ref(), optional(bridge).as_ref(), self.ui.clone());
        snap.capabilities.send = self.socket.is_some();
        *cache = Some((Instant::now(), snap.clone()));
        Ok(snap)
    }
}

enum Request<'a> {
    JsonPost(&'a [u8]),
    /// POST with no body, as the bots app's own clients mint tickets.
    BarePost,
    /// GET with the orchestration protocol header and no body.
    OrchestrationGet,
}

#[derive(Debug)]
enum ConversationError {
    BadId,
    BadCursor,
    UnknownBot,
    Upstream(anyhow::Error),
    /// The reply is not the shape this module reads.
    Drift,
}

/// The ticket from a mint reply, already safe in a query string (base64url and `.` only).
fn ticket(raw: &[u8]) -> Result<String> {
    let reply: Value = serde_json::from_slice(raw).map_err(|_| anyhow::anyhow!("ticket reply is not JSON"))?;
    let ticket = reply["ticket"].as_str().context("ticket reply has no ticket")?;
    ensure!(
        !ticket.is_empty()
            && ticket.len() <= MAX_CURSOR
            && ticket.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)),
        "ticket has an unexpected shape"
    );
    Ok(ticket.to_owned())
}

/// An upstream history cursor: base64url, so it is safe in a query string as is.
fn cursor_token(s: &str) -> bool {
    !s.is_empty() && s.len() <= MAX_CURSOR && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn joined(handle: ScopedJoinHandle<'_, Result<Value>>) -> Result<Value> {
    handle.join().unwrap_or_else(|_| Err(anyhow::anyhow!("bots fetch panicked")))
}

/// `id` as one URL path segment: every byte but ASCII letters, digits, `-` and `_` is
/// percent-encoded, so no dot segment or second segment can form.
fn segment(id: &str) -> String {
    let mut out = String::with_capacity(id.len());
    for b in id.bytes() {
        if b.is_ascii_alphanumeric() || b == b'-' || b == b'_' {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// `scheme://host[:port]` without user info, path, query or fragment. Plain `http` only on loopback.
fn origin(url: &str) -> Result<String> {
    let url = url.strip_suffix('/').unwrap_or(url);
    let (scheme, authority) = url.split_once("://").context("needs a scheme")?;
    ensure!(matches!(scheme, "https" | "http"), "must be http(s)");
    ensure!(
        !authority.is_empty()
            && authority.len() <= 260
            && authority.bytes().all(|b| b.is_ascii_alphanumeric() || b".-:[]".contains(&b)),
        "must be scheme://host[:port]"
    );
    let authority = authority.to_ascii_lowercase();
    if scheme == "http" {
        let host = crate::config::strip_port(&authority);
        ensure!(matches!(host, "localhost" | "127.0.0.1" | "[::1]"), "plain http is allowed only on loopback");
    }
    Ok(format!("{scheme}://{authority}"))
}

/// `GET /api/bots`, `GET /api/bots/conversation?bot=ID[&before=CURSOR]` and `POST /api/bots/send`;
/// absent when bots are off. They sit behind the console session, so the send also needs its CSRF
/// token and a same-origin request.
pub fn router(bots: Option<Arc<Bots>>) -> Router<AppState> {
    let Some(bots) = bots else { return Router::new() };
    Router::new()
        .route("/api/bots", get(bots_route))
        .route("/api/bots/conversation", get(conversation_route))
        .route("/api/bots/send", post(send_route))
        .merge(native::router())
        .layer(Extension(bots))
}

async fn bots_route(Extension(bots): Extension<Arc<Bots>>) -> Result<Json<Snapshot>, ApiError> {
    let snap = tokio::task::spawn_blocking(move || bots.snapshot())
        .await
        .map_err(|_| anyhow::anyhow!("bots task failed"))?
        .map_err(|e| {
            tracing::warn!("bots: {e:#}");
            ApiError::new(StatusCode::BAD_GATEWAY, "bots unavailable")
        })?;
    Ok(Json(snap))
}

/// Unknown keys, such as a client's own request counter, are ignored.
#[derive(Deserialize)]
struct ConversationQuery {
    bot: String,
    /// The `cursor` of a previous reply: return the page older than it.
    before: Option<String>,
}

async fn conversation_route(
    Extension(bots): Extension<Arc<Bots>>,
    query: Result<Query<ConversationQuery>, QueryRejection>,
) -> Result<Response, ApiError> {
    let Query(q) = query.map_err(|_| ApiError::bad_request("bot is required"))?;
    let result = tokio::task::spawn_blocking(move || bots.conversation(&q.bot, q.before.as_deref()))
        .await
        .map_err(|_| anyhow::anyhow!("bots task failed"))?;
    let conversation = result.map_err(|err| match err {
        ConversationError::BadId => ApiError::bad_request("invalid bot id"),
        ConversationError::BadCursor => ApiError::bad_request("invalid cursor"),
        ConversationError::UnknownBot => ApiError::not_found("no such bot"),
        ConversationError::Upstream(e) => {
            tracing::warn!("bots conversation: {e:#}");
            ApiError::new(StatusCode::BAD_GATEWAY, "conversation unavailable")
        }
        ConversationError::Drift => {
            tracing::warn!("bots conversation: the thread reply has an unknown shape");
            ApiError::new(StatusCode::BAD_GATEWAY, "conversation format changed")
        }
    })?;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(conversation)).into_response())
}

/// `200 {status, clientMessageId, sequence}` only when the bots server accepted the message.
/// Without a success receipt, retry the unchanged message with the original ID.
async fn send_route(
    Extension(bots): Extension<Arc<Bots>>,
    body: Result<Json<SendRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let Json(req) = body.map_err(|_| ApiError::bad_request("expected {bot, text, clientMessageId}"))?;
    let id = req.client_message_id.clone();
    let result =
        tokio::task::spawn_blocking(move || bots.send(&req)).await.map_err(|_| anyhow::anyhow!("bots task failed"))?;
    let outcome = result.map_err(|refusal| match refusal {
        Refusal::Invalid(why) => ApiError::bad_request(why),
        Refusal::Off => ApiError::forbidden("replies are off on this hub"),
        Refusal::UnknownBot => ApiError::not_found("no such bot"),
        Refusal::Stopped => ApiError::new(StatusCode::CONFLICT, "the bot is stopped"),
        Refusal::InProgress => ApiError::new(StatusCode::CONFLICT, "this message is already being sent"),
        Refusal::Conflict => ApiError::new(StatusCode::CONFLICT, "clientMessageId was used for a different message"),
        Refusal::Busy => ApiError::new(StatusCode::TOO_MANY_REQUESTS, "too many sends in progress"),
    })?;
    let (status, body) = match outcome {
        Outcome::Accepted { sequence } => {
            (StatusCode::OK, json!({ "status": "accepted", "clientMessageId": id, "sequence": sequence }))
        }
        Outcome::NotDispatched(error) => {
            (StatusCode::BAD_GATEWAY, json!({ "error": error, "outcome": "not_dispatched" }))
        }
        Outcome::Unknown(error) => (StatusCode::BAD_GATEWAY, json!({ "error": error, "outcome": "unknown" })),
    };
    Ok((status, [(header::CACHE_CONTROL, "no-store")], Json(body)).into_response())
}

// ---- reduction -----------------------------------------------------------

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct Snapshot {
    ui: Option<String>,
    bots: Vec<Bot>,
    /// Readiness checks; `None` when they could not be read.
    readiness: Option<Vec<Check>>,
    /// `None` when the bridge state could not be read.
    environments: Option<Vec<Environment>>,
    capabilities: Capabilities,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
struct Capabilities {
    /// The hub holds an owner credential and can send replies.
    send: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct Bot {
    /// The bot's chat thread id, which is also its identity upstream.
    id: String,
    name: String,
    icon: Option<String>,
    description: Option<String>,
    model: Option<String>,
    worker_model: Option<String>,
    created_at: Option<String>,
    notified_at: Option<String>,
    unread: bool,
    stopped: bool,
    stop_reason: Option<String>,
    resumes_at: Option<String>,
    muted: bool,
    main: bool,
    standalone: bool,
    tokens_today: Option<f64>,
    daily_token_cap: Option<f64>,
    note_count: Option<u64>,
    /// Environments this bot may reach over the bridge; empty when none or unknown.
    grants: Vec<Grant>,
    /// Bridge requests waiting for the owner; `None` when the bridge state could not be read.
    pending_requests: Option<u32>,
    /// Where the chat starts after the owner cleared it; `Err` when upstream sent an unreadable value.
    #[serde(skip)]
    history_from: Result<Option<Stamp>, ()>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
struct Grant {
    environment: String,
    access: &'static str,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
struct Check {
    id: String,
    label: String,
    state: &'static str,
    detail: String,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct Environment {
    id: String,
    label: String,
    link_access: String,
    writes: bool,
}

fn reduce(list: &Value, readiness: Option<&Value>, bridge: Option<&Value>, ui: Option<String>) -> Snapshot {
    let environments = bridge.map(reduce_environments);
    let label_of = |id: &str| {
        environments.iter().flatten().find(|e| e.id == id).map_or_else(|| id.to_owned(), |e| e.label.clone())
    };
    let mut grants: HashMap<String, Vec<Grant>> = HashMap::new();
    let mut pending: HashMap<String, u32> = HashMap::new();
    if let Some(b) = bridge {
        for g in items(&b["grants"]) {
            let (Some(bot), Some(env)) = (ident(&g["botThreadId"]), ident(&g["environmentId"])) else { continue };
            let access = match g["access"].as_str() {
                Some("read") => "read",
                Some("operate") => "operate",
                _ => continue,
            };
            let own = grants.entry(bot).or_default();
            if own.len() < MAX_GRANTS {
                own.push(Grant { environment: label_of(env.as_str()), access });
            }
        }
        for r in items(&b["requests"]).filter(|r| r["status"] == "pending") {
            if let Some(bot) = ident(&r["botThreadId"]) {
                *pending.entry(bot).or_default() += 1;
            }
        }
    }
    let bots = items(list)
        .filter_map(|b| {
            let id = ident(&b["threadId"])?;
            let name = text(&b["name"], 60)?;
            Some(Bot {
                description: text(&b["description"], 200),
                icon: slug(&b["icon"]),
                model: slug(&b["modelSelection"]["model"]),
                worker_model: slug(&b["workerModel"]["model"]),
                created_at: time(&b["createdAt"]),
                notified_at: time(&b["notifiedAt"]),
                unread: b["unread"] == true,
                stopped: b["stopped"] == true,
                stop_reason: text(&b["stopReason"], 200),
                resumes_at: time(&b["resumesAt"]),
                muted: b["muted"] == true,
                main: b["main"] == true,
                standalone: b["standalone"] == true,
                tokens_today: count(&b["tokensToday"]),
                daily_token_cap: count(&b["dailyTokenCap"]),
                note_count: b["noteCount"].as_u64(),
                grants: grants.remove(&id).unwrap_or_default(),
                pending_requests: bridge.map(|_| pending.get(&id).copied().unwrap_or(0)),
                history_from: match &b["historyFrom"] {
                    Value::Null => Ok(None),
                    v => stamp(v).map(Some).ok_or(()),
                },
                id,
                name,
            })
        })
        .take(MAX_BOTS)
        .collect();
    Snapshot {
        ui,
        bots,
        readiness: readiness.map(reduce_readiness),
        environments,
        capabilities: Capabilities::default(),
    }
}

fn reduce_readiness(r: &Value) -> Vec<Check> {
    items(&r["checks"])
        .filter_map(|c| {
            let id = c["id"].as_str().filter(|s| plain_word(s, 32))?;
            let state = match c["state"].as_str() {
                Some("ok") => "ok",
                Some("off") => "off",
                Some("missing") => "missing",
                Some("error") => "error",
                _ => "unknown",
            };
            Some(Check {
                id: id.to_owned(),
                label: text(&c["label"], 60).unwrap_or_else(|| id.to_owned()),
                state,
                detail: text(&c["detail"], DETAIL_CHARS).unwrap_or_default(),
            })
        })
        .take(MAX_CHECKS)
        .collect()
}

fn reduce_environments(b: &Value) -> Vec<Environment> {
    items(&b["environments"])
        .filter_map(|e| {
            let id = ident(&e["environmentId"])?;
            Some(Environment {
                label: text(&e["label"], 80).unwrap_or_else(|| id.clone()),
                link_access: e["linkAccess"].as_str().filter(|s| plain_word(s, 20)).unwrap_or("unknown").to_owned(),
                writes: e["writes"] == true,
                id,
            })
        })
        .take(MAX_ENVIRONMENTS)
        .collect()
}

#[derive(Debug, Serialize, PartialEq)]
struct Conversation {
    bot: String,
    /// Oldest first.
    messages: Vec<Message>,
    /// Older messages exist that this window does not hold.
    earlier: bool,
    /// Pass as `before` for the next older page; `None` when there is none to load.
    cursor: Option<String>,
    /// Upstream's event position when this was read; a later read never has a smaller one unless
    /// the bots server's state was restored.
    sequence: u64,
}

#[derive(Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct Message {
    /// Stable across polls and pages: a digest of the upstream item id.
    id: String,
    /// `bot`, `owner`, `agent`, `linked`, `scheduled`, `service` or `unknown`.
    from: &'static str,
    /// `telegram` or `mcp` when the message came in that way.
    via: Option<&'static str>,
    /// The sending bot's name when another listed bot sent it.
    sender: Option<String>,
    /// Plain redacted text; `None` when this message cannot be shown here.
    text: Option<String>,
    at: Option<String>,
    streaming: bool,
    /// The id the client sent with this message, for owner messages sent through this hub.
    client_message_id: Option<String>,
}

/// `(from, via, sender)` of a [`Message`].
type Author = (&'static str, Option<&'static str>, Option<String>);

/// The latest window of a bot's chat from its bounded snapshot. `None` when the reply is not the
/// shape upstream's protocol 2 sends.
fn reduce_conversation(raw: &Value, bot: &Bot, bots: &[Bot]) -> Option<Conversation> {
    // Compact encodings this module never asks for would mean the rows are not what they seem.
    if !raw["idTable"].is_null() || !raw["turnItemsOmitLocalVisible"].is_null() {
        return None;
    }
    let projection = &raw["projection"];
    if projection["thread"]["id"].as_str() != Some(bot.id.as_str()) {
        return None;
    }
    let rows = projection["visibleTurnItems"].as_array()?;
    let page = Page { has_more: raw["hasMoreHistory"].as_bool()?, cursor: cursor(&raw["historyCursor"])? };
    window(rows, page, raw["snapshotSequence"].as_u64()?, bot, bots)
}

/// One older page of a bot's chat from its history; same rules as [`reduce_conversation`].
fn reduce_page(raw: &Value, bot: &Bot, bots: &[Bot]) -> Option<Conversation> {
    if !raw["idTable"].is_null() {
        return None;
    }
    let rows = raw["items"].as_array()?;
    let page = Page { has_more: raw["hasMoreHistory"].as_bool()?, cursor: cursor(&raw["nextCursor"])? };
    window(rows, page, raw["snapshotSequence"].as_u64()?, bot, bots)
}

struct Page {
    has_more: bool,
    cursor: Option<String>,
}

/// `Some(None)` for null, `None` for anything but null or a cursor token.
fn cursor(v: &Value) -> Option<Option<String>> {
    match v {
        Value::Null => Some(None),
        v => v.as_str().filter(|s| cursor_token(s)).map(|s| Some(s.to_owned())),
    }
}

/// Plain user and assistant messages of the bot's own thread after `historyFrom`, oldest first.
/// Rows inherited from other threads, tool work, reasoning, notices, the server's internal turns and
/// attachments are dropped. Paging stops at `historyFrom`.
fn window(rows: &[Value], page: Page, sequence: u64, bot: &Bot, bots: &[Bot]) -> Option<Conversation> {
    let start = bot.history_from.clone().ok()?;
    let id = bot.id.as_str();
    let own =
        |row: &&Value| row["visibility"] == "local" && row["sourceThreadId"] == id && row["item"]["threadId"] == id;
    let upkeep: HashSet<&str> = rows
        .iter()
        .filter(own)
        .map(|row| &row["item"])
        .filter(|item| UPKEEP_PREFIXES.iter().any(|p| message_id(item).starts_with(*p)))
        .filter_map(|item| item["runId"].as_str())
        .collect();
    let mut messages = Vec::new();
    let mut reached_start = false;
    for item in rows.iter().filter(own).map(|row| &row["item"]) {
        let assistant = match item["type"].as_str() {
            Some("assistant_message") => true,
            Some("user_message") => false,
            _ => continue,
        };
        if message_id(item).starts_with(INTERNAL_PREFIX)
            || item["runId"].as_str().is_some_and(|run| upkeep.contains(run))
            || (item["inputIntent"] == "queued_turn" && item["status"] == "pending")
        {
            continue;
        }
        let at = item.get("startedAt").filter(|v| !v.is_null()).unwrap_or(&item["updatedAt"]);
        if let Some(start) = &start {
            match stamp(at) {
                Some(t) if t >= *start => {}
                Some(_) => {
                    reached_start = true;
                    continue;
                }
                None => continue,
            }
        }
        let Some((from, via, sender)) = author(item, assistant, bots) else { continue };
        let Some(item_id) = item["id"].as_str().filter(|s| !s.is_empty()) else { continue };
        let attached = item["attachments"].as_array().is_some_and(|a| !a.is_empty());
        let text = match item["text"].as_str().filter(|_| item["textOmitted"] != true).map(message_text) {
            Some(t) if !t.is_empty() => Some(t),
            Some(_) if !attached => continue,
            _ => None,
        };
        let streaming = assistant && item["streaming"] == true;
        let client_message_id = (from == "owner").then(|| send::client_message_id(message_id(item))).flatten();
        let id = message_key(id, item_id);
        messages.push(Message { id, from, via, sender, text, at: time(at), streaming, client_message_id });
    }
    let dropped = messages.len().saturating_sub(MAX_MESSAGES);
    messages.drain(..dropped);
    let earlier = dropped > 0 || (page.has_more && !reached_start);
    // A cut window cannot continue from upstream's cursor, which points past what was dropped.
    let cursor = page.cursor.filter(|_| earlier && dropped == 0);
    Some(Conversation { bot: bot.id.clone(), messages, earlier, cursor, sequence })
}

/// A short stable key for an upstream item that reveals nothing of its id.
fn message_key(thread: &str, item: &str) -> String {
    let digest = Sha256::new().chain_update(thread).chain_update([0]).chain_update(item).finalize();
    digest[..8].iter().map(|b| format!("{b:02x}")).collect()
}

fn message_id(item: &Value) -> &str {
    item["messageId"].as_str().unwrap_or_default()
}

/// Who wrote a message. The owner only for their own web, phone or Telegram messages (upstream
/// takes Telegram messages from the owner's chat alone); `None` for the server's own prompts.
fn author(item: &Value, assistant: bool, bots: &[Bot]) -> Option<Author> {
    if assistant {
        return Some(("bot", None, None));
    }
    let by = item["createdBy"].as_str();
    if by == Some("system") {
        return None;
    }
    if !item["scheduledTaskId"].is_null() {
        return Some(("scheduled", None, None));
    }
    if !item["linkedSender"].is_null() {
        return Some(("linked", None, None));
    }
    if !item["senderThreadId"].is_null() {
        let sender = ident(&item["senderThreadId"]).and_then(|t| bots.iter().find(|b| b.id == t));
        return Some(("agent", None, sender.map(|b| b.name.clone())));
    }
    let source = item["creationSource"].as_str();
    Some(match by {
        Some("agent") => ("agent", None, None),
        Some("user") if message_id(item).starts_with("tg:") && source == Some("server") => {
            ("owner", Some("telegram"), None)
        }
        Some("user") if matches!(source, Some("web" | "mobile")) => ("owner", None, None),
        Some("user") if source == Some("mcp") => ("service", Some("mcp"), None),
        Some("user") => ("service", None, None),
        _ => ("unknown", None, None),
    })
}

/// A UTC instant written `YYYY-MM-DDTHH:MM:SS[.fraction]Z`, ordered by time.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Stamp(String, u32);

fn stamp(v: &Value) -> Option<Stamp> {
    let s = v.as_str()?.strip_suffix('Z')?;
    let (base, frac) = match s.split_once('.') {
        Some((base, frac)) if !frac.is_empty() => (base, frac),
        Some(_) => return None,
        None => (s, ""),
    };
    let shape = base.len() == 19
        && base.bytes().enumerate().all(|(i, c)| match i {
            4 | 7 => c == b'-',
            10 => c == b'T',
            13 | 16 => c == b':',
            _ => c.is_ascii_digit(),
        });
    if !shape || frac.len() > 9 || !frac.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    Some(Stamp(base.to_owned(), format!("{frac:0<9}").parse().ok()?))
}

/// Chat text as plain lines: indentation kept, credentials, URL queries and opaque tokens masked,
/// cut to [`MESSAGE_LINES`] lines and [`MESSAGE_CHARS`] chars.
fn message_text(text: &str) -> String {
    let mut lines: Vec<String> = text
        .lines()
        .take(MESSAGE_LINES)
        .map(|line| {
            let body = line.trim_start_matches([' ', '\t']);
            format!("{}{}", &line[..line.len() - body.len()], redact_words(body))
        })
        .collect();
    if text.lines().nth(MESSAGE_LINES).is_some() {
        lines.push("…".to_owned());
    }
    cut(lines.join("\n").trim_start_matches('\n').trim_end(), MESSAGE_CHARS)
}

/// Lowercase letters and dashes, like `embedder` or `read-only`.
fn plain_word(s: &str, max: usize) -> bool {
    !s.is_empty() && s.len() <= max && s.bytes().all(|b| b.is_ascii_lowercase() || b == b'-')
}

fn items(v: &Value) -> impl Iterator<Item = &Value> {
    v.as_array().into_iter().flatten()
}

/// An upstream id: short and plain, so it is safe in a URL and a DOM attribute.
fn ident(v: &Value) -> Option<String> {
    v.as_str().filter(|s| plain_id(s)).map(str::to_owned)
}

/// Letters, digits and `-_.:`, at most 128 bytes, with no leading dot or `..`.
fn plain_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && !s.starts_with('.')
        && !s.contains("..")
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
}

/// A model slug such as `claude-opus-5-5`.
fn slug(v: &Value) -> Option<String> {
    let s = v.as_str()?;
    let ok = !s.is_empty() && s.len() <= 100 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.:/@".contains(&b));
    ok.then(|| s.to_owned())
}

/// An ISO timestamp as upstream sends it; anything else is dropped.
fn time(v: &Value) -> Option<String> {
    let s = v.as_str()?;
    let ok = s.len() >= 10 && s.len() <= 40 && s.bytes().all(|b| b.is_ascii_digit() || b"TZ:+-.".contains(&b));
    ok.then(|| s.to_owned())
}

fn count(v: &Value) -> Option<f64> {
    v.as_f64().filter(|n| n.is_finite() && *n >= 0.0)
}

fn text(v: &Value, max: usize) -> Option<String> {
    Some(redact(v.as_str()?, max)).filter(|s| !s.is_empty())
}

/// One line of printable text with URL credentials and queries, bearer values, secret-named
/// `key=value` pairs and long opaque tokens masked, cut to `max` chars.
fn redact(text: &str, max: usize) -> String {
    cut(&redact_words(text), max)
}

/// [`redact`] without the cut; words end up joined by single spaces.
fn redact_words(text: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut after_bearer = false;
    for word in text.split(|c: char| c.is_whitespace() || c.is_control()).filter(|w| !w.is_empty()) {
        let masked = if after_bearer || opaque(word) {
            "[redacted]".to_owned()
        } else if let Some((scheme, rest)) = word.split_once("://") {
            let rest = rest.split(['?', '#']).next().unwrap_or_default();
            let rest = match (rest.find('@'), rest.find('/')) {
                (Some(at), slash) if slash.is_none_or(|s| at < s) => &rest[at + 1..],
                _ => rest,
            };
            let rest: Vec<&str> = rest.split('/').map(|seg| if opaque(seg) { "[redacted]" } else { seg }).collect();
            format!("{scheme}://{}", rest.join("/"))
        } else if let Some((key, _)) = word.split_once('=').filter(|(k, _)| secret_name(k)) {
            format!("{key}=[redacted]")
        } else {
            word.to_owned()
        };
        after_bearer = word.eq_ignore_ascii_case("bearer");
        out.push(masked);
    }
    out.join(" ")
}

/// `text` cut to `max` chars, with `…` when it was longer.
fn cut(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((at, _)) => format!("{}…", &text[..at]),
        None => text.to_owned(),
    }
}

fn secret_name(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    ["token", "secret", "password", "passwd", "key", "auth", "cookie", "session"].iter().any(|s| key.contains(s))
}

/// A long run of token characters with both letters and digits, like an API key or session id.
fn opaque(word: &str) -> bool {
    let core = word.trim_matches(|c: char| !c.is_ascii_alphanumeric());
    core.len() >= 32
        && core.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_+/=.".contains(&b))
        && core.bytes().any(|b| b.is_ascii_digit())
        && core.bytes().any(|b| b.is_ascii_alphabetic())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    fn list() -> Value {
        json!([{
            "threadId": "thread-main_1",
            "projectId": "p1",
            "name": "Main",
            "icon": "compass",
            "description": "Runs the house",
            "persona": "PERSONA-SECRET",
            "memory": [{ "id": "n1", "text": "MEMORY-SECRET" }],
            "lastNotification": "PREVIEW-SECRET",
            "ownSkills": [{ "name": "x", "body": "SKILL-SECRET" }],
            "starters": ["STARTER-SECRET"],
            "localNetwork": ["10.0.0.9:22"],
            "reactions": { "m1": "👍" },
            "modelSelection": { "instanceId": "claudeAgent", "model": "claude-opus-5-5" },
            "workerModel": { "instanceId": "oc", "model": "deepseek-v4.1-flash" },
            "dailyTokenCap": 20000000,
            "tokensToday": 1234,
            "usage": [],
            "createdAt": "2026-11-01T10:00:00.000Z",
            "historyFrom": "2026-12-01T00:00:00.000Z",
            "notifiedAt": "2026-12-12T09:30:00.000Z",
            "unread": true,
            "stopped": false,
            "resumesAt": null,
            "main": true,
            "noteCount": 7
        }, {
            "threadId": "bad id/../x",
            "name": "Broken"
        }, {
            "threadId": "t2",
            "name": "Watcher",
            "icon": "bad icon",
            "stopped": true,
            "stopReason": "Daily cap reached",
            "resumesAt": "2026-12-14T00:00:00.000Z",
            "muted": true,
            "standalone": true,
            "modelSelection": { "model": "rm -rf /; echo" }
        }])
    }

    fn bridge() -> Value {
        json!({
            "environments": [{ "environmentId": "env-1", "label": "Studio", "linkAccess": "read", "writes": false }],
            "grants": [
                { "botThreadId": "thread-main_1", "environmentId": "env-1", "access": "operate" },
                { "botThreadId": "t2", "environmentId": "env-2", "access": "admin" }
            ],
            "requests": [
                {
                    "id": "r1",
                    "botThreadId": "thread-main_1",
                    "status": "pending",
                    "proposal": { "prompt": "PROMPT-SECRET" }
                },
                { "id": "r2", "botThreadId": "thread-main_1", "status": "denied", "proposal": { "prompt": "x" } }
            ],
            "audit": [{ "detail": "AUDIT-SECRET" }]
        })
    }

    #[test]
    fn snapshot_keeps_only_allowlisted_fields() {
        let readiness = json!({
            "sandbox": "ready",
            "keyedInstances": ["claudeAgent"],
            "checks": [
                {
                    "id": "embedder",
                    "label": "Embedder",
                    "state": "error",
                    "detail": "Nothing answers at http://u:pw@10.0.0.4:11434/api?key=abc"
                },
                { "id": "BAD ID", "label": "x", "state": "ok", "detail": "" }
            ]
        });
        let snap = reduce(&list(), Some(&readiness), Some(&bridge()), Some("https://bots.example".into()));
        let out = serde_json::to_string(&snap).unwrap();
        for leak in ["SECRET", "10.0.0.9", "👍", "u:pw", "key=abc", "Broken", "rm -rf"] {
            assert!(!out.contains(leak), "{leak} leaked: {out}");
        }
        let main = &snap.bots[0];
        assert_eq!((main.id.as_str(), main.name.as_str()), ("thread-main_1", "Main"));
        assert_eq!(main.icon.as_deref(), Some("compass"));
        assert!(out.contains("\"icon\":\"compass\""), "{out}");
        assert_eq!(main.model.as_deref(), Some("claude-opus-5-5"));
        assert_eq!(main.grants, vec![Grant { environment: "Studio".into(), access: "operate" }]);
        assert_eq!(main.pending_requests, Some(1));
        assert!(main.unread && main.main && !main.stopped);
        let watcher = &snap.bots[1];
        assert_eq!(snap.bots.len(), 2);
        assert!(watcher.stopped && watcher.muted && watcher.standalone && watcher.grants.is_empty());
        assert_eq!(watcher.icon, None);
        assert_eq!(watcher.model, None);
        assert_eq!(watcher.resumes_at.as_deref(), Some("2026-12-14T00:00:00.000Z"));
        let checks = snap.readiness.unwrap();
        assert_eq!(checks.len(), 1);
        assert_eq!((checks[0].id.as_str(), checks[0].state), ("embedder", "error"));
        assert_eq!(checks[0].detail, "Nothing answers at http://10.0.0.4:11434/api");

        let partial = reduce(&list(), None, None, None);
        assert!(partial.readiness.is_none() && partial.environments.is_none());
        assert_eq!(partial.bots[0].pending_requests, None);
    }

    /// A turn item row of the bot's own thread at `at`, with `fields` merged into the item. Each
    /// row gets its own item id.
    fn row(at: &str, fields: Value) -> Value {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut item = json!({
            "id": format!("item-{n}"), "threadId": "thread-main_1", "runId": null, "startedAt": at,
            "updatedAt": at, "status": "completed", "attachments": []
        });
        item.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
        json!({ "position": 0, "visibility": "local", "sourceThreadId": "thread-main_1", "item": item })
    }

    fn said(at: &str, id: &str, by: &str, source: &str, text: &str) -> Value {
        row(
            at,
            json!({
                "type": "user_message", "messageId": id, "createdBy": by, "creationSource": source,
                "inputIntent": "turn_start", "text": text
            }),
        )
    }

    fn answered(at: &str, run: &str, text: &str) -> Value {
        row(
            at,
            json!({
                "type": "assistant_message", "messageId": "a", "runId": run, "text": text, "streaming": false
            }),
        )
    }

    fn thread(rows: Vec<Value>) -> Value {
        json!({
            "snapshotSequence": 9,
            "projection": {
                "thread": { "id": "thread-main_1" }, "messages": [], "turnItems": [], "visibleTurnItems": rows
            },
            "historyCursor": "c1",
            "hasMoreHistory": true,
            "latestLocalTurnOrdinal": 3
        })
    }

    const AT: &str = "2026-12-12T10:00:00.000Z";

    fn chat_rows() -> Vec<Value> {
        let mut rows = vec![
            said("2026-11-30T23:59:59.999Z", "m0", "user", "web", "CLEARED-SECRET"),
            said(AT, "m1", "user", "web", "Hello\n  indented line"),
            answered(AT, "r1", "See https://files.example/a.png?X-Amz-Signature=SIGNED-SECRET now"),
            said(AT, "tg:42:7", "user", "server", "From my phone"),
            row(
                AT,
                json!({ "type": "user_message", "messageId": "m2", "createdBy": "agent", "creationSource": "mcp",
                "senderThreadId": "t2", "inputIntent": "turn_start", "text": "Watcher reports in" }),
            ),
            row(
                AT,
                json!({ "type": "user_message", "messageId": "m3", "createdBy": "user", "creationSource": "mcp",
                "linkedSender": { "environmentId": "e", "threadId": "x", "title": "LINKED-TITLE-SECRET" },
                "inputIntent": "turn_start", "text": "Linked hello" }),
            ),
            said(AT, "m4", "user", "mcp", "Over MCP"),
            said(AT, "m5", "system", "server", "SYSTEM-SECRET"),
            row(
                AT,
                json!({ "type": "assistant_message", "messageId": "a2", "text": "OMITTED-SECRET",
                "textOmitted": true, "streaming": false }),
            ),
            row(
                AT,
                json!({ "type": "user_message", "messageId": "m6", "createdBy": "user", "creationSource": "web",
                "inputIntent": "turn_start", "text": "",
                "attachments": [{ "id": "f1", "previewUrl": "https://signed.example/x?sig=ATTACHMENT-SECRET" }] }),
            ),
            row(
                AT,
                json!({ "type": "user_message", "messageId": "bots:keepwarm:run-kw:1", "runId": "run-kw",
                "createdBy": "user", "creationSource": "server", "inputIntent": "turn_start",
                "text": "Reply with only: ok" }),
            ),
            answered(AT, "run-kw", "KEEPWARM-REPLY-SECRET"),
            row(AT, json!({ "type": "reasoning", "text": "REASONING-SECRET", "streaming": false })),
            row(AT, json!({ "type": "command_execution", "input": "TOOL-SECRET" })),
            row(AT, json!({ "type": "notification", "summary": "NOTICE-SECRET" })),
            row(
                AT,
                json!({ "type": "user_message", "messageId": "m7", "createdBy": "user", "creationSource": "web",
                "inputIntent": "queued_turn", "status": "pending", "text": "QUEUED-SECRET" }),
            ),
            answered(AT, "r2", "Still writing"),
        ];
        for prefix in ["compact", "keepwarm", "flush", "kickoff", "redirect", "example"] {
            rows.push(said(AT, &format!("bots:{prefix}:x"), "user", "server", "PREFIX-SECRET"));
        }
        let mut inherited = said(AT, "m8", "user", "web", "INHERITED-SECRET");
        inherited["visibility"] = json!("inherited");
        inherited["sourceThreadId"] = json!("parent");
        let mut other = said(AT, "m9", "user", "web", "OTHER-THREAD-SECRET");
        other["item"]["threadId"] = json!("t2");
        let mut unmarked = said(AT, "m10", "user", "web", "NO-VISIBILITY-SECRET");
        unmarked["visibility"] = Value::Null;
        rows.extend([inherited, other, unmarked]);
        rows[16]["item"]["streaming"] = json!(true);
        rows
    }

    #[test]
    fn conversation_keeps_only_attributed_plain_messages_after_history_from() {
        let snap = reduce(&list(), None, None, None);
        let rows = chat_rows();
        let conv = reduce_conversation(&thread(rows.clone()), &snap.bots[0], &snap.bots).unwrap();
        let out = serde_json::to_string(&conv).unwrap();
        assert!(!out.contains("SECRET"), "leaked: {out}");
        let seen: Vec<_> =
            conv.messages.iter().map(|m| (m.from, m.via, m.sender.as_deref(), m.text.as_deref())).collect();
        assert_eq!(
            seen,
            [
                ("owner", None, None, Some("Hello\n  indented line")),
                ("bot", None, None, Some("See https://files.example/a.png now")),
                ("owner", Some("telegram"), None, Some("From my phone")),
                ("agent", None, Some("Watcher"), Some("Watcher reports in")),
                ("linked", None, None, Some("Linked hello")),
                ("service", Some("mcp"), None, Some("Over MCP")),
                ("bot", None, None, None),
                ("owner", None, None, None),
                ("bot", None, None, Some("Still writing")),
            ]
        );
        assert!(conv.messages[8].streaming && !conv.messages[1].streaming);
        assert_eq!(conv.messages[0].at.as_deref(), Some(AT));
        // The window reaches back past the clear, so nothing older is left to open.
        assert!(!conv.earlier);
        assert_eq!(conv.cursor, None);
        assert_eq!(conv.sequence, 9);
        let ids: HashSet<&str> = conv.messages.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids.len(), conv.messages.len(), "ids are distinct");
        assert!(conv.messages.iter().all(|m| m.id.len() == 16 && !m.id.contains("item")));
        assert!(conv.messages.iter().all(|m| m.client_message_id.is_none()));
        // The same rows read as an older page keep their ids, so windows and pages merge by id.
        let page = reduce_page(&history_page(rows, Value::Null, false), &snap.bots[0], &snap.bots).unwrap();
        assert_eq!(page.messages, conv.messages);
    }

    #[test]
    fn owner_messages_sent_here_carry_their_client_id() {
        let snap = reduce(&list(), None, None, None);
        let id = "0f8fad5b-d9cb-469f-a165-70867728950e";
        let rows = vec![
            said(AT, &format!("superlab-{id}"), "user", "web", "From the hub"),
            said(AT, &format!("superlab-{id}"), "agent", "mcp", "Not the owner"),
            said(AT, "m2", "user", "web", "From the bots app"),
        ];
        let conv = reduce_conversation(&thread(rows), &snap.bots[0], &snap.bots).unwrap();
        let ids: Vec<_> = conv.messages.iter().map(|m| (m.from, m.client_message_id.as_deref())).collect();
        assert_eq!(ids, [("owner", Some(id)), ("agent", None), ("owner", None)]);
        let out = serde_json::to_value(&conv.messages[0]).unwrap();
        assert_eq!(out["clientMessageId"], id);
    }

    #[test]
    fn conversation_counts_older_turns_and_caps_messages() {
        let snap = reduce(&list(), None, None, None);
        let mut fresh = list();
        fresh[0]["historyFrom"] = Value::Null;
        let fresh = reduce(&fresh, None, None, None);
        let conv = reduce_conversation(&thread(vec![said(AT, "m1", "user", "web", "hi")]), &fresh.bots[0], &fresh.bots);
        let conv = conv.unwrap();
        assert!(conv.earlier, "hasMoreHistory with no clear means older turns exist");
        assert_eq!(conv.cursor.as_deref(), Some("c1"));

        let rows: Vec<Value> = (0..MAX_MESSAGES + 5).map(|i| said(AT, &format!("m{i}"), "user", "web", "hi")).collect();
        let conv = reduce_conversation(&thread(rows), &snap.bots[0], &snap.bots).unwrap();
        assert_eq!(conv.messages.len(), MAX_MESSAGES);
        assert!(conv.earlier);
        assert_eq!(conv.cursor, None, "a cut window cannot page on without skipping messages");
    }

    fn history_page(rows: Vec<Value>, next: Value, more: bool) -> Value {
        json!({ "snapshotSequence": 11, "items": rows, "nextCursor": next, "hasMoreHistory": more })
    }

    #[test]
    fn older_pages_use_the_same_rules_and_stop_at_the_clear() {
        let snap = reduce(&list(), None, None, None);
        let main = &snap.bots[0];
        let page = history_page(
            vec![said(AT, "m1", "user", "web", "older"), said(AT, "bots:compact:1", "user", "server", "SECRET")],
            json!("eyJ2IjoxfQ"),
            true,
        );
        let conv = reduce_page(&page, main, &snap.bots).unwrap();
        assert_eq!(conv.messages.len(), 1);
        assert_eq!((conv.earlier, conv.cursor.as_deref(), conv.sequence), (true, Some("eyJ2IjoxfQ"), 11));
        let cleared = history_page(
            vec![said("2026-11-30T00:00:00Z", "m0", "user", "web", "CLEARED"), said(AT, "m1", "user", "web", "kept")],
            json!("eyJ2IjoxfQ"),
            true,
        );
        let conv = reduce_page(&cleared, main, &snap.bots).unwrap();
        assert_eq!((conv.messages.len(), conv.earlier, conv.cursor), (1, false, None));
        let last = reduce_page(&history_page(vec![], Value::Null, false), main, &snap.bots).unwrap();
        assert_eq!((last.earlier, last.cursor), (false, None));
        for drift in [
            history_page(vec![], json!("has spaces"), true),
            history_page(vec![], json!(7), true),
            json!({ "snapshotSequence": 1, "items": [], "nextCursor": null }),
            json!({ "snapshotSequence": 1, "items": [], "nextCursor": null, "hasMoreHistory": false, "idTable": true }),
        ] {
            assert!(reduce_page(&drift, main, &snap.bots).is_none(), "{drift}");
        }
    }

    #[test]
    fn conversation_rejects_protocol_drift() {
        let snap = reduce(&list(), None, None, None);
        let main = &snap.bots[0];
        let ok = thread(vec![said(AT, "m1", "user", "web", "hi")]);
        assert!(reduce_conversation(&ok, main, &snap.bots).is_some());
        let mut wrong_thread = ok.clone();
        wrong_thread["projection"]["thread"]["id"] = json!("t2");
        let mut no_rows = ok.clone();
        no_rows["projection"]["visibleTurnItems"] = Value::Null;
        let mut id_table = ok.clone();
        id_table["idTable"] = json!(true);
        let mut omitted = ok.clone();
        omitted["turnItemsOmitLocalVisible"] = json!(true);
        let mut no_more = ok.clone();
        no_more["hasMoreHistory"] = Value::Null;
        for drift in [wrong_thread, no_rows, id_table, omitted, no_more, json!("x")] {
            assert!(reduce_conversation(&drift, main, &snap.bots).is_none(), "{drift}");
        }
        let mut odd = list();
        odd[0]["historyFrom"] = json!("yesterday");
        let snap = reduce(&odd, None, None, None);
        assert!(reduce_conversation(&ok, &snap.bots[0], &snap.bots).is_none(), "an unreadable clear fails closed");
    }

    #[test]
    fn stamps_order_by_time_and_reject_other_shapes() {
        let s = |t: &str| stamp(&json!(t));
        assert!(s("2026-12-01T00:00:00Z") < s("2026-12-01T00:00:00.5Z"));
        assert!(s("2026-12-01T00:00:00.500Z") == s("2026-12-01T00:00:00.5Z"));
        assert!(s("2026-11-30T23:59:59.999Z") < s("2026-12-01T00:00:00.000Z"));
        let bad =
            ["2026-12-01T00:00:00+00:00", "2026-12-01 00:00:00Z", "2026-12-01T00:00:00.Z", "2026-12-01T00:00Z", ""];
        for bad in bad {
            assert_eq!(s(bad), None, "{bad}");
        }
    }

    #[test]
    fn thread_ids_stay_one_plain_path_segment() {
        assert_eq!(segment("thread-main_1"), "thread-main_1");
        assert_eq!(segment("a.b:c"), "a%2Eb%3Ac");
        let long = "x".repeat(129);
        for bad in ["", ".", "..", "../x", "a/b", "a..b", ".hidden", "a b", "a?b", "a%2e", long.as_str()] {
            assert!(!plain_id(bad), "{bad}");
        }
        assert!(plain_id("01J-abc_def.v2:main"));
    }

    #[test]
    fn message_text_keeps_lines_and_masks_secrets() {
        assert_eq!(
            message_text("\n\nfirst\r\n\tcode()  here\nBearer abc\n\n"),
            "first\n\tcode() here\nBearer [redacted]"
        );
        let long = "line\n".repeat(MESSAGE_LINES + 3);
        assert!(message_text(&long).ends_with("line\n…"));
        assert_eq!(message_text(&"y".repeat(MESSAGE_CHARS + 1)).chars().count(), MESSAGE_CHARS + 1);
    }

    #[test]
    fn redact_masks_credentials_and_cuts_length() {
        assert_eq!(redact("Bearer abc.def", 100), "Bearer [redacted]");
        assert_eq!(redact("token=hunter2 ok", 100), "token=[redacted] ok");
        assert_eq!(redact("key sk-ant-api03-AbCdEfGh1234567890IjKlMnOpQrStUv", 100), "key [redacted]");
        assert_eq!(redact("see https://a:b@host/p?x=1#f now", 100), "see https://host/p now");
        let hook = "http://h/hooks/1/AbCdEfGh1234567890IjKlMnOpQrStUv99";
        assert_eq!(redact(hook, 100), "http://h/hooks/1/[redacted]");
        assert_eq!(redact("line\none\u{7}two", 100), "line one two");
        assert_eq!(redact("abcdef", 3), "abc…");
    }

    #[test]
    fn origins_are_plain_and_http_stays_on_loopback() {
        assert_eq!(origin("https://10.0.0.5:8443/").unwrap(), "https://10.0.0.5:8443");
        assert_eq!(origin("https://Bots.Example").unwrap(), "https://bots.example");
        assert_eq!(origin("http://127.0.0.1:3774").unwrap(), "http://127.0.0.1:3774");
        for bad in ["http://10.0.0.5:80", "https://u:p@h", "https://h/api", "https://h?x", "ftp://h", "h", "https://"] {
            assert!(origin(bad).is_err(), "{bad}");
        }
    }

    struct Dir(PathBuf);

    impl Dir {
        fn new(tag: &str) -> Self {
            let d = std::env::temp_dir().join(format!("superlab-bots-{tag}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&d);
            fs::create_dir_all(&d).unwrap();
            Self(fs::canonicalize(d).unwrap())
        }
        fn file(&self, name: &str, body: &str, mode: u32) -> PathBuf {
            let p = self.0.join(name);
            fs::write(&p, body).unwrap();
            fs::set_permissions(&p, fs::Permissions::from_mode(mode)).unwrap();
            p
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// A fake curl that records its argv and stdin per endpoint and answers with fixtures.
    fn fake(d: &Dir, readiness: &str) -> Bots {
        fake_with(d, readiness, "https://bots.internal:8443", false)
    }

    const TICKET: &str = "tk.abc-1_x";

    fn fake_with(d: &Dir, readiness: &str, base: &str, owner: bool) -> Bots {
        let dir = d.0.display();
        let script = format!(
            r#"#!/bin/sh
for last; do :; done
case "$last" in
*/list) f=list; out='{list}';;
*/preferences/set) f=zone; out='{{"timeZone":"Europe/Kyiv"}}';;
*/readiness) f=readiness; out='{readiness}';;
*/state) f=bridge; out='{bridge}';;
*/bounded) f=thread; out='{thread}';;
*view=conversation) f=history; out='{history}';;
*/websocket-ticket/rpc) f=ticket; out='{{"ticket":"{TICKET}","expiresAt":"2026-12-14T00:05:00.000Z"}}';;
*) exit 3;;
esac
printf '%s\n' "$@" > {dir}/argv-$f
cat > {dir}/body-$f
printf '%s' "$out"
"#,
            list = list(),
            bridge = bridge(),
            thread = thread(vec![said(AT, "m1", "user", "web", "hi")]),
            history = history_page(vec![said(AT, "m0", "user", "web", "older")], Value::Null, false),
        );
        let curl = d.file("curl", &script, 0o700);
        let header = d.file("header", "Authorization: Bearer unused\n", 0o600);
        let mut cfg = json!({
            "curl": curl,
            "base_url": base,
            "header_file": header,
            "ui_url": "https://bots.example",
            "timeout_secs": 2
        });
        if owner {
            cfg["owner_header_file"] = json!(d.file("owner", "Authorization: Bearer owner\n", 0o600));
        }
        Bots::load(&d.file("bots.json", &cfg.to_string(), 0o600)).unwrap()
    }

    fn argv(d: &Dir, f: &str) -> Vec<String> {
        fs::read_to_string(d.0.join(format!("argv-{f}"))).unwrap().lines().map(str::to_owned).collect()
    }

    #[test]
    fn native_presence_and_time_zone_use_separate_scopes() {
        use upstream::Transport;

        let d = Dir::new("zone");
        let read = fake(&d, "{}");
        assert!(matches!(read.set_time_zone("Europe/Kyiv"), Err(upstream::Failure::Off)));
        assert!(!d.0.join("argv-zone").exists());

        let bots = fake_with(&d, "{}", "http://127.0.0.1:3774", true);
        bots.list(json!({"client":"test","viewing":"thread-main_1"})).unwrap();
        bots.set_time_zone("Europe/Kyiv").unwrap();
        for (name, header) in [("list", "header"), ("zone", "owner")] {
            let args = argv(&d, name);
            assert!(args.contains(&format!("@{}", d.0.join(header).display())));
        }
        assert_eq!(fs::read_to_string(d.0.join("body-zone")).unwrap(), r#"{"timeZone":"Europe/Kyiv"}"#);
    }

    #[test]
    fn curl_posts_empty_bodies_to_the_three_read_paths_only() {
        let d = Dir::new("run");
        let bots = fake(&d, r#"{"sandbox":"off","keyedInstances":[],"checks":[{"id":"sandbox","state":"off"}]}"#);
        let snap = bots.snapshot().unwrap();
        assert_eq!(snap.ui.as_deref(), Some("https://bots.example"));
        assert_eq!(snap.bots.len(), 2);
        assert_eq!(snap.readiness.unwrap()[0].state, "off");
        for (f, path) in [("list", LIST), ("readiness", READINESS), ("bridge", BRIDGE)] {
            assert_eq!(fs::read_to_string(d.0.join(format!("body-{f}"))).unwrap(), "{}");
            let argv = fs::read_to_string(d.0.join(format!("argv-{f}"))).unwrap();
            let argv: Vec<&str> = argv.lines().collect();
            assert_eq!(argv[0], "--disable");
            assert_eq!(*argv.last().unwrap(), format!("https://bots.internal:8443{path}"));
            let at = argv.iter().position(|a| a.starts_with('@') && a.ends_with("/header")).unwrap();
            assert_eq!(argv[at - 1], "--header");
            assert!(argv.windows(2).any(|w| w == ["--proto", "=https"]));
            assert!(!argv.iter().any(|a| matches!(*a, "--config" | "-K" | "--location" | "-L")));
        }
        // Served from the cache: a second call does not run curl again.
        fs::remove_file(d.0.join("argv-list")).unwrap();
        bots.snapshot().unwrap();
        assert!(!d.0.join("argv-list").exists());
    }

    #[test]
    fn conversation_gets_only_a_listed_bot_over_the_protocol() {
        let d = Dir::new("chat");
        let bots = fake(&d, "{}");
        assert!(matches!(bots.conversation("../x", None), Err(ConversationError::BadId)));
        assert!(matches!(bots.conversation("t-unknown", None), Err(ConversationError::UnknownBot)));
        assert!(matches!(bots.conversation("thread-main_1", Some("a&b=c")), Err(ConversationError::BadCursor)));
        assert!(!d.0.join("argv-thread").exists() && !d.0.join("argv-history").exists());
        let conv = bots.conversation("thread-main_1", None).unwrap();
        assert_eq!(conv.messages[0].text.as_deref(), Some("hi"));
        assert_eq!(fs::read_to_string(d.0.join("body-thread")).unwrap(), "");
        for (f, url) in [
            ("thread", "https://bots.internal:8443/api/orchestration/threads/thread-main_1/bounded"),
            (
                "history",
                "https://bots.internal:8443/api/orchestration/threads/thread-main_1/history?cursor=eyJ2IjoxfQ&view=conversation",
            ),
        ] {
            if f == "history" {
                let page = bots.conversation("thread-main_1", Some("eyJ2IjoxfQ")).unwrap();
                assert_eq!((page.messages[0].text.as_deref(), page.earlier), (Some("older"), false));
            }
            let argv = argv(&d, f);
            assert_eq!(argv.last().unwrap(), url);
            assert!(argv.windows(2).any(|w| w == ["--header", PROTOCOL_HEADER]));
            assert!(argv.windows(2).any(|w| w == ["--max-redirs", "0"]));
            assert!(
                !argv.iter().any(|a| matches!(a.as_str(), "--data-binary" | "--location" | "-L" | "--request" | "-X"))
            );
            assert!(argv.iter().any(|a| a.ends_with("/header")) && !argv.iter().any(|a| a.ends_with("/owner")));
        }
    }

    const CLIENT_ID: &str = "0f8fad5b-d9cb-469f-a165-70867728950e";

    fn send_req(bot: &str, text: &str) -> SendRequest {
        SendRequest { bot: bot.into(), text: text.into(), client_message_id: CLIENT_ID.into() }
    }

    #[test]
    fn replies_are_off_without_an_owner_credential() {
        let d = Dir::new("off");
        let bots = fake(&d, "{}");
        assert!(!bots.snapshot().unwrap().capabilities.send);
        fs::remove_file(d.0.join("argv-list")).unwrap();
        assert_eq!(bots.send(&send_req("thread-main_1", "hi")), Err(Refusal::Off));
        assert!(!d.0.join("argv-list").exists() && !d.0.join("argv-ticket").exists());
    }

    type Reply = fn(&Value) -> Option<Value>;

    /// A bots server for one socket per entry of `replies`: it answers the upgrade, hands the
    /// request frame to the reply, and sends back what it returns, or closes without a reply on
    /// `None`. Returns each socket's request head and frame.
    fn rpc_server(replies: Vec<Reply>) -> (String, std::thread::JoinHandle<Vec<(String, Value)>>) {
        use std::io::Write;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(10);
            let mut seen = Vec::new();
            for reply in replies {
                let mut s = loop {
                    match listener.accept() {
                        Ok((s, _)) => break s,
                        Err(_) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
                        Err(e) => panic!("the hub never connected: {e}"),
                    }
                };
                s.set_nonblocking(false).unwrap();
                let head = ws::tests::accept_upgrade(&mut s);
                let (opcode, payload) = ws::tests::read_client_frame(&mut s);
                assert_eq!(opcode, 1);
                let request: Value = serde_json::from_slice(&payload).unwrap();
                if let Some(answer) = reply(&request) {
                    s.write_all(&ws::tests::server_frame(1, answer.to_string().as_bytes())).unwrap();
                    assert_eq!(ws::tests::read_client_frame(&mut s).0, 8, "the hub closes after the exit");
                }
                seen.push((head, request));
            }
            seen
        });
        (base, server)
    }

    fn success(_: &Value) -> Option<Value> {
        Some(
            json!([{ "_tag": "Pong" }, { "_tag": "Exit", "requestId": "1", "exit": { "_tag": "Success", "value": { "sequence": 42 } } }]),
        )
    }

    #[test]
    fn an_owner_reply_is_one_dispatch_over_a_minted_ticket() {
        let (base, server) = rpc_server(vec![success]);
        let d = Dir::new("send");
        let bots = fake_with(&d, "{}", &base, true);
        assert!(bots.snapshot().unwrap().capabilities.send);
        assert_eq!(bots.send(&send_req("thread-main_1", "Hello\n  bot")), Ok(Outcome::Accepted { sequence: 42 }));
        let (head, request) = server.join().unwrap().remove(0);
        assert!(head.starts_with(&format!("GET /ws?orchestrationProtocol=2&wsTicket={TICKET} HTTP/1.1\r\n")));
        assert!(!head.to_ascii_lowercase().contains("authorization") && !head.to_ascii_lowercase().contains("cookie"));
        assert_eq!(request["tag"], "orchestration.dispatchCommand");
        let p = &request["payload"];
        assert_eq!((p["type"].as_str(), p["threadId"].as_str()), (Some("message.dispatch"), Some("thread-main_1")));
        assert_eq!(p["commandId"], format!("superlab-{CLIENT_ID}"));
        assert_eq!(p["text"], "Hello\n  bot");
        // The ticket is minted with the owner credential alone, as a bodiless POST.
        let ticket = argv(&d, "ticket");
        assert_eq!(ticket.last().unwrap(), &format!("{base}{RPC_TICKET}"));
        assert!(ticket.iter().any(|a| a.ends_with("/owner")) && !ticket.iter().any(|a| a.ends_with("/header")));
        assert!(ticket.windows(2).any(|w| w == ["--header", "Content-Type:"]));
        assert_eq!(fs::read_to_string(d.0.join("body-ticket")).unwrap(), "");
        // The list was read fresh for the send, with the read-only credential.
        assert!(argv(&d, "list").iter().any(|a| a.ends_with("/header")));

        // A repeat of the accepted id is answered here: no ticket, no socket.
        fs::remove_file(d.0.join("argv-ticket")).unwrap();
        assert_eq!(bots.send(&send_req("thread-main_1", "Hello\n  bot")), Ok(Outcome::Accepted { sequence: 42 }));
        assert!(!d.0.join("argv-ticket").exists());
        assert_eq!(bots.send(&send_req("thread-main_1", "edited")), Err(Refusal::Conflict));
        assert_eq!(bots.send(&send_req("t2", "hi")).map(|_| ()), Err(Refusal::Stopped));
        assert_eq!(bots.send(&send_req("t-unknown", "hi")).map(|_| ()), Err(Refusal::UnknownBot));
        assert!(!d.0.join("argv-ticket").exists());
    }

    #[test]
    fn a_lost_reply_is_unknown_and_a_retry_reuses_the_command_id() {
        let (base, server) = rpc_server(vec![
            |_| None,
            |_| {
                Some(json!({ "_tag": "Exit", "requestId": "1", "exit": { "_tag": "Failure", "cause": [{ "_tag": "Fail",
                "error": { "_tag": "OrchestrationV2DispatchCommandError", "message": "event read failed after commit" } }] } }))
            },
            success,
        ]);
        let d = Dir::new("lost");
        let bots = fake_with(&d, "{}", &base, true);
        let first = bots.send(&send_req("thread-main_1", "hi")).unwrap();
        assert!(matches!(first, Outcome::Unknown(_)), "{first:?}");
        let curl = d.0.join("curl");
        let original = fs::read_to_string(&curl).unwrap();
        for step in ["list", "ticket"] {
            fs::write(&curl, original.replace(&format!("f={step};"), "exit 22;")).unwrap();
            let retry = bots.send(&send_req("thread-main_1", "hi")).unwrap();
            assert!(matches!(retry, Outcome::NotDispatched(_)), "{step}: {retry:?}");
        }
        fs::write(curl, original).unwrap();
        let request = send_req("thread-main_1", "hi");
        assert_eq!(bots.send(&request), Ok(Outcome::Unknown("Delivery unconfirmed.".into())));
        assert_eq!(bots.send(&request), Ok(Outcome::Accepted { sequence: 42 }));
        assert_eq!(bots.send(&request), Ok(Outcome::Accepted { sequence: 42 }));
        let seen = server.join().unwrap();
        assert_eq!(seen.len(), 3);
        assert_eq!(seen[0].1["payload"]["commandId"], format!("superlab-{CLIENT_ID}"));
        assert!(seen.iter().all(|(_, frame)| frame["payload"] == seen[0].1["payload"]));
    }

    #[test]
    fn missing_ticket_stops_before_dispatch() {
        let d = Dir::new("ticket");
        let bots = fake_with(&d, "{}", "http://127.0.0.1:9", true);
        // A curl that cannot mint a ticket: the socket is never opened.
        fs::write(d.0.join("curl"), "#!/bin/sh\nfor last; do :; done\ncase \"$last\" in */list) cat >/dev/null; printf '%s' '[{\"threadId\":\"thread-main_1\",\"name\":\"Main\"}]';; *) exit 22;; esac\n").unwrap();
        let other = SendRequest {
            client_message_id: "1f8fad5b-d9cb-469f-a165-70867728950e".into(),
            ..send_req("thread-main_1", "hi")
        };
        let outcome = bots.send(&other).unwrap();
        assert_eq!(outcome, Outcome::NotDispatched("the bots server did not open a session".into()));
    }

    #[test]
    fn a_failing_optional_read_still_serves_bots() {
        let d = Dir::new("partial");
        let snap = fake(&d, "not json").snapshot().unwrap();
        assert!(snap.readiness.is_none());
        assert_eq!(snap.bots.len(), 2);
    }

    #[test]
    fn config_must_be_private_and_https() {
        let d = Dir::new("cfg");
        let curl = d.file("curl", "#!/bin/sh\n", 0o700);
        let header = d.file("header", "Authorization: x\n", 0o600);
        let cfg = |base: &str| {
            json!({ "curl": curl, "base_url": base, "header_file": header, "timeout_secs": 5 }).to_string()
        };
        assert!(Bots::load(&d.file("ok.json", &cfg("https://h:8443"), 0o600)).is_ok());
        assert!(Bots::load(&d.file("open.json", &cfg("https://h:8443"), 0o644)).is_err());
        assert!(Bots::load(&d.file("http.json", &cfg("http://10.0.0.2:3774"), 0o600)).is_err());
        let loose = d.file("loose", "Authorization: x\n", 0o640);
        let cfg = json!({ "curl": curl, "base_url": "https://h", "header_file": loose, "timeout_secs": 5 });
        assert!(Bots::load(&d.file("h.json", &cfg.to_string(), 0o600)).is_err());
    }

    #[test]
    fn the_owner_credential_is_separate_private_and_loopback_only() {
        let d = Dir::new("owner-cfg");
        let curl = d.file("curl", "#!/bin/sh\n", 0o700);
        let header = d.file("header", "Authorization: x\n", 0o600);
        let owner = d.file("owner", "Authorization: y\n", 0o600);
        let cfg = |base: &str, owner: &Path| {
            json!({ "curl": curl, "base_url": base, "header_file": header, "owner_header_file": owner, "timeout_secs": 5 })
                .to_string()
        };
        let ok = Bots::load(&d.file("ok.json", &cfg("http://127.0.0.1:18774", &owner), 0o600)).unwrap();
        assert_eq!(ok.socket.as_deref(), Some("127.0.0.1:18774"));
        let default_port = Bots::load(&d.file("p.json", &cfg("http://localhost", &owner), 0o600)).unwrap();
        assert_eq!(default_port.socket.as_deref(), Some("localhost:80"));
        let ipv6 = Bots::load(&d.file("v6.json", &cfg("http://[::1]:3774", &owner), 0o600)).unwrap();
        assert_eq!(ipv6.socket.as_deref(), Some("[::1]:3774"));
        assert!(Bots::load(&d.file("tls.json", &cfg("https://h:8443", &owner), 0o600)).is_err(), "no TLS socket");
        assert!(Bots::load(&d.file("same.json", &cfg("http://127.0.0.1:1", &header), 0o600)).is_err());
        let linked = d.0.join("linked");
        fs::hard_link(&header, &linked).unwrap();
        assert!(Bots::load(&d.file("link.json", &cfg("http://127.0.0.1:1", &linked), 0o600)).is_err());
        let loose = d.file("loose", "Authorization: y\n", 0o644);
        assert!(Bots::load(&d.file("loose.json", &cfg("http://127.0.0.1:1", &loose), 0o600)).is_err());
        let unknown = json!({ "curl": curl, "base_url": "http://127.0.0.1:1", "header_file": header, "timeout_secs": 5,
            "owner_header": owner });
        assert!(Bots::load(&d.file("typo.json", &unknown.to_string(), 0o600)).is_err(), "unknown keys are refused");
    }
}
