//! Stdio MCP server: newline-delimited JSON-RPC 2.0 with optional Forge build tools.
//!
//! - `lookup(query, scope?)`, `read(id, cursor?)` and `search_notes(query, limit?,
//!   context?)` read from the [`Backend`].
//! - `request(kind, payload, idempotency_key)` appends to the shared Inbox.md or records a
//!   job, maintenance or incident request in the hub's activity log. Recording runs nothing.
//!
//! Filing is rate limited per session under a per-process ceiling, and the log keeps the
//! newest recorded requests. Output, inputs and error text are size-capped.

use crate::notes::{Access, Append, FileState, Vault, rev};
use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::{BufRead, Read, Write};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const PROTOCOL_VERSION: &str = "2025-06-18";
pub const SEARCH_TOOL: &str = notes_profile!(tool);

const INSTRUCTIONS: &str = concat!(
    "For lab questions, use ",
    notes_profile!(tool),
    " for ranked ",
    notes_profile!(name),
    " hits (exact IDs like CT9001 work) with snippets, a read cursor and the fleet records they name; open a hit with read(id, cursor). Use lookup then read for notes (scope notes) and fleet hosts, guests and storage (scope fleet). Use request with kind note_append and payload {path: \"Inbox.md\", text} to append directly to the shared inbox. Job, maintenance and incident requests are recorded in the hub's activity log; they run nothing."
);
const SUPPORTED_VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];
pub const MAX_LINE: usize = 256 * 1024;
const LOOKUP_LIMIT: usize = 10;
const PAGE: usize = 4000;
const MAX_ID: usize = 200;
const MAX_TITLE: usize = 120;
const MAX_SNIPPET: usize = 200;
const SEARCH_LIMIT: usize = 8;
const SEARCH_MAX: usize = 20;
/// Snippet text is capped in chars by the vault; this caps bytes for non-Latin text.
const SEARCH_SNIPPET: usize = 400;
const MAX_RELATED: usize = 5;
const MAX_ERROR: usize = 200;
/// Recorded job, maintenance and incident requests kept in the log. A row is at most ~5 KB
/// (a 4000-byte incident summary or 16 job args of 256 bytes), so this caps them near 2 MB. It stays under
/// the 500-pending cap of earlier binaries, so a rolled-back hub still accepts requests.
/// Inbox.md append receipts are never pruned: each one is what keeps its note from being
/// written twice.
const KEEP_REQUESTS: i64 = 400;
/// New rows one MCP session may store at once, then one more every [`REFILL`].
const BURST: u32 = 30;
const REFILL: Duration = Duration::from_secs(2);
/// Ceiling over all sessions in a process: four sessions at full rate.
const PROCESS_BURST: u32 = 120;
const PROCESS_REFILL: Duration = Duration::from_millis(500);
/// Replaces a field that looks like it holds a credential, in stored requests and summaries.
pub const WITHHELD: &str = "[withheld]";
const LABEL_NAME: usize = 48;
const LABEL_VERSION: usize = 24;
const SUBMITTER: &str = "mcp";
const INBOX: &str = "Inbox.md";
/// Reviewer recorded on legacy note requests the hub wrote to Inbox.md.
const HUB: &str = "hub";
/// Runaway guard for the append-only inbox; reads and saves of notes keep their own caps.
const INBOX_MAX_BYTES: u64 = 16 << 20;

const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;
const NOT_INITIALIZED: i64 = -32002;

// ---------------------------------------------------------------------------
// Read backend

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Item {
    pub id: String,
    pub title: String,
    pub snippet: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Doc {
    pub id: String,
    pub title: String,
    pub text: String,
}

/// Result of [`Backend::search_notes`].
#[derive(Debug, Clone)]
pub struct NoteSearch {
    pub notes: crate::notes::Found,
    pub fleet: Vec<Related>,
}

/// A fleet record named by the query or by the top notes.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Related {
    pub id: String,
    pub title: String,
    pub state: String,
    /// Seconds since its data was collected.
    pub age_s: Option<u64>,
}

/// Source for lookup, reads, search and the shared inbox. Implementations own
/// access control and redaction: return only text an agent may see, never transcripts or
/// secrets. `scope` is a short lowercase word such as `notes` or `status`; reject unknown ones.
pub trait Backend {
    fn lookup(&self, query: &str, scope: Option<&str>, limit: usize) -> Result<Vec<Item>>;
    fn read(&self, id: &str) -> Result<Option<Doc>>;
    /// The vault only when its root Inbox.md is shared with this agent.
    fn inbox(&self) -> Result<&Vault> {
        bail!("no notes vault configured")
    }
    /// Ranked note search; with `context`, also the fleet records it names.
    fn search_notes(&self, _query: &str, _limit: usize, _context: bool) -> Result<NoteSearch> {
        bail!("note search is not available")
    }
}

/// Shared notes are read-only except for direct appends to Inbox.md. Fleet
/// records come from the persisted status cache.
pub struct Lab {
    pub vault: Option<std::sync::Arc<crate::notes::Vault>>,
    /// Note path prefixes shared with MCP; empty shares no notes.
    pub notes_scope: Vec<String>,
    pub db: Connection,
    pub settings: crate::status::Settings,
}

struct Record {
    id: String,
    title: String,
    snippet: String,
    body: Value,
    /// Lowercase names agents use for it: host id; guest id, vmid, ct/vm id and name;
    /// storage name and host:name.
    keys: Vec<String>,
    ok_at: Option<u64>,
}

impl Lab {
    fn access(&self) -> Result<(&crate::notes::Vault, crate::notes::Access)> {
        let vault = self.vault.as_ref().context("no notes vault configured")?;
        ensure!(!self.notes_scope.is_empty(), "notes are not shared with MCP");
        Ok((vault, crate::notes::Access { read: self.notes_scope.clone(), write: vec![] }))
    }

    /// Fleet records from the persisted cache. Only `read` needs `bodies`; without them each
    /// record's body is null, which keeps lookups and search context cheap on large fleets.
    fn fleet(&self, bodies: bool) -> Result<Vec<Record>> {
        let cache = crate::status::load_cache(&self.db, &self.settings)?;
        let now = crate::now();
        let max_age = self.settings.max_age();
        let mut out = Vec::new();
        for (host, entry) in &cache.hosts {
            let stale = entry.stale(now, max_age);
            let meta = json!({ "host": host, "stale": stale, "ok_at": entry.ok_at, "error": entry.error });
            let host_keys = vec![host.to_lowercase()];
            let Some(r) = &entry.data else {
                out.push(Record {
                    id: format!("fleet:host:{host}"),
                    title: host.clone(),
                    snippet: "no data collected".into(),
                    body: if bodies { meta } else { Value::Null },
                    keys: host_keys,
                    ok_at: entry.ok_at,
                });
                continue;
            };
            let state = if stale { "stale" } else { "fresh" };
            let busy = r.cpu.as_ref().map_or("?".into(), |c| format!("{:.0}%", c.busy_pct));
            let body = if bodies {
                let mut report = serde_json::to_value(r)?;
                report["guests"] = json!(r.guests.len());
                report["storage"] = json!(r.storage.len());
                json!({ "meta": meta, "report": report })
            } else {
                Value::Null
            };
            out.push(Record {
                id: format!("fleet:host:{host}"),
                title: format!("{host} ({})", serde_json::to_value(r.kind)?.as_str().unwrap_or_default()),
                snippet: format!("{state}, cpu {busy}, {} guests, {} storage", r.guests.len(), r.storage.len()),
                body,
                keys: host_keys,
                ok_at: entry.ok_at,
            });
            for g in &r.guests {
                let status = serde_json::to_value(g.status)?;
                let tag = match g.kind {
                    crate::fleet::GuestKind::Vm => "vm",
                    crate::fleet::GuestKind::Container => "ct",
                };
                let mut keys = vec![g.id.to_lowercase(), g.vmid.to_string(), format!("{tag}{}", g.vmid)];
                keys.extend(g.name.as_ref().map(|n| n.to_lowercase()));
                out.push(Record {
                    id: format!("fleet:guest:{}", g.id),
                    title: g.name.clone().unwrap_or_else(|| g.id.clone()),
                    snippet: format!("{} {} on {host} ({state})", g.vmid, status.as_str().unwrap_or_default()),
                    body: if bodies { json!({ "meta": meta, "guest": g }) } else { Value::Null },
                    keys,
                    ok_at: entry.ok_at,
                });
            }
            for p in &r.storage {
                out.push(Record {
                    id: format!("fleet:storage:{host}:{}", p.name),
                    title: format!("{} on {host}", p.name),
                    snippet: format!(
                        "{} {} ({state})",
                        p.kind,
                        serde_json::to_value(p.status)?.as_str().unwrap_or_default()
                    ),
                    body: if bodies { json!({ "meta": meta, "storage": p }) } else { Value::Null },
                    keys: vec![p.name.to_lowercase(), format!("{host}:{}", p.name).to_lowercase()],
                    ok_at: entry.ok_at,
                });
            }
        }
        Ok(out)
    }

    /// Fleet records named exactly by, in order: a query word with digits or inner `-_./:`
    /// (ct729, hvx3/729, local-zfs); a plain query word (tank, backup), which can name a
    /// storage on every host; an ID-like word (letters and digits, such as CT729 or hvx2) in
    /// `titles`. Bare numbers under 100 never match.
    fn related(&self, query: &str, titles: &[&str]) -> Result<Vec<Related>> {
        let (ids, plain): (Vec<String>, Vec<String>) = words(query)
            .into_iter()
            .filter(|w| w.len() >= 3 || !w.chars().all(|c| c.is_ascii_digit()))
            .partition(|w| w.chars().any(|c| c.is_ascii_digit() || "-_./:".contains(c)));
        let named: Vec<String> = titles
            .iter()
            .flat_map(|t| words(t))
            .filter(|w| w.chars().any(|c| c.is_ascii_digit()) && w.chars().any(char::is_alphabetic))
            .collect();
        let tiers = [ids, plain, named];
        if tiers.iter().all(Vec::is_empty) {
            return Ok(vec![]);
        }
        let now = crate::now();
        let mut hits: Vec<(usize, Record)> = self
            .fleet(false)?
            .into_iter()
            .filter_map(|r| tiers.iter().position(|ws| r.keys.iter().any(|k| ws.contains(k))).map(|t| (t, r)))
            .collect();
        hits.sort_by_key(|h| h.0);
        Ok(hits
            .into_iter()
            .take(MAX_RELATED)
            .map(|(_, r)| Related {
                id: r.id,
                title: r.title,
                state: r.snippet,
                age_s: r.ok_at.map(|t| now.saturating_sub(t)),
            })
            .collect())
    }
}

/// Lowercase words, keeping the `-_./:` inside names like `demo-ci`, `hvx3/729` or `hvx3:local-zfs`.
fn words(s: &str) -> Vec<String> {
    s.split(|c: char| !(c.is_alphanumeric() || "-_./:".contains(c)))
        .map(|w| w.trim_matches(|c: char| !c.is_alphanumeric()).to_lowercase())
        .filter(|w| !w.is_empty())
        .collect()
}

impl Backend for Lab {
    fn inbox(&self) -> Result<&Vault> {
        let (vault, acc) = self.access()?;
        ensure!(acc.can_read(INBOX), "Inbox.md is not shared with MCP");
        Ok(vault)
    }

    fn lookup(&self, query: &str, scope: Option<&str>, limit: usize) -> Result<Vec<Item>> {
        let mut items = Vec::new();
        if matches!(scope, None | Some("notes")) {
            match self.access() {
                Ok((vault, acc)) => items.extend(vault.search(&acc, query, limit).into_iter().map(|h| Item {
                    id: format!("notes:{}", h.path),
                    title: h.title,
                    snippet: h.snippet,
                })),
                Err(e) if scope.is_some() => return Err(e),
                Err(_) => {}
            }
        }
        if matches!(scope, None | Some("fleet")) {
            let terms: Vec<String> = query.to_lowercase().split_whitespace().map(str::to_owned).collect();
            items.extend(
                self.fleet(false)?
                    .into_iter()
                    .filter(|r| {
                        let hay = format!("{} {} {}", r.id, r.title, r.snippet).to_lowercase();
                        terms.iter().all(|t| hay.contains(t.as_str()))
                    })
                    .map(|r| Item { id: r.id, title: r.title, snippet: r.snippet }),
            );
        }
        ensure!(matches!(scope, None | Some("notes" | "fleet")), "unknown scope; use notes or fleet");
        items.truncate(limit);
        Ok(items)
    }

    fn read(&self, id: &str) -> Result<Option<Doc>> {
        if let Some(path) = id.strip_prefix("notes:") {
            let (vault, acc) = self.access()?;
            return match vault.read(&acc, path) {
                Ok(n) => Ok(Some(Doc { id: id.into(), title: n.title, text: n.content })),
                Err(e) if matches!(e.downcast_ref(), Some(crate::notes::NoteError::NotFound)) => Ok(None),
                Err(e) => Err(e),
            };
        }
        if id.starts_with("fleet:") {
            return Ok(self.fleet(true)?.into_iter().find(|r| r.id == id).map(|r| Doc {
                id: r.id,
                title: r.title,
                text: serde_json::to_string_pretty(&r.body).unwrap_or_default(),
            }));
        }
        Ok(None)
    }

    fn search_notes(&self, query: &str, limit: usize, context: bool) -> Result<NoteSearch> {
        self.search_excluding(query, limit, context, &[])
    }
}

impl Lab {
    pub(crate) fn search_excluding(
        &self,
        query: &str,
        limit: usize,
        context: bool,
        excluded: &[String],
    ) -> Result<NoteSearch> {
        let (vault, acc) = self.access()?;
        let notes = vault.find_excluding(&acc, query, limit, excluded);
        let fleet = if context {
            let titles: Vec<&str> = notes.hits.iter().take(3).map(|h| h.title.as_str()).collect();
            self.related(query, &titles).unwrap_or_else(|e| {
                tracing::warn!("{SEARCH_TOOL} fleet context: {e:#}");
                vec![]
            })
        } else {
            vec![]
        };
        Ok(NoteSearch { notes, fleet })
    }
}

// ---------------------------------------------------------------------------
// Typed proposals

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NoteAppend {
    pub path: String,
    pub text: String,
}

/// Named job from the executor's allowlist; args are plain strings, never a command line.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Job {
    pub name: String,
    #[serde(default)]
    pub args: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Maintenance {
    pub target: String,
    pub action: String,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Incident {
    pub title: String,
    pub severity: Severity,
    pub summary: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Low,
    Medium,
    High,
    Critical,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "payload", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    NoteAppend(NoteAppend),
    Job(Job),
    Maintenance(Maintenance),
    Incident(Incident),
}

impl Request {
    /// Parses and validates an agent request. Errors are short and safe to show.
    pub fn parse(kind: &str, payload: Value) -> Result<Self, String> {
        let req: Request = serde_json::from_value(json!({ "kind": kind, "payload": payload })).map_err(|e| {
            if kind == "note_append" {
                // Serde may quote a malformed payload before it passes secret checks.
                "note_append requires only path and text strings".into()
            } else {
                clip(&format!("invalid request: {e}"), MAX_ERROR)
            }
        })?;
        req.validate()?;
        Ok(req)
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Self::NoteAppend(_) => "note_append",
            Self::Job(_) => "job",
            Self::Maintenance(_) => "maintenance",
            Self::Incident(_) => "incident",
        }
    }

    fn payload(&self) -> Value {
        let mut v = serde_json::to_value(self).unwrap_or_default();
        v["payload"].take()
    }

    fn validate(&self) -> Result<(), String> {
        match self {
            Self::NoteAppend(p) => {
                if p.path != INBOX {
                    return Err("note_append only accepts Inbox.md".into());
                }
                check_text("text", &p.text, 4000)?;
                if matches!(crate::notes::redact(&p.text), std::borrow::Cow::Owned(_)) {
                    return Err("text looks like it contains a secret".into());
                }
                Ok(())
            }
            Self::Job(p) => {
                check_ident("name", &p.name, 64)?;
                if p.args.len() > 16 {
                    return Err("job takes at most 16 args".into());
                }
                for (k, v) in &p.args {
                    check_ident("arg name", k, 32)?;
                    check_text("arg value", v, 256)?;
                }
                Ok(())
            }
            Self::Maintenance(p) => {
                check_ident("target", &p.target, 64)?;
                check_ident("action", &p.action, 64)?;
                check_text("reason", &p.reason, 1000)?;
                match &p.window {
                    Some(w) => check_text("window", w, 64),
                    None => Ok(()),
                }
            }
            Self::Incident(p) => {
                check_text("title", &p.title, 200)?;
                check_text("summary", &p.summary, 4000)
            }
        }
    }
}

fn check_ident(field: &str, s: &str, max: usize) -> Result<(), String> {
    let ok = !s.is_empty() && s.len() <= max && s.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c));
    if ok { Ok(()) } else { Err(format!("{field} must be 1-{max} chars of [A-Za-z0-9._-]")) }
}

fn check_text(field: &str, s: &str, max: usize) -> Result<(), String> {
    if s.trim().is_empty() || s.len() > max {
        return Err(format!("{field} must be 1-{max} bytes"));
    }
    if s.chars().any(|c| c.is_control() && c != '\n' && c != '\t') {
        return Err(format!("{field} contains control characters"));
    }
    if looks_secret(s) {
        return Err(format!("{field} looks like it contains a secret"));
    }
    Ok(())
}

fn check_key(k: &str) -> Result<(), String> {
    if looks_secret(k) {
        return Err("idempotency_key looks like a credential, choose another key".into());
    }
    let ok = (8..=128).contains(&k.len()) && k.chars().all(|c| c.is_ascii_alphanumeric() || "._:-".contains(c));
    if ok { Ok(()) } else { Err("idempotency_key must be 8-128 chars of [A-Za-z0-9._:-]".into()) }
}

/// Stricter than the filing checks, for text the log stores and shows: any credential word
/// at all, what [`looks_secret`] catches and what note redaction would mask.
/// Checked with invisible characters removed, so they cannot split a word.
pub fn secret_like(s: &str) -> bool {
    const WORDS: &[&str] = &[
        "password",
        "passwd",
        "secret",
        "token",
        "api_key",
        "apikey",
        "api-key",
        "private_key",
        "private key",
        "пароль",
    ];
    // Removing a tab or other invisible separator can join a token to the preceding word.
    if s.chars().any(invisible) && crate::notes::contains_secret_token(s) {
        return true;
    }
    let s: &str = &s.chars().filter(|&c| !invisible(c)).collect::<String>();
    let lower = s.to_lowercase();
    WORDS.iter().any(|w| lower.contains(w))
        || looks_secret(s)
        || matches!(crate::notes::redact(s), std::borrow::Cow::Owned(_))
}

/// Unicode `Cc` and `Cf`, variation selectors U+FE00-FE0F and tags U+E0000-E007F.
pub fn invisible(c: char) -> bool {
    c.is_control()
        || matches!(c,
            '\u{ad}' | '\u{600}'..='\u{605}' | '\u{61c}' | '\u{6dd}' | '\u{70f}' | '\u{890}'..='\u{891}'
            | '\u{8e2}' | '\u{180e}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}'
            | '\u{fe00}'..='\u{fe0f}' | '\u{feff}' | '\u{fff9}'..='\u{fffb}' | '\u{110bd}' | '\u{110cd}'
            | '\u{13430}'..='\u{1343f}' | '\u{1bca0}'..='\u{1bca3}' | '\u{1d173}'..='\u{1d17a}'
            | '\u{e0000}'..='\u{e007f}')
}

fn screen(s: &str) -> String {
    if secret_like(s) { WITHHELD.into() } else { s.into() }
}

impl Request {
    /// A copy with every free-text and name field that [`secret_like`] flags replaced by
    /// [`WITHHELD`]; flagged job argument names become `withheld-<n>`.
    pub fn screened(&self) -> Request {
        match self {
            Self::NoteAppend(n) => Self::NoteAppend(NoteAppend { path: n.path.clone(), text: screen(&n.text) }),
            Self::Job(j) => Self::Job(Job {
                name: screen(&j.name),
                args: j
                    .args
                    .iter()
                    .enumerate()
                    .map(|(i, (k, v))| (if secret_like(k) { format!("withheld-{i}") } else { k.clone() }, screen(v)))
                    .collect(),
            }),
            Self::Maintenance(m) => Self::Maintenance(Maintenance {
                target: screen(&m.target),
                action: screen(&m.action),
                reason: screen(&m.reason),
                window: m.window.as_deref().map(screen),
            }),
            Self::Incident(i) => {
                Self::Incident(Incident { title: screen(&i.title), severity: i.severity, summary: screen(&i.summary) })
            }
        }
    }
}

/// Coarse screen for credentials in agent-written text.
pub(crate) fn looks_secret(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    if lower.contains("private key-----") || lower.contains("begin openssh") {
        return true;
    }
    const KEYS: &[&str] = &["password", "passwd", "secret", "token", "api_key", "apikey"];
    for k in KEYS {
        let mut from = 0;
        while let Some(i) = lower[from..].find(k) {
            let at = from + i + k.len();
            let rest = lower[at..].trim_start_matches([' ', '"', '\'']);
            if rest.starts_with([':', '=']) && !rest[1..].trim().is_empty() {
                return true;
            }
            from = at;
        }
    }
    crate::notes::contains_secret_token(s)
}

// ---------------------------------------------------------------------------
// Activity log

/// Recorded requests are stored as `pending`, the only open value the table's CHECK
/// accepts in every binary. Approved and rejected rows are history from before review
/// was removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Recorded,
    Approved,
    Rejected,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Recorded => "recorded",
            Self::Approved => "approved",
            Self::Rejected => "rejected",
        }
    }

    pub fn parse(s: &str) -> Result<Self> {
        Ok(match s {
            "pending" => Self::Recorded,
            "approved" => Self::Approved,
            "rejected" => Self::Rejected,
            _ => bail!("unknown proposal status {s:?}"),
        })
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Proposal {
    pub id: i64,
    #[serde(flatten)]
    pub request: Request,
    pub status: Status,
    pub submitter: String,
    pub created: i64,
    pub reviewer: Option<String>,
    pub review_note: Option<String>,
    pub reviewed: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Submitted {
    pub id: i64,
    pub status: Status,
    pub replayed: bool,
}

pub fn init_schema(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS forge_clients(
            id INTEGER NOT NULL, created_ms INTEGER NOT NULL, snapshot TEXT NOT NULL, agent TEXT NOT NULL,
            PRIMARY KEY(id,created_ms,snapshot)
        );
        CREATE TABLE IF NOT EXISTS proposals(
            id INTEGER PRIMARY KEY,
            kind TEXT NOT NULL,
            payload TEXT NOT NULL,
            payload_sha TEXT NOT NULL,
            idem_key TEXT NOT NULL UNIQUE,
            submitter TEXT NOT NULL,
            status TEXT NOT NULL CHECK(status IN ('pending','approved','rejected')),
            created INTEGER NOT NULL,
            reviewer TEXT,
            review_note TEXT,
            reviewed INTEGER
        );
        CREATE INDEX IF NOT EXISTS proposals_status ON proposals(status, id);
        CREATE TABLE IF NOT EXISTS note_appends(
            idem_key TEXT PRIMARY KEY NOT NULL,
            payload_sha TEXT NOT NULL,
            result_rev TEXT NOT NULL,
            result_len INTEGER NOT NULL,
            written INTEGER NOT NULL DEFAULT 0
        );",
    )?;
    crate::ops::receipts::schema(conn)?;
    // Receipts for in-place appends. Rows from before these columns hold a whole-file
    // revision in result_rev/result_len instead; new rows leave those at '' and 0, which
    // an older binary reads as an unconfirmed write it never repeats.
    for (col, ty) in RECEIPT_COLUMNS {
        add_column(conn, "note_appends", col, ty)?;
    }
    // Activity log: when and by which self-reported client. Null in rows older binaries write.
    for (table, col, ty) in LOG_COLUMNS {
        add_column(conn, table, col, ty)?;
    }
    Ok(())
}

/// Adds a nullable column unless it exists, also when another process adds it first.
pub(crate) fn add_column(conn: &Connection, table: &str, col: &str, ty: &str) -> rusqlite::Result<()> {
    let has = |c: &Connection| -> rusqlite::Result<bool> {
        c.query_row(&format!("SELECT count(*) FROM pragma_table_info('{table}') WHERE name=?1"), [col], |r| {
            r.get::<_, i64>(0)
        })
        .map(|n| n > 0)
    };
    if !has(conn)?
        && let Err(e) = conn.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {col} {ty}"))
        && !has(conn)?
    {
        return Err(e);
    }
    Ok(())
}

const LOG_COLUMNS: [(&str, &str, &str); 3] =
    [("proposals", "agent", "TEXT"), ("note_appends", "created", "INTEGER"), ("note_appends", "agent", "TEXT")];

/// Crash recovery checks the planned position (pre_size). An outside append can
/// move our write, so Activity uses only the entry_offset verified at confirmation.
const RECEIPT_COLUMNS: [(&str, &str); 6] = [
    ("entry_sha", "TEXT"),
    ("entry_len", "INTEGER"),
    ("pre_ino", "INTEGER"),
    ("pre_size", "INTEGER"),
    ("pre_ctime", "INTEGER"),
    ("entry_offset", "INTEGER"),
];

const COLS: &str = "id, kind, payload, status, submitter, created, reviewer, review_note, reviewed";

fn proposal(r: &rusqlite::Row<'_>) -> Result<Proposal> {
    let (kind, payload, status): (String, String, String) = (r.get(1)?, r.get(2)?, r.get(3)?);
    let payload: Value = serde_json::from_str(&payload)?;
    Ok(Proposal {
        id: r.get(0)?,
        request: serde_json::from_value(json!({ "kind": kind, "payload": payload }))?,
        status: Status::parse(&status)?,
        submitter: r.get(4)?,
        created: r.get(5)?,
        reviewer: r.get(6)?,
        review_note: r.get(7)?,
        reviewed: r.get(8)?,
    })
}

pub fn get(conn: &Connection, id: i64) -> Result<Option<Proposal>> {
    let mut st = conn.prepare(&format!("SELECT {COLS} FROM proposals WHERE id=?1"))?;
    let mut rows = st.query([id])?;
    rows.next()?.map(proposal).transpose()
}

/// Approved and rejected requests from before review was removed, newest first; recorded
/// requests are in the activity log instead. Legacy note requests that the hub wrote to
/// Inbox.md stay in the database only.
pub fn history(conn: &Connection, status: Option<Status>, limit: usize) -> Result<Vec<Proposal>> {
    if status == Some(Status::Recorded) {
        return Ok(vec![]);
    }
    let mut st = conn.prepare(&format!(
        "SELECT {COLS} FROM proposals
            WHERE status IN ('approved','rejected') AND (?1 IS NULL OR status=?1)
              AND NOT (kind='note_append' AND reviewer IS ?3)
            ORDER BY id DESC LIMIT ?2"
    ))?;
    let mut rows = st.query(params![status.map(Status::as_str), limit.min(500) as i64, HUB])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        out.push(proposal(r)?);
    }
    Ok(out)
}

/// A note_appends row. `entry` is (entry_sha, entry_len, file state before the write);
/// None for rows written before in-place appends.
struct Receipt {
    payload_sha: String,
    written: bool,
    result_rev: String,
    result_len: i64,
    entry: Option<(String, i64, FileState)>,
}

/// Counts from [`Submitter::write_legacy_notes`].
#[derive(Debug, Default, PartialEq, Eq)]
pub struct LegacyNotes {
    pub written: usize,
    /// Fail today's checks; they stay pending and show as archived.
    pub archived: usize,
    /// Could not be written now and were skipped; they stay pending for the next start.
    pub left: usize,
}

/// Agent-side handle for inbox appends, recorded requests and their status.
pub struct Submitter {
    conn: Connection,
    /// Self-reported client label from `initialize`, already sanitised; display text only.
    agent: Option<String>,
}

impl Submitter {
    pub fn new(conn: Connection) -> Result<Self> {
        init_schema(&conn)?;
        Ok(Self { conn, agent: None })
    }

    /// Drops the oldest recorded requests beyond [`KEEP_REQUESTS`]. A pruned request's key is
    /// accepted again and logs a second row; nothing runs, so a duplicate row is acceptable.
    /// Approved and rejected history from before review was removed is kept. Inbox.md append
    /// receipts are never deleted, here or anywhere: they make "never written twice" true.
    pub fn prune(&self) -> Result<()> {
        self.conn.execute(
            "DELETE FROM proposals WHERE status='pending' AND kind!='note_append' AND id <=
               (SELECT id FROM proposals WHERE status='pending' AND kind!='note_append'
                ORDER BY id DESC LIMIT 1 OFFSET ?1)",
            [KEEP_REQUESTS],
        )?;
        Ok(())
    }

    /// Appends `text` to Inbox.md once per `key`. The vault lock spans the receipt and the
    /// write, also across MCP processes and backups. SQLite and the file cannot commit
    /// together, so the key is reserved durably with the file's state before the write and
    /// confirmed after it; an unconfirmed receipt is settled from the file, never by
    /// guessing. `legacy` is the id of the pending proposal that already holds `key`.
    fn append(&self, vault: &Vault, text: &str, key: &str, legacy: Option<i64>) -> Result<Value> {
        const UNCONFIRMED: &str =
            "prior write unconfirmed; check Inbox.md and, if the note is missing, send it with a new idempotency_key";
        let lock = vault.write_lock()?;
        let sha = sha_hex(text);
        let receipt = self
            .conn
            .query_row(
                "SELECT payload_sha, written, result_rev, result_len, entry_sha, entry_len, pre_ino, pre_size, pre_ctime
                 FROM note_appends WHERE idem_key=?1",
                [key],
                |r| {
                    Ok(Receipt {
                        payload_sha: r.get(0)?,
                        written: r.get(1)?,
                        result_rev: r.get(2)?,
                        result_len: r.get(3)?,
                        entry: match (r.get::<_, Option<String>>(4)?, r.get(5)?, r.get::<_, Option<i64>>(6)?, r.get::<_, Option<i64>>(7)?, r.get(8)?) {
                            (Some(sha), Some(len), Some(ino), Some(size), Some(ctime)) => {
                                Some((sha, len, FileState { ino: ino as u64, size: size as u64, ctime_ns: ctime }))
                            }
                            _ => None,
                        },
                    })
                },
            )
            .optional()?;
        let conflict = |reason: &str| json!({"path": INBOX, "status": "conflict", "error": reason});
        let duplicate = || json!({"path": INBOX, "status": "duplicate"});
        if let Some(r) = &receipt {
            if r.payload_sha != sha {
                return Ok(conflict("idempotency_key already used for a different request"));
            }
            if r.written {
                return Ok(duplicate());
            }
        }

        let acc = Access { read: vec![INBOX.into()], write: vec![INBOX.into()] };
        let mut reserved = receipt.is_some();
        // Each pass appends to the file the path names now; a pass ends early, with nothing
        // of the entry in a file anyone can open by name, when Inbox.md was replaced.
        for pass in 0..3 {
            let settle = pass == 0 && receipt.is_some();
            let Some(target) = lock.open_append(&acc, INBOX, !settle)? else {
                return Ok(conflict(UNCONFIRMED));
            };
            if let Some(r) = receipt.as_ref().filter(|_| settle) {
                let state = target.state()?;
                match &r.entry {
                    // Before in-place appends: the whole file the write produced.
                    None => {
                        let prefix = target.read_at(0, r.result_len as usize)?;
                        let Some(prefix) = prefix.filter(|p| rev(p) == r.result_rev) else {
                            return Ok(conflict(UNCONFIRMED));
                        };
                        #[cfg(test)]
                        crate::notes::fault::point("settled");
                        if !target.holds(0, &prefix)? {
                            return Ok(conflict(UNCONFIRMED));
                        }
                        self.confirm_append(key, None)?;
                        return Ok(duplicate());
                    }
                    Some((entry_sha, len, pre)) => {
                        let at = target.read_at(pre.size, *len as usize)?;
                        if let Some(at) = at.filter(|b| sha_hex_bytes(b) == *entry_sha) {
                            #[cfg(test)]
                            crate::notes::fault::point("settled");
                            if !target.holds(pre.size, &at)? {
                                return Ok(conflict(UNCONFIRMED));
                            }
                            self.confirm_append(key, Some(pre.size))?;
                            return Ok(duplicate());
                        }
                        // Any write or truncation since the reservation changes ctime. Accepted:
                        // a crash between reserving and writing burns the key unless the file
                        // is untouched since; the agent resends under a new one.
                        if state != *pre {
                            return Ok(conflict(UNCONFIRMED));
                        }
                    }
                }
            }

            let full = |size: u64, entry: &str| size + entry.len() as u64 > INBOX_MAX_BYTES;
            let (state, entry) = target.plan(text)?;
            ensure!(!full(state.size, &entry), "Inbox.md has reached 16 MiB; trim it to append");
            target.reserve(entry.len() as u64).context("Inbox.md append failed")?;
            // Planned again: the allocation may change the file's ctime.
            let (state, entry) = target.plan(text)?;
            ensure!(!full(state.size, &entry), "Inbox.md has reached 16 MiB; trim it to append");
            let (entry_sha, ino, size) = (sha_hex(&entry), state.ino as i64, state.size as i64);
            let n = if reserved {
                self.conn.execute(
                    "UPDATE note_appends SET entry_sha=?3, entry_len=?4, pre_ino=?5, pre_size=?6, pre_ctime=?7
                     WHERE idem_key=?1 AND payload_sha=?2 AND written=0",
                    params![key, sha, entry_sha, entry.len(), ino, size, state.ctime_ns],
                )?
            } else {
                // Both kinds of INSERT check the other table in the same SQLite write statement,
                // so a key names one note or one proposal; `legacy` is that proposal's own note.
                self.conn.execute(
                    "INSERT INTO note_appends(idem_key, payload_sha, result_rev, result_len,
                                              entry_sha, entry_len, pre_ino, pre_size, pre_ctime, created, agent)
                     SELECT ?1, ?2, '', 0, ?3, ?4, ?5, ?6, ?7, ?9, ?10
                     WHERE NOT EXISTS (SELECT 1 FROM proposals WHERE idem_key=?1 AND id IS NOT ?8)
                     ON CONFLICT(idem_key) DO NOTHING",
                    params![key, sha, entry_sha, entry.len(), ino, size, state.ctime_ns, legacy, now(), self.agent],
                )?
            };
            if n == 0 {
                return Ok(conflict("idempotency_key already used by another request"));
            }
            reserved = true;
            #[cfg(test)]
            crate::notes::fault::point("reserved");
            // A failure leaves the reservation unconfirmed: a retry finds a complete entry
            // or an untouched file, and anything else stays a conflict.
            match target
                .write(state, entry.as_bytes(), "notes: append to Inbox.md")
                .context("Inbox.md append failed")?
            {
                Append::Written(done) => {
                    #[cfg(test)]
                    crate::notes::fault::point("final");
                    // The last check; only the confirmation follows it.
                    if !target.holds(done.offset, entry.as_bytes())? {
                        return Ok(conflict(UNCONFIRMED));
                    }
                    self.confirm_append(key, Some(done.offset))?;
                    return Ok(
                        json!({"path": INBOX, "status": "written", "commit": done.commit, "commit_error": done.commit_error}),
                    );
                }
                Append::Moved => continue,
                Append::Gone(why) => return Ok(conflict(why)),
            }
        }
        bail!("Inbox.md kept changing during the append; send the note again with a new idempotency_key")
    }

    fn confirm_append(&self, key: &str, offset: Option<u64>) -> Result<()> {
        const UNCONFIRMED: &str = "Inbox.md saved but receipt unconfirmed; retry with the same idempotency_key";
        let n = self
            .conn
            .execute("UPDATE note_appends SET written=1, entry_offset=?2 WHERE idem_key=?1", params![key, offset])
            .context(UNCONFIRMED)?;
        ensure!(n == 1, UNCONFIRMED);
        Ok(())
    }

    /// Writes note requests filed for review before notes went straight to Inbox.md, in
    /// the order they were filed except for skipped ones, each under its own idempotency
    /// key, and marks each one approved by `hub`. Restarting at any point repeats nothing: a written note's receipt
    /// is confirmed before its proposal is marked. Requests that fail today's checks stay
    /// pending (shown as archived). A note that cannot be written now, such as one whose
    /// earlier attempt stays unconfirmed, is skipped and stays pending for the next start.
    pub fn write_legacy_notes(&self, vault: &Vault) -> Result<LegacyNotes> {
        if self.legacy_note_count()? == 0 {
            return Ok(LegacyNotes::default());
        }
        let rows: Vec<(i64, String, String)> = self
            .conn
            .prepare(
                "SELECT id, payload, idem_key FROM proposals WHERE kind='note_append' AND status='pending' ORDER BY id",
            )?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let mut out = LegacyNotes::default();
        for (id, payload, key) in &rows {
            if check_key(key).is_err() {
                out.archived += 1;
                continue;
            }
            let text = match serde_json::from_str(payload).ok().map(|p| Request::parse("note_append", p)) {
                Some(Ok(Request::NoteAppend(note))) => note.text,
                _ => {
                    out.archived += 1;
                    continue;
                }
            };
            match self.append(vault, &text, key, Some(*id)) {
                Ok(v) if v["status"] == "written" || v["status"] == "duplicate" => {}
                Ok(_) | Err(_) => {
                    out.left += 1;
                    continue;
                }
            }
            self.conn.execute(
                "UPDATE proposals SET status='approved', reviewer=?3, review_note='written to Inbox.md', reviewed=?2
                 WHERE id=?1 AND status='pending' AND kind='note_append'",
                params![id, now(), HUB],
            )?;
            out.written += 1;
        }
        Ok(out)
    }

    pub fn legacy_note_count(&self) -> Result<usize> {
        Ok(self.conn.query_row(
            "SELECT count(*) FROM proposals WHERE kind='note_append' AND status='pending'",
            [],
            |r| r.get(0),
        )?)
    }

    /// Records `req` once per `key`; recording runs nothing. Repeating the same request with
    /// the same key returns the original record; a different request under a used key is an
    /// error.
    pub fn submit(&self, req: &Request, key: &str) -> Result<Submitted> {
        check_key(key).map_err(anyhow::Error::msg)?;
        ensure!(!matches!(req, Request::NoteAppend(_)), "note appends go to Inbox.md");
        let payload = serde_json::to_string(&req.payload())?;
        let sha = sha_hex(&format!("{}\n{payload}", req.kind()));
        if let Some(s) = self.existing(key, &sha)? {
            return Ok(s);
        }
        // Keyed by what the agent sent, stored with credential-like fields withheld.
        let payload = serde_json::to_string(&req.screened().payload())?;
        let n = self.conn.execute(
            "INSERT INTO proposals(kind, payload, payload_sha, idem_key, submitter, status, created, agent)
             SELECT ?1, ?2, ?3, ?4, ?5, 'pending', ?6, ?7
             WHERE NOT EXISTS (SELECT 1 FROM note_appends WHERE idem_key=?4)
             ON CONFLICT(idem_key) DO NOTHING",
            params![req.kind(), payload, sha, key, SUBMITTER, now(), self.agent],
        )?;
        if n == 1 {
            return Ok(Submitted { id: self.conn.last_insert_rowid(), status: Status::Recorded, replayed: false });
        }
        self.existing(key, &sha)?.context("idempotency_key already used for a different request")
    }

    fn existing(&self, key: &str, sha: &str) -> Result<Option<Submitted>> {
        let row = self
            .conn
            .query_row("SELECT id, payload_sha, status FROM proposals WHERE idem_key=?1", [key], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))
            })
            .optional()?;
        let Some((id, have, status)) = row else { return Ok(None) };
        ensure!(have == sha, "idempotency_key already used for a different request");
        Ok(Some(Submitted { id, status: Status::parse(&status)?, replayed: true }))
    }

    pub fn status(&self, id: i64) -> Result<Option<Proposal>> {
        get(&self.conn, id)
    }
}

fn sha_hex(s: &str) -> String {
    sha_hex_bytes(s.as_bytes())
}

fn sha_hex_bytes(b: &[u8]) -> String {
    Sha256::digest(b).iter().map(|b| format!("{b:02x}")).collect()
}

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

fn clip(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &s[..end])
}

/// Token bucket for new rows. Each session has one, under one shared by the process.
pub struct Limiter {
    burst: f64,
    refill: Duration,
    /// Tokens left and when they were counted.
    state: Mutex<(f64, Instant)>,
}

impl Limiter {
    pub fn new(burst: u32, refill: Duration) -> Self {
        let burst = f64::from(burst.max(1));
        Self { burst, refill, state: Mutex::new((burst, Instant::now())) }
    }

    /// The ceiling shared by every session in this process.
    pub fn process() -> Arc<Self> {
        static LIMIT: OnceLock<Arc<Limiter>> = OnceLock::new();
        LIMIT.get_or_init(|| Arc::new(Limiter::new(PROCESS_BURST, PROCESS_REFILL))).clone()
    }

    fn tokens(&self, now: Instant, spend: f64) -> f64 {
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let earned = now.saturating_duration_since(st.1).as_secs_f64() / self.refill.as_secs_f64();
        // Racing sessions may both pass `check`; the small debt delays the next request.
        st.0 = ((st.0 + earned).min(self.burst) - spend).max(-self.burst);
        st.1 = now.max(st.1);
        st.0
    }

    /// Ok when a token is available at `now`, else the whole seconds until one is.
    pub fn check(&self, now: Instant) -> Result<(), u64> {
        let left = self.tokens(now, 0.0);
        if left >= 1.0 { Ok(()) } else { Err(((1.0 - left) * self.refill.as_secs_f64()).ceil().max(1.0) as u64) }
    }

    /// Spends a token for a row that was stored.
    pub fn charge(&self, now: Instant) {
        self.tokens(now, 1.0);
    }
}

/// `clientInfo.name` and `version` from `initialize` as one line of display text: letters,
/// digits, space and `._-+/@:()`, length-capped. Self-reported and unauthenticated.
pub fn agent_label(info: &Value) -> Option<String> {
    let part = |key: &str, max: usize| label_text(info.get(key).and_then(Value::as_str).unwrap_or_default(), max);
    let name = part("name", LABEL_NAME);
    if name.is_empty() {
        return None;
    }
    let version = part("version", LABEL_VERSION);
    if name == WITHHELD || version == WITHHELD {
        return Some(WITHHELD.into());
    }
    // Joining two harmless parts can form a credential phrase such as "private key".
    Some(if version.is_empty() { name } else { screen(&format!("{name} {version}")) })
}

/// Longest label [`agent_label`] returns.
pub const LABEL_MAX: usize = LABEL_NAME + 1 + LABEL_VERSION;

/// Screen both the raw input and the bounded display text. Activity also calls this
/// on stored labels, including unscreened rows from older hubs.
pub fn label_text(raw: &str, max: usize) -> String {
    if raw == WITHHELD || secret_like(raw) {
        return WITHHELD.into();
    }
    let kept: String = raw
        .chars()
        .take(4 * max)
        .map(|c| if c.is_ascii_alphanumeric() || "._-+/@:()".contains(c) { c } else { ' ' })
        .collect();
    let words = kept.split_whitespace().collect::<Vec<_>>().join(" ");
    screen(words.chars().take(max).collect::<String>().trim_end())
}

// ---------------------------------------------------------------------------
// JSON-RPC server

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    New,
    Initializing,
    Ready,
}

pub struct Server<B> {
    forge: Option<crate::ops::builds::Session>,
    backend: B,
    queue: Submitter,
    phase: Phase,
    /// This session's bucket.
    session: Limiter,
    /// The ceiling over all sessions; [`Limiter::process`] unless replaced.
    shared: Arc<Limiter>,
}

impl<B: Backend> Server<B> {
    /// One session: its own rate bucket under the process ceiling.
    pub fn new(backend: B, queue: Submitter) -> Self {
        Self {
            forge: None,
            backend,
            queue,
            phase: Phase::New,
            session: Limiter::new(BURST, REFILL),
            shared: Limiter::process(),
        }
    }

    pub(crate) fn with_ops(mut self, ops: Option<Arc<crate::ops::Ops>>) -> Self {
        self.forge = ops.and_then(crate::ops::builds::Session::open);
        self
    }

    /// Replaces the process ceiling.
    pub fn limited_by(mut self, shared: Arc<Limiter>) -> Self {
        self.shared = shared;
        self
    }

    /// Serves newline-delimited JSON-RPC until EOF. Oversized lines are skipped with an error.
    pub fn serve(&mut self, mut input: impl BufRead, mut output: impl Write) -> Result<()> {
        let mut buf = Vec::new();
        loop {
            buf.clear();
            let n = (&mut input).take(MAX_LINE as u64 + 1).read_until(b'\n', &mut buf)?;
            if n == 0 {
                return Ok(());
            }
            let reply = if buf.len() > MAX_LINE && buf.last() != Some(&b'\n') {
                skip_line(&mut input)?;
                Some(error(Value::Null, INVALID_REQUEST, "message too large"))
            } else {
                match std::str::from_utf8(&buf) {
                    Ok(line) => self.handle_line(line),
                    Err(_) => Some(error(Value::Null, PARSE_ERROR, "invalid UTF-8")),
                }
            };
            if let Some(v) = reply {
                serde_json::to_writer(&mut output, &v)?;
                output.write_all(b"\n")?;
                output.flush()?;
            }
        }
    }

    pub fn handle_line(&mut self, line: &str) -> Option<Value> {
        if line.trim().is_empty() {
            return None;
        }
        match serde_json::from_str::<Value>(line) {
            Ok(msg) => self.handle(msg),
            Err(_) => Some(error(Value::Null, PARSE_ERROR, "parse error")),
        }
    }

    /// Handles one message; returns the response, or `None` for notifications.
    pub fn handle(&mut self, msg: Value) -> Option<Value> {
        let Value::Object(obj) = msg else {
            return Some(error(Value::Null, INVALID_REQUEST, "expected a single JSON-RPC object"));
        };
        let id = obj.get("id").cloned();
        let valid_id = matches!(id, None | Some(Value::String(_)) | Some(Value::Number(_)));
        let reply_id = if valid_id { id.clone().unwrap_or(Value::Null) } else { Value::Null };
        if obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0") || !valid_id {
            return Some(error(reply_id, INVALID_REQUEST, "invalid JSON-RPC 2.0 message"));
        }
        let Some(method) = obj.get("method").and_then(Value::as_str) else {
            // Responses from the client need no reply; this server sends no requests.
            if obj.contains_key("result") || obj.contains_key("error") {
                return None;
            }
            return Some(error(reply_id, INVALID_REQUEST, "missing method"));
        };
        let params = obj.get("params").cloned().unwrap_or(Value::Null);
        if !matches!(params, Value::Null | Value::Object(_) | Value::Array(_)) {
            return Some(error(reply_id, INVALID_REQUEST, "params must be an object or array"));
        }
        let Some(id) = id else {
            if method == "notifications/initialized" && self.phase == Phase::Initializing {
                self.phase = Phase::Ready;
            }
            return None;
        };
        Some(match self.call(method, params) {
            Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
            Err((code, msg)) => error(id, code, &msg),
        })
    }

    fn call(&mut self, method: &str, params: Value) -> Result<Value, (i64, String)> {
        match (method, self.phase) {
            ("ping", _) => Ok(json!({})),
            ("initialize", Phase::New) => {
                self.phase = Phase::Initializing;
                self.queue.agent = params.get("clientInfo").and_then(agent_label);
                let asked = params.get("protocolVersion").and_then(Value::as_str).unwrap_or_default();
                let version = SUPPORTED_VERSIONS.iter().find(|v| **v == asked).copied().unwrap_or(PROTOCOL_VERSION);
                let mut init = json!({
                    "protocolVersion": version,
                    "capabilities": { "tools": { "listChanged": false } },
                    "serverInfo": { "name": "superlab", "version": env!("CARGO_PKG_VERSION") },
                    "instructions": if self.forge.is_some(){format!("For build or test requests go directly to forge_list for repositories, recipes, capacity and your jobs, then run forge_submit. No notes lookup is needed. Use forge_status or forge_stop for your builds. {INSTRUCTIONS}")}else{INSTRUCTIONS.into()},
                });
                if let Some(forge) = &mut self.forge {
                    init["_meta"] = json!({"forgeResume":forge.initialize(&self.queue.conn,&params)});
                }
                Ok(init)
            }
            ("initialize", _) => Err((INVALID_REQUEST, "already initialized".into())),
            (_, phase) if phase != Phase::Ready => Err((NOT_INITIALIZED, "server not initialized".into())),
            ("tools/list", _) => {
                let mut list = tools();
                if self.forge.is_some() {
                    list.as_array_mut().unwrap().extend(crate::ops::builds::tools());
                }
                Ok(json!({ "tools": list }))
            }
            ("tools/call", _) => self.tools_call(params),
            _ => Err((METHOD_NOT_FOUND, "method not found".into())),
        }
    }

    fn tools_call(&mut self, params: Value) -> Result<Value, (i64, String)> {
        #[derive(Deserialize)]
        struct Call {
            name: String,
            #[serde(default)]
            arguments: Option<Value>,
        }
        let call: Call =
            serde_json::from_value(params).map_err(|_| (INVALID_PARAMS, "expected {name, arguments}".to_string()))?;
        let args = call.arguments.unwrap_or_else(|| json!({}));
        let out = match call.name.as_str() {
            name if name.starts_with("forge_") && self.forge.is_some() => {
                let now = Instant::now();
                // The process ceiling protects activity-log writes. Forge has
                // independent per-connection limits and durable admission caps.
                if self.session.check(now).is_err() {
                    Err("Too many calls. Wait two seconds, then repeat the same call.".into())
                } else {
                    self.session.charge(now);
                    self.forge.as_mut().unwrap().call(name, args, &self.queue.conn, self.queue.agent.as_deref())
                }
            }
            "lookup" => self.lookup(args),
            "read" => self.read(args),
            "request" => self.request(args),
            SEARCH_TOOL => self.search_notes(args),
            _ => return Err((INVALID_PARAMS, "unknown tool".into())),
        };
        Ok(match out {
            Ok(v) => {
                let conflict = call.name == "request" && (v["status"] == "conflict" || v["status"] == "rate_limited");
                json!({ "content": [{ "type": "text", "text": v.to_string() }], "structuredContent": v, "isError": conflict })
            }
            Err(msg) => json!({ "content": [{ "type": "text", "text": clip(&msg, MAX_ERROR) }], "isError": true }),
        })
    }

    fn lookup(&self, v: Value) -> Result<Value, String> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct A {
            query: String,
            scope: Option<String>,
        }
        let a: A = args(v)?;
        let q = check_query(&a.query)?;
        if let Some(s) = &a.scope
            && (s.is_empty() || s.len() > 32 || !s.chars().all(|c| c.is_ascii_lowercase() || c == '_' || c == '-'))
        {
            return Err("scope must be a short lowercase word".into());
        }
        let items =
            self.backend.lookup(q, a.scope.as_deref(), LOOKUP_LIMIT).map_err(|e| format!("lookup failed: {e}"))?;
        let items: Vec<Value> = items
            .into_iter()
            .filter(|i| i.id.len() <= MAX_ID)
            .take(LOOKUP_LIMIT)
            .map(
                |i| json!({ "id": i.id, "title": clip(&i.title, MAX_TITLE), "snippet": clip(&i.snippet, MAX_SNIPPET) }),
            )
            .collect();
        Ok(json!({ "items": items }))
    }

    fn search_notes(&self, v: Value) -> Result<Value, String> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct A {
            query: String,
            limit: Option<usize>,
            context: Option<bool>,
        }
        let a: A = args(v)?;
        let q = check_query(&a.query)?;
        let limit = a.limit.unwrap_or(SEARCH_LIMIT);
        if !(1..=SEARCH_MAX).contains(&limit) {
            return Err(format!("limit must be 1-{SEARCH_MAX}"));
        }
        let found = self
            .backend
            .search_notes(q, limit, a.context.unwrap_or(true))
            .map_err(|e| format!("search failed: {e}"))?;
        let hits: Vec<Value> = found
            .notes
            .hits
            .iter()
            .map(|h| (format!("notes:{}", h.path), h))
            .filter(|(id, _)| id.len() <= MAX_ID)
            .take(limit)
            .map(|(id, h)| {
                let snippets: Vec<Value> = h
                    .snippets
                    .iter()
                    .take(2)
                    .map(|s| json!({ "line": s.line, "text": clip(&s.text, SEARCH_SNIPPET) }))
                    .collect();
                let mut hit = json!({
                    "id": id,
                    "title": clip(&h.title, MAX_TITLE),
                    "line": h.line,
                    "snippets": snippets,
                    "modified": h.modified,
                });
                if let Some(c) = h.cursor {
                    hit["cursor"] = json!(c.to_string());
                }
                if let Some(sec) = &h.section {
                    hit["section"] = json!(clip(sec, MAX_TITLE));
                }
                if !h.missing.is_empty() {
                    hit["missing"] = json!(h.missing);
                }
                hit
            })
            .collect();
        let fleet: Vec<Value> = found
            .fleet
            .iter()
            .filter(|r| r.id.len() <= MAX_ID)
            .take(MAX_RELATED)
            .map(|r| {
                json!({
                    "id": r.id,
                    "title": clip(&r.title, MAX_TITLE),
                    "state": clip(&r.state, MAX_SNIPPET),
                    "age_s": r.age_s,
                })
            })
            .collect();
        let mut out = json!({
            "hits": hits,
            "more": found.notes.more,
            "index": { "notes": found.notes.notes, "age_ms": found.notes.age_ms },
        });
        if !fleet.is_empty() {
            out["fleet"] = json!(fleet);
        }
        Ok(out)
    }

    fn read(&self, v: Value) -> Result<Value, String> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct A {
            id: String,
            cursor: Option<String>,
        }
        let a: A = args(v)?;
        if a.id.is_empty() || a.id.len() > MAX_ID || a.id.chars().any(char::is_control) {
            return Err("invalid id".into());
        }
        if let Some(n) = a.id.strip_prefix("proposal:") {
            let n: i64 = n.parse().map_err(|_| "invalid proposal id".to_string())?;
            let p = self.queue.status(n).map_err(|e| format!("status failed: {e}"))?.ok_or("no such proposal")?;
            let mut out = json!({
                "id": a.id,
                "kind": p.request.kind(),
                "status": if matches!(p.request, Request::NoteAppend(_)) && p.status == Status::Recorded {
                    "archived"
                } else {
                    p.status.as_str()
                },
            });
            if let Some(note) = p.review_note {
                out["review_note"] = json!(clip(&note, 500));
            }
            return Ok(out);
        }
        let start: usize = match &a.cursor {
            None => 0,
            Some(c) => c.parse().map_err(|_| "invalid cursor".to_string())?,
        };
        let doc = self.backend.read(&a.id).map_err(|e| format!("read failed: {e}"))?.ok_or("not found")?;
        let text = doc.text.as_str();
        if start > text.len() || !text.is_char_boundary(start) {
            return Err("invalid cursor".into());
        }
        let mut end = (start + PAGE).min(text.len());
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        let mut out = json!({ "id": a.id, "title": clip(&doc.title, MAX_TITLE), "text": &text[start..end] });
        if end < text.len() {
            out["next_cursor"] = json!(end.to_string());
        }
        Ok(out)
    }

    fn request(&self, v: Value) -> Result<Value, String> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct A {
            kind: String,
            payload: Value,
            idempotency_key: String,
        }
        let a: A = args(v)?;
        check_key(&a.idempotency_key)?;
        let req = Request::parse(&a.kind, a.payload)?;
        let now = Instant::now();
        if let (Err(secs), _) | (_, Err(secs)) = (self.session.check(now), self.shared.check(now)) {
            return Ok(json!({
                "status": "rate_limited",
                "retry_after_s": secs,
                "error": format!("too many requests; nothing was recorded; retry in {secs}s with the same idempotency_key"),
            }));
        }
        // Only a newly stored row is charged: never a replay, a duplicate, a key conflict
        // or a request that failed before anything was stored.
        let (out, stored) = if let Request::NoteAppend(note) = &req {
            let vault = self.backend.inbox().map_err(|e| e.to_string())?;
            let out = self.queue.append(vault, &note.text, &a.idempotency_key, None).map_err(|e| format!("{e:#}"))?;
            let stored = out["status"] == "written";
            (out, stored)
        } else {
            let s = self.queue.submit(&req, &a.idempotency_key).map_err(|e| e.to_string())?;
            (json!({ "id": format!("proposal:{}", s.id), "status": s.status, "replayed": s.replayed }), !s.replayed)
        };
        if stored {
            self.session.charge(now);
            self.shared.charge(now);
            if let Err(e) = self.queue.prune() {
                tracing::warn!("activity log retention: {e:#}");
            }
        }
        Ok(out)
    }
}

fn check_query(q: &str) -> Result<&str, String> {
    let q = q.trim();
    if q.is_empty() || q.len() > 200 || q.chars().any(char::is_control) {
        return Err("query must be 1-200 characters".into());
    }
    Ok(q)
}

fn args<T: serde::de::DeserializeOwned>(v: Value) -> Result<T, String> {
    serde_json::from_value(v).map_err(|e| format!("invalid arguments: {e}"))
}

fn error(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

fn skip_line(input: &mut impl BufRead) -> Result<()> {
    loop {
        let avail = input.fill_buf()?;
        if avail.is_empty() {
            return Ok(());
        }
        if let Some(i) = avail.iter().position(|&b| b == b'\n') {
            input.consume(i + 1);
            return Ok(());
        }
        let n = avail.len();
        input.consume(n);
    }
}

fn tools() -> Value {
    json!([
        {
            "name": "lookup",
            "description": "Search notes and fleet records (hosts, guests, storage). Returns up to 10 short hits; pass an id to read.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "minLength": 1, "maxLength": 200 },
                    "scope": { "type": "string", "maxLength": 32, "enum": ["notes", "fleet"], "description": "Optional area" }
                },
                "required": ["query"],
                "additionalProperties": false
            },
            "annotations": { "readOnlyHint": true }
        },
        {
            "name": "read",
            "description": "Read an item by id from lookup, or proposal:<n> for a recorded request's status. Returns ~4000-byte pages; pass next_cursor as cursor to continue.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": { "type": "string", "minLength": 1, "maxLength": 200 },
                    "cursor": { "type": "string" }
                },
                "required": ["id"],
                "additionalProperties": false
            },
            "annotations": { "readOnlyHint": true }
        },
        {
            "name": "request",
            "description": "note_append {path: \"Inbox.md\", text} writes directly to the shared inbox (4000 bytes max). Retry with the same idempotency_key and text for duplicate status. A key conflict writes nothing. Other kinds are recorded in the hub's activity log and run nothing: job {name, args?: {str: str}}, maintenance {target, action, reason, window?}, incident {title, severity: low|medium|high|critical, summary}. Retrying returns the original proposal:<n> id. status rate_limited recorded nothing; retry after retry_after_s with the same key.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "kind": { "type": "string", "enum": ["note_append", "job", "maintenance", "incident"] },
                    "payload": { "type": "object", "description": "For note_append use only path Inbox.md and non-secret text." },
                    "idempotency_key": { "type": "string", "minLength": 8, "maxLength": 128, "pattern": "^[A-Za-z0-9._:-]+$" }
                },
                "required": ["kind", "payload", "idempotency_key"],
                "additionalProperties": false
            },
            "annotations": { "readOnlyHint": false, "destructiveHint": false, "idempotentHint": true }
        },
        {
            "name": SEARCH_TOOL,
            "description": concat!("Fast ranked search of the shared ", notes_profile!(name), ": lab runbooks, hosts, guests, services and resources. Matches exact IDs and acronyms (CT9001, DEMO42, ZFS), titles, paths, headings and text; notes lacking more than half the words drop out. Each hit has an id, the line and section of its best snippet, and a cursor: call read with id and cursor to open the note there. With context (default true) it adds the fleet hosts, guests or storage that the query or top hits name, with state and age_s."),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "minLength": 1, "maxLength": 200, "description": "Words, IDs or a phrase" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": SEARCH_MAX, "description": "Hits to return, default 8" },
                    "context": { "type": "boolean", "description": "Add related fleet records, default true" }
                },
                "required": ["query"],
                "additionalProperties": false
            },
            "annotations": { "readOnlyHint": true }
        }
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct TempDb(PathBuf);

    impl TempDb {
        fn new() -> Self {
            static N: AtomicUsize = AtomicUsize::new(0);
            let n = N.fetch_add(1, Ordering::Relaxed);
            Self(std::env::temp_dir().join(format!("superlab-mcp-test-{}-{n}.db", std::process::id())))
        }
    }

    impl Drop for TempDb {
        fn drop(&mut self) {
            for ext in ["", "-wal", "-shm"] {
                let _ = std::fs::remove_file(format!("{}{ext}", self.0.display()));
            }
        }
    }

    struct Fake;

    impl Backend for Fake {
        fn lookup(&self, q: &str, _scope: Option<&str>, n: usize) -> Result<Vec<Item>> {
            ensure!(q != "boom", "backend down");
            Ok((0..15)
                .map(|i| Item { id: format!("notes/{i}.md"), title: format!("Note {i}"), snippet: q.repeat(100) })
                .take(n)
                .collect())
        }
        fn read(&self, id: &str) -> Result<Option<Doc>> {
            Ok((id == "notes/big.md").then(|| Doc { id: id.into(), title: "Big".into(), text: "é".repeat(3000) }))
        }
    }

    impl TempDb {
        fn conn(&self) -> Connection {
            Connection::open(&self.0).unwrap()
        }
    }

    /// Each test server gets its own limiter so parallel tests never share a budget.
    fn own_limit() -> Arc<Limiter> {
        Arc::new(Limiter::new(BURST, REFILL))
    }

    fn server(db: &TempDb) -> Server<Fake> {
        Server::new(Fake, Submitter::new(db.conn()).unwrap()).limited_by(own_limit())
    }

    fn rpc<B: Backend>(s: &mut Server<B>, v: Value) -> Value {
        s.handle(v).expect("response")
    }

    fn init<B: Backend>(s: &mut Server<B>) {
        let r = rpc(
            s,
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"0"}}}),
        );
        assert_eq!(r["result"]["protocolVersion"], PROTOCOL_VERSION);
        assert!(s.handle(json!({"jsonrpc":"2.0","method":"notifications/initialized"})).is_none());
    }

    fn call<B: Backend>(s: &mut Server<B>, name: &str, args: Value) -> Value {
        rpc(s, json!({"jsonrpc":"2.0","id":"c","method":"tools/call","params":{"name":name,"arguments":args}}))["result"].clone()
    }

    #[test]
    fn lifecycle() {
        let db = TempDb::new();
        let mut s = server(&db);
        let list = json!({"jsonrpc":"2.0","id":2,"method":"tools/list"});
        assert_eq!(rpc(&mut s, json!({"jsonrpc":"2.0","id":0,"method":"ping"}))["result"], json!({}));
        assert_eq!(rpc(&mut s, list.clone())["error"]["code"], NOT_INITIALIZED);

        let r = rpc(
            &mut s,
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"1999-01-01"}}),
        );
        assert_eq!(r["id"], 1);
        assert_eq!(r["result"]["protocolVersion"], PROTOCOL_VERSION);
        assert_eq!(r["result"]["capabilities"]["tools"]["listChanged"], false);
        assert_eq!(rpc(&mut s, list.clone())["error"]["code"], NOT_INITIALIZED);

        assert!(s.handle(json!({"jsonrpc":"2.0","method":"notifications/initialized"})).is_none());
        let names: Vec<_> = rpc(&mut s, list)["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(names, ["lookup", "read", "request", SEARCH_TOOL]);
        let again = rpc(&mut s, json!({"jsonrpc":"2.0","id":3,"method":"initialize","params":{}}));
        assert_eq!(again["error"]["code"], INVALID_REQUEST);
    }

    #[test]
    fn older_protocol_version_is_echoed() {
        let db = TempDb::new();
        let mut s = server(&db);
        let r = rpc(
            &mut s,
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05"}}),
        );
        assert_eq!(r["result"]["protocolVersion"], "2024-11-05");
    }

    #[test]
    fn invalid_messages() {
        let db = TempDb::new();
        let mut s = server(&db);
        init(&mut s);
        let e = s.handle_line("{oops").unwrap();
        assert_eq!((e["id"].clone(), e["error"]["code"].clone()), (Value::Null, json!(PARSE_ERROR)));
        assert!(s.handle_line("   ").is_none());
        assert_eq!(rpc(&mut s, json!([{"jsonrpc":"2.0","id":1,"method":"ping"}]))["error"]["code"], INVALID_REQUEST);
        let e = rpc(&mut s, json!({"id":7,"method":"ping"}));
        assert_eq!((e["id"].clone(), e["error"]["code"].clone()), (json!(7), json!(INVALID_REQUEST)));
        assert_eq!(rpc(&mut s, json!({"jsonrpc":"2.0","id":null,"method":"ping"}))["error"]["code"], INVALID_REQUEST);
        assert_eq!(rpc(&mut s, json!({"jsonrpc":"2.0","id":{},"method":"ping"}))["error"]["code"], INVALID_REQUEST);
        assert_eq!(
            rpc(&mut s, json!({"jsonrpc":"2.0","id":8,"method":"ping","params":3}))["error"]["code"],
            INVALID_REQUEST
        );
        assert_eq!(rpc(&mut s, json!({"jsonrpc":"2.0","id":9}))["error"]["code"], INVALID_REQUEST);
        let e = rpc(&mut s, json!({"jsonrpc":"2.0","id":"x","method":"shell/exec"}));
        assert_eq!((e["id"].clone(), e["error"]["code"].clone()), (json!("x"), json!(METHOD_NOT_FOUND)));
        assert!(s.handle(json!({"jsonrpc":"2.0","method":"shell/exec"})).is_none());
        assert!(s.handle(json!({"jsonrpc":"2.0","id":5,"result":{}})).is_none());
        let e =
            rpc(&mut s, json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"shell","arguments":{}}}));
        assert_eq!(e["error"]["code"], INVALID_PARAMS);
        let e = rpc(&mut s, json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{}}));
        assert_eq!(e["error"]["code"], INVALID_PARAMS);

        assert_eq!(call(&mut s, "lookup", json!({"query":"x","extra":1}))["isError"], true);
        assert_eq!(call(&mut s, "lookup", json!({"query":"   "}))["isError"], true);
        assert_eq!(call(&mut s, "lookup", json!({"query":"x","scope":"../etc"}))["isError"], true);
        assert_eq!(call(&mut s, "read", json!({}))["isError"], true);
        let e = call(&mut s, "lookup", json!({"query":"boom"}));
        assert_eq!(
            (e["isError"].clone(), e["content"][0]["text"].clone()),
            (json!(true), json!("lookup failed: backend down"))
        );
    }

    #[test]
    fn lookup_and_paged_read_are_bounded() {
        let db = TempDb::new();
        let mut s = server(&db);
        init(&mut s);
        let r = call(&mut s, "lookup", json!({"query":"disk","scope":"notes"}));
        assert_eq!(r["isError"], false);
        let items = r["structuredContent"]["items"].as_array().unwrap();
        assert_eq!(items.len(), LOOKUP_LIMIT);
        assert!(items.iter().all(|i| i["snippet"].as_str().unwrap().len() <= MAX_SNIPPET + 3));
        assert_eq!(r["content"][0]["text"].as_str().unwrap(), r["structuredContent"].to_string());

        let p1 = call(&mut s, "read", json!({"id":"notes/big.md"}))["structuredContent"].clone();
        assert_eq!(p1["text"].as_str().unwrap().len(), PAGE);
        let cursor = p1["next_cursor"].as_str().unwrap().to_string();
        let p2 = call(&mut s, "read", json!({"id":"notes/big.md","cursor":cursor}))["structuredContent"].clone();
        assert_eq!(p2["text"].as_str().unwrap().len(), 6000 - PAGE);
        assert!(p2.get("next_cursor").is_none());
        assert_eq!(call(&mut s, "read", json!({"id":"notes/big.md","cursor":"1"}))["isError"], true);
        assert_eq!(call(&mut s, "read", json!({"id":"notes/big.md","cursor":"99999"}))["isError"], true);
        assert_eq!(call(&mut s, "read", json!({"id":"notes/none.md"}))["content"][0]["text"], "not found");
    }

    #[test]
    fn request_is_idempotent_and_durable() {
        let db = TempDb::new();
        let mut s = server(&db);
        init(&mut s);
        let job = |payload: Value, key: &str| json!({"kind":"job","payload":payload,"idempotency_key":key});

        let first =
            call(&mut s, "request", job(json!({"name":"backup-notes"}), "key-0001"))["structuredContent"].clone();
        assert_eq!(first, json!({"id":"proposal:1","status":"recorded","replayed":false}));
        let again =
            call(&mut s, "request", job(json!({"args":{},"name":"backup-notes"}), "key-0001"))["structuredContent"]
                .clone();
        assert_eq!(again, json!({"id":"proposal:1","status":"recorded","replayed":true}));
        let clash = call(&mut s, "request", job(json!({"name":"prune"}), "key-0001"));
        assert_eq!(clash["isError"], true);
        assert!(clash["content"][0]["text"].as_str().unwrap().contains("different request"));

        // Survives a fresh connection.
        let q = Submitter::new(db.conn()).unwrap();
        let req = Request::parse("job", json!({"name":"backup-notes"})).unwrap();
        assert_eq!(q.submit(&req, "key-0001").unwrap(), Submitted { id: 1, status: Status::Recorded, replayed: true });
        assert_eq!(q.submit(&req, "key-0002").unwrap().id, 2);
    }

    fn rows(conn: &Connection, table: &str) -> i64 {
        conn.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0)).unwrap()
    }

    #[test]
    fn request_rejects_untyped_or_unsafe_payloads() {
        let db = TempDb::new();
        let mut s = server(&db);
        init(&mut s);
        let bad = [
            json!({"kind":"shell","payload":{"cmd":"rm -rf /"},"idempotency_key":"key-0001"}),
            json!({"kind":"job","payload":{"name":"x","cmd":"ls"},"idempotency_key":"key-0002"}),
            json!({"kind":"job","payload":{"name":"x; rm -rf /"},"idempotency_key":"key-0003"}),
            json!({"kind":"note_append","payload":{"path":"../etc/passwd.md","text":"hi"},"idempotency_key":"key-0004"}),
            json!({"kind":"note_append","payload":{"path":".git/config.md","text":"hi"},"idempotency_key":"key-0005"}),
            json!({"kind":"note_append","payload":{"path":"a.md","text":"token: hunter2hunter2"},"idempotency_key":"key-0006"}),
            json!({"kind":"incident","payload":{"title":"t","severity":"apocalyptic","summary":"s"},"idempotency_key":"key-0007"}),
            json!({"kind":"incident","payload":{"title":"t","severity":"low","summary":"x".repeat(5000)},"idempotency_key":"key-0008"}),
            json!({"kind":"job","payload":{"name":"x"},"idempotency_key":"k"}),
            json!({"kind":"job","payload":{"name":"x"}}),
        ];
        for args in bad {
            let r = call(&mut s, "request", args.clone());
            assert_eq!(r["isError"], true, "{args}");
            assert!(r["content"][0]["text"].as_str().unwrap().len() <= MAX_ERROR + 3);
        }
        assert_eq!(rows(&db.conn(), "proposals"), 0);
    }

    /// Requests are recorded and nothing can decide them; rows pending before the upgrade
    /// read as recorded, decided rows stay history.
    #[test]
    fn requests_are_recorded_and_old_decisions_stay_history() {
        let db = TempDb::new();
        let mut s = server(&db);
        init(&mut s);
        let args = json!({"kind":"incident","payload":{"title":"Disk full","severity":"high","summary":"root at 99%"},"idempotency_key":"inc-0001"});
        assert_eq!(call(&mut s, "request", args)["structuredContent"]["id"], "proposal:1");
        let args = json!({"kind":"job","payload":{"name":"rotate-logs"},"idempotency_key":"job-0001"});
        assert_eq!(call(&mut s, "request", args)["structuredContent"]["status"], "recorded");

        let conn = db.conn();
        // Stored exactly as earlier binaries store a pending row: no reviewer is invented.
        let stored: Vec<(String, Option<String>)> = conn
            .prepare("SELECT status, reviewer FROM proposals ORDER BY id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(stored, [("pending".into(), None), ("pending".into(), None)]);
        // A row an earlier binary filed and one an operator decided before the upgrade.
        conn.execute_batch(
            "INSERT INTO proposals(kind,payload,payload_sha,idem_key,submitter,status,created)
               VALUES('job','{\"name\":\"old\"}','x','old-00001','mcp','pending',5);
             INSERT INTO proposals(kind,payload,payload_sha,idem_key,submitter,status,created,reviewer,review_note,reviewed)
               VALUES('job','{\"name\":\"older\"}','y','old-00002','mcp','approved',4,'admin','go',6);",
        )
        .unwrap();
        let st = call(&mut s, "read", json!({"id":"proposal:1"}))["structuredContent"].clone();
        assert_eq!(st, json!({"id":"proposal:1","kind":"incident","status":"recorded"}));
        let st = call(&mut s, "read", json!({"id":"proposal:3"}))["structuredContent"].clone();
        assert_eq!(st, json!({"id":"proposal:3","kind":"job","status":"recorded"}));
        let st = call(&mut s, "read", json!({"id":"proposal:4"}))["structuredContent"].clone();
        assert_eq!(st, json!({"id":"proposal:4","kind":"job","status":"approved","review_note":"go"}));
        assert_eq!(call(&mut s, "read", json!({"id":"proposal:99"}))["isError"], true);
        assert_eq!(get(&conn, 3).unwrap().unwrap().status, Status::Recorded);

        let ids = |st| history(&conn, st, 10).unwrap().into_iter().map(|p| p.id).collect::<Vec<_>>();
        assert_eq!(ids(None), [4]);
        assert_eq!(ids(Some(Status::Approved)), [4]);
        assert!(ids(Some(Status::Recorded)).is_empty() && ids(Some(Status::Rejected)).is_empty());
        let p = get(&conn, 1).unwrap().unwrap();
        assert_eq!((p.reviewer.as_deref(), p.submitter.as_str()), (None, SUBMITTER));
        assert_eq!(serde_json::to_value(&p).unwrap()["payload"]["severity"], "high");
        // The agent-facing text no longer mentions review.
        let text = format!("{INSTRUCTIONS} {}", tools()).to_lowercase();
        assert!(!text.contains("review") && !text.contains("approv") && !text.contains("operator"), "{text}");
        assert!(text.contains("activity log") && text.contains("run nothing"));
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            static N: AtomicUsize = AtomicUsize::new(0);
            let n = N.fetch_add(1, Ordering::Relaxed);
            let d = std::env::temp_dir().join(format!("superlab-mcp-notes-{}-{n}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            std::fs::create_dir_all(&d).unwrap();
            Self(d)
        }

        fn write(&self, path: &str, text: &str) {
            let f = self.0.join(path);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, text).unwrap();
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A real `Lab` over a synthetic vault that rescans on every query, and two Proxmox
    /// hosts collected 30 seconds ago: `hvx1` with a `backup` pool, `hvx3` with two guests
    /// and a `local-zfs` pool.
    fn lab(db: &TempDb, notes: &TempDir, scope: &[&str]) -> Server<Lab> {
        let mut cfg = crate::notes::Config::new(&notes.0);
        cfg.git = false;
        cfg.lock_file = Some(notes.0.join(".notes.lock"));
        cfg.rescan_after = std::time::Duration::ZERO;
        let settings = crate::status::Settings {
            hosts: ["hvx1", "hvx3"]
                .map(|id| crate::fleet::HostSpec {
                    id: id.into(),
                    kind: crate::fleet::HostKind::Proxmox,
                    target: crate::fleet::Target::Local,
                })
                .into(),
            ..Default::default()
        };
        let report = |host: &str, pool: &str, guests: Value| -> crate::fleet::HostReport {
            serde_json::from_value(json!({
                "host": host, "kind": "proxmox", "collected_at": 1000, "duration_ms": 5, "reachable": true,
                "uptime_secs": 10, "cpu": null, "memory": null, "load": null, "pressure": null,
                "storage": [{"name": pool, "kind": "zfspool", "status": "available", "shared": false,
                             "total_bytes": 100, "used_bytes": 40, "available_bytes": 60}],
                "guests": guests, "backups": null, "errors": []
            }))
            .unwrap()
        };
        let hvx3 = report(
            "hvx3",
            "local-zfs",
            json!([
                {"id": "hvx3/729", "vmid": 729, "kind": "container", "name": "demo-ci", "node": "hvx3",
                 "status": "running", "template": false, "cpu_pct": 1.0, "cpus": 4.0, "mem_used_bytes": 1,
                 "mem_total_bytes": 2, "disk_used_bytes": 1, "disk_total_bytes": 3, "uptime_secs": 4},
                {"id": "hvx3/721", "vmid": 721, "kind": "vm", "name": "demo-ml", "node": "hvx3",
                 "status": "stopped", "template": false, "cpu_pct": null, "cpus": 8.0, "mem_used_bytes": null,
                 "mem_total_bytes": 2, "disk_used_bytes": null, "disk_total_bytes": 3, "uptime_secs": null}
            ]),
        );
        let at = crate::now() - 30;
        let mut cache = crate::status::Cache::default();
        for (host, r) in [("hvx1", report("hvx1", "backup", json!([]))), ("hvx3", hvx3)] {
            cache.hosts.insert(
                host.into(),
                crate::status::Entry { data: Some(r), ok_at: Some(at), attempt_at: Some(at), error: None },
            );
        }
        let conn = db.conn();
        crate::status::init_schema(&conn).unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO status_cache (id, data, saved_at) VALUES (1, ?1, ?2)",
            params![serde_json::to_string(&cache).unwrap(), at as i64],
        )
        .unwrap();
        let lab = Lab {
            vault: Some(std::sync::Arc::new(crate::notes::Vault::open(cfg).unwrap())),
            notes_scope: scope.iter().map(|s| s.to_string()).collect(),
            db: conn,
            settings,
        };
        Server::new(lab, Submitter::new(db.conn()).unwrap()).limited_by(own_limit())
    }

    fn hit_ids(r: &Value) -> Vec<String> {
        let hits = r["structuredContent"]["hits"].as_array().unwrap();
        hits.iter().map(|h| h["id"].as_str().unwrap().to_string()).collect()
    }

    fn append(key: &str, text: &str) -> Value {
        json!({"kind":"note_append","payload":{"path":"Inbox.md","text":text},"idempotency_key":key})
    }

    #[test]
    fn append_requires_the_exact_shared_inbox_and_safe_text() {
        use std::fs;
        let (db, notes) = (TempDb::new(), TempDir::new());
        let req = append("safe-note", "hello");
        let mut s = lab(&db, &notes, &["ops"]);
        init(&mut s);
        assert_eq!(call(&mut s, "request", req.clone())["isError"], true);
        s.backend.notes_scope.clear();
        assert_eq!(call(&mut s, "request", req.clone())["isError"], true);
        s.backend.notes_scope.push("/".into());
        let vault = s.backend.vault.take();
        assert_eq!(call(&mut s, "request", req.clone())["isError"], true);
        s.backend.vault = vault;
        let mut malformed = req.clone();
        malformed["payload"] = json!("token: hunter2");
        let result = call(&mut s, "request", malformed);
        assert_eq!(result["isError"], true);
        assert!(!result.to_string().contains("hunter2"));
        notes.write("ops/run.md", "owner");
        for path in ["ops/run.md", "ops/Inbox.md", "inbox.md", "./Inbox.md", " Inbox.md", "/Inbox.md", "../Inbox.md"] {
            let mut wrong = req.clone();
            wrong["payload"]["path"] = json!(path);
            assert_eq!(call(&mut s, "request", wrong)["isError"], true, "{path}");
        }
        for text in
            ["", "\t ", "x\0", "password=hunter2", "api-key: hunter2", "hf_01234567890123456789", &"x".repeat(4001)]
        {
            let result = call(&mut s, "request", append("safe-note", text));
            assert_eq!(result["isError"], true);
            assert!(!result.to_string().contains("hunter2"));
        }
        let path = notes.0.join(INBOX);
        assert!(!path.exists());
        let owner = notes.0.join("ops/run.md");
        std::os::unix::fs::symlink(&owner, &path).unwrap();
        assert_eq!(call(&mut s, "request", req.clone())["isError"], true);
        fs::remove_file(&path).unwrap();
        fs::hard_link(&owner, &path).unwrap();
        assert_eq!(call(&mut s, "request", req.clone())["isError"], true);
        fs::remove_file(&path).unwrap();
        assert_eq!(fs::read_to_string(owner).unwrap(), "owner");
        fs::create_dir(&path).unwrap();
        assert_eq!(call(&mut s, "request", req.clone())["isError"], true);
        fs::remove_dir(&path).unwrap();
        notes.write(INBOX, "owner");
        assert_eq!(call(&mut s, "request", req)["structuredContent"]["status"], "written");
        assert_eq!(fs::read_to_string(path).unwrap(), "owner\nhello\n");
        assert_eq!(rows(&db.conn(), "proposals"), 0);
    }

    fn inode(p: &std::path::Path) -> u64 {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(p).unwrap().ino()
    }

    fn status(r: &Value) -> &str {
        r["structuredContent"]["status"].as_str().unwrap_or("error")
    }

    /// Existing text never vetoes an entry: an inbox past the 256 KiB read cap, with a
    /// secret-looking line, invalid UTF-8 and no final newline takes appends in place.
    #[test]
    fn append_in_place_to_a_large_inbox_with_any_content() {
        use std::fs;
        let (db, notes) = (TempDb::new(), TempDir::new());
        let mut s = lab(&db, &notes, &["/"]);
        init(&mut s);
        let path = notes.0.join(INBOX);
        let mut body = "- old note\n".repeat(30_000).into_bytes();
        body.extend(b"token: hunter2-not-a-real-one\n\xff- no final newline");
        assert!(body.len() > 300 * 1024);
        fs::write(&path, &body).unwrap();
        let ino = inode(&path);

        let refused = call(&mut s, "request", append("note-0001", "password=hunter2"));
        assert_eq!(refused["isError"], true);
        assert!(!refused.to_string().contains("hunter2"));
        assert_eq!(fs::read(&path).unwrap(), body);

        assert_eq!(status(&call(&mut s, "request", append("note-0001", "first"))), "written");
        assert_eq!(status(&call(&mut s, "request", append("note-0002", "second\n"))), "written");
        assert_eq!(status(&call(&mut s, "request", append("note-0001", "first"))), "duplicate");
        body.extend(b"\nfirst\nsecond\n");
        assert_eq!(fs::read(&path).unwrap(), body);
        assert_eq!(inode(&path), ino);

        // A missing inbox is created.
        fs::remove_file(&path).unwrap();
        assert_eq!(status(&call(&mut s, "request", append("note-0003", "fresh"))), "written");
        assert_eq!(fs::read(&path).unwrap(), b"fresh\n");
    }

    #[test]
    fn inbox_stops_at_16_mib() {
        let (db, notes) = (TempDb::new(), TempDir::new());
        let mut s = lab(&db, &notes, &["/"]);
        init(&mut s);
        let path = notes.0.join(INBOX);
        let f = std::fs::File::create(&path).unwrap();
        // "ab" needs a separating newline and a final one: four bytes.
        f.set_len(INBOX_MAX_BYTES - 3).unwrap();
        let blocks = || std::os::unix::fs::MetadataExt::blocks(&std::fs::metadata(&path).unwrap());
        let before = blocks();
        let r = call(&mut s, "request", append("big-0001", "ab"));
        assert_eq!(r["isError"], true);
        assert!(r["content"][0]["text"].as_str().unwrap().contains("16 MiB"), "{r}");
        assert_eq!(std::fs::metadata(&path).unwrap().len(), INBOX_MAX_BYTES - 3);
        assert_eq!(blocks(), before, "a refused append allocates nothing");
        f.set_len(INBOX_MAX_BYTES - 4).unwrap();
        assert_eq!(status(&call(&mut s, "request", append("big-0001", "ab"))), "written");
        assert_eq!(std::fs::metadata(&path).unwrap().len(), INBOX_MAX_BYTES);
    }

    /// Another writer appending between our checks and our write keeps its bytes, in order.
    #[test]
    fn concurrent_outside_append_is_kept() {
        let (db, notes) = (TempDb::new(), TempDir::new());
        let mut s = lab(&db, &notes, &["/"]);
        init(&mut s);
        notes.write(INBOX, "base");
        let path = notes.0.join(INBOX);
        let ino = inode(&path);
        let other = path.clone();
        crate::notes::fault::at("checked", move || {
            let mut f = std::fs::OpenOptions::new().append(true).open(other).unwrap();
            f.write_all(b"\neditor line\n").unwrap();
        });
        assert_eq!(status(&call(&mut s, "request", append("race-0001", "ours"))), "written");
        // Our separator was chosen before the editor wrote; the editor's bytes stay whole.
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "base\neditor line\n\nours\n");
        assert_eq!(inode(&path), ino);

        let conn = db.conn();
        let planned: u64 = conn.query_row("SELECT pre_size FROM note_appends", [], |r| r.get(0)).unwrap();
        assert_eq!(planned, 4);
        let log = crate::agent_log::list(&conn, None, 1).unwrap();
        assert_eq!(log.entries[0].offset, Some(17));
    }

    #[test]
    fn outside_append_after_our_write_does_not_shift_activity() {
        let (db, notes) = (TempDb::new(), TempDir::new());
        let mut s = lab(&db, &notes, &["/"]);
        init(&mut s);
        notes.write(INBOX, "✓\n");
        let path = notes.0.join(INBOX);
        crate::notes::fault::at("written", move || {
            let mut f = std::fs::OpenOptions::new().append(true).open(path).unwrap();
            f.write_all(b"editor line\n").unwrap();
        });
        assert_eq!(status(&call(&mut s, "request", append("race-0002", "ours"))), "written");
        assert_eq!(std::fs::read_to_string(notes.0.join(INBOX)).unwrap(), "✓\nours\neditor line\n");
        let log = crate::agent_log::list(&db.conn(), None, 1).unwrap();
        assert_eq!(log.entries[0].offset, Some(4));
    }

    /// Nothing is ever cut back. A write that fails before any byte lands can be retried
    /// under the same key; a sync failure leaves the complete entry, which a retry
    /// confirms; a short write is completed while the file still ends with our bytes,
    /// otherwise what landed stays, the key stays unconfirmed and a new key writes the note.
    #[test]
    fn failed_writes_leave_every_byte_in_place() {
        use crate::notes::fault;
        use std::fs;
        let (db, notes) = (TempDb::new(), TempDir::new());
        let mut s = lab(&db, &notes, &["/"]);
        init(&mut s);
        let path = notes.0.join(INBOX);
        let err = |r: &Value| r["content"][0]["text"].as_str().unwrap_or("").to_string();

        // Full disk before any byte: the new empty inbox stays, the same key retries.
        fault::short_write(0, false);
        let r = call(&mut s, "request", append("full-0001", "first"));
        assert!(err(&r).contains("nothing was written"), "{r}");
        assert_eq!(fs::read(&path).unwrap(), b"");
        assert_eq!(status(&call(&mut s, "request", append("full-0001", "first"))), "written");

        // A failed sync after a complete write: the retry finds the entry.
        fault::fail_sync();
        let r = call(&mut s, "request", append("full-0002", "second"));
        assert!(err(&r).contains("not synced"), "{r}");
        assert_eq!(status(&call(&mut s, "request", append("full-0002", "second"))), "duplicate");
        assert_eq!(fs::read(&path).unwrap(), b"first\nsecond\n");

        // A short write is completed.
        fault::short_write(2, false);
        assert_eq!(status(&call(&mut s, "request", append("full-0003", "third"))), "written");
        assert_eq!(fs::read(&path).unwrap(), b"first\nsecond\nthird\n");

        // A short write that cannot be completed: the partial bytes stay.
        fault::short_write(2, true);
        let r = call(&mut s, "request", append("full-0004", "fourth"));
        assert!(err(&r).contains("2 of 7 bytes"), "{r}");
        assert_eq!(fs::read(&path).unwrap(), b"first\nsecond\nthird\nfo");
        let stuck = call(&mut s, "request", append("full-0004", "fourth"));
        assert_eq!(status(&stuck), "conflict");
        assert!(stuck["structuredContent"]["error"].as_str().unwrap().contains("new idempotency_key"));
        assert_eq!(status(&call(&mut s, "request", append("full-0005", "fourth"))), "written");
        assert_eq!(fs::read(&path).unwrap(), b"first\nsecond\nthird\nfo\nfourth\n");

        // Someone appends after our partial bytes: we stop and keep both.
        let other = path.clone();
        fault::at("short", move || {
            fs::OpenOptions::new().append(true).open(other).unwrap().write_all(b"editor\n").unwrap();
        });
        fault::short_write(3, false);
        let r = call(&mut s, "request", append("full-0006", "sixth"));
        assert!(err(&r).contains("3 of 6 bytes"), "{r}");
        assert_eq!(fs::read(&path).unwrap(), b"first\nsecond\nthird\nfo\nfourth\nsixeditor\n");
    }

    /// An outside O_APPEND between any two steps of an append and its commit: every byte
    /// of it stays, in one piece, our entry lands at most once and HEAD only ever holds a
    /// prefix of the file on disk.
    #[test]
    fn outside_appends_between_any_two_steps_are_kept() {
        let points = |short: bool| {
            let (db, notes) = (TempDb::new(), TempDir::new());
            git_ok(&notes.0, &["init", "-q"]);
            notes.write(INBOX, "# Inbox\n");
            git_ok(&notes.0, &["add", "."]);
            git_ok(&notes.0, &["commit", "-qm", "init"]);
            let mut s = git_lab(&db, &notes);
            crate::notes::fault::seen();
            if short {
                crate::notes::fault::short_write(2, false);
            }
            assert_eq!(status(&call(&mut s, "request", append("seen-0001", "seen"))), "written");
            crate::notes::fault::seen()
        };
        let all: Vec<_> = [points(false), points(true)].concat();
        for p in ["git", "opened", "allocated", "planned", "reserved", "checked", "short", "written", "synced"] {
            assert!(all.contains(&p), "{p} not reached: {all:?}");
        }
        for p in ["verified", "ref", "index"] {
            assert!(all.contains(&p), "{p} not reached: {all:?}");
        }
        let mut points: Vec<_> = all.clone();
        points.sort();
        points.dedup();
        for short in [false, true] {
            for &p in &points {
                if p == "short" && !short {
                    continue;
                }
                let (db, notes) = (TempDb::new(), TempDir::new());
                git_ok(&notes.0, &["init", "-q"]);
                notes.write(INBOX, "# Inbox\n- owner note");
                git_ok(&notes.0, &["add", "."]);
                git_ok(&notes.0, &["commit", "-qm", "init"]);
                let mut s = git_lab(&db, &notes);
                let path = notes.0.join(INBOX);
                crate::notes::fault::at(p, move || {
                    let mut f = std::fs::OpenOptions::new().append(true).open(path).unwrap();
                    f.write_all(b"\n- OUTSIDE LINE\n").unwrap();
                });
                if short {
                    crate::notes::fault::short_write(3, false);
                }
                let r = call(&mut s, "request", append("race-0001", "agent entry"));
                crate::notes::fault::at("none", || {});
                let body = std::fs::read_to_string(notes.0.join(INBOX)).unwrap();
                let ctx = format!("point {p} short {short}: {r} {body:?}");
                assert!(body.starts_with("# Inbox\n- owner note"), "{ctx}");
                assert_eq!(body.matches("\n- OUTSIDE LINE\n").count(), 1, "{ctx}");
                assert!(body.matches("agent entry").count() <= 1, "{ctx}");
                if !(short && p == "short") {
                    assert_eq!(status(&r), "written", "{ctx}");
                    assert_eq!(body.matches("agent entry").count(), 1, "{ctx}");
                }
                assert!(body.starts_with(&git_ok(&notes.0, &["show", "HEAD:Inbox.md"])), "{ctx}");
            }
        }
    }

    /// An editor saving Inbox.md by rename at any step: the editor's file is never touched
    /// except by an append at its end, the entry is in it once when the rename came before
    /// the append was checked, no other file gets it, and the hub says "written" only when
    /// the file the path names holds the entry. A late rename leaves the key unconfirmed.
    #[test]
    fn editor_save_by_rename_at_any_step() {
        let mut points = vec!["git", "opened", "allocated", "planned", "reserved", "checked", "written", "synced"];
        let late = ["verified", "ref", "index", "final"];
        points.extend(late);
        for p in points {
            let (db, notes) = (TempDb::new(), TempDir::new());
            git_ok(&notes.0, &["init", "-q"]);
            notes.write(INBOX, "# Inbox\n");
            git_ok(&notes.0, &["add", "."]);
            git_ok(&notes.0, &["commit", "-qm", "init"]);
            let mut s = git_lab(&db, &notes);
            let dir = notes.0.clone();
            let saved = std::rc::Rc::new(std::cell::RefCell::new(String::new()));
            let editor = saved.clone();
            crate::notes::fault::at(p, move || {
                let mut text = std::fs::read_to_string(dir.join(INBOX)).unwrap();
                text = text.replace("agent entry\n", "");
                text.push_str("- editor line\n");
                std::fs::write(dir.join(".Inbox.md.swp"), &text).unwrap();
                std::fs::rename(dir.join(".Inbox.md.swp"), dir.join(INBOX)).unwrap();
                *editor.borrow_mut() = text;
            });
            let r = call(&mut s, "request", append("swap-0001", "agent entry"));
            crate::notes::fault::at("none", || {});
            let body = std::fs::read_to_string(notes.0.join(INBOX)).unwrap();
            let ctx = format!("point {p}: {r} {body:?}");
            if late.contains(&p) {
                // Renamed over after the write was checked: the editor's file, untouched,
                // and no "written" for an entry it does not hold.
                assert_eq!(status(&r), "conflict", "{ctx}");
                assert_eq!(body, *saved.borrow(), "{ctx}");
                assert_eq!(status(&call(&mut s, "request", append("swap-0001", "agent entry"))), "conflict");
            } else {
                assert_eq!(status(&r), "written", "{ctx}");
                assert_eq!(body, format!("{}agent entry\n", saved.borrow()), "{ctx}");
            }
            let names: Vec<_> = std::fs::read_dir(&notes.0)
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .filter(|n| n != ".git" && n != ".notes.lock")
                .collect();
            assert_eq!(names, [INBOX], "{ctx}");
            // After the ref moved, HEAD holds what was on disk then.
            if !["ref", "index", "final"].contains(&p) {
                assert!(body.starts_with(&git_ok(&notes.0, &["show", "HEAD:Inbox.md"])), "{ctx}");
            }
        }
    }

    /// A tool rewriting Inbox.md in place (same inode) after our sync: the entry is gone,
    /// so the key stays unconfirmed. During a short write, a same-size overwrite of our
    /// partial bytes stops the write: nothing is appended to someone else's bytes.
    #[test]
    fn entry_bytes_are_checked_not_only_the_name() {
        use crate::notes::fault;
        use std::fs;
        let (db, notes) = (TempDb::new(), TempDir::new());
        let mut s = lab(&db, &notes, &["/"]);
        init(&mut s);
        notes.write(INBOX, "base\n");
        let path = notes.0.join(INBOX);
        let ino = inode(&path);
        let p = path.clone();
        fault::at("synced", move || {
            let mut f = fs::OpenOptions::new().write(true).truncate(true).open(p).unwrap();
            f.write_all(b"base\nrewritten by a tool\n").unwrap();
        });
        let r = call(&mut s, "request", append("inpl-0001", "agent entry"));
        assert_eq!(status(&r), "conflict", "{r}");
        assert_eq!(inode(&path), ino);
        assert_eq!(fs::read(&path).unwrap(), b"base\nrewritten by a tool\n");
        assert_eq!(status(&call(&mut s, "request", append("inpl-0001", "agent entry"))), "conflict");
        assert_eq!(status(&call(&mut s, "request", append("inpl-0002", "agent entry"))), "written");
        assert_eq!(fs::read(&path).unwrap(), b"base\nrewritten by a tool\nagent entry\n");

        // Same size, different bytes where our partial write went.
        let p = path.clone();
        fault::at("short", move || {
            let mut text = fs::read(&p).unwrap();
            let n = text.len();
            text[n - 3..].copy_from_slice(b"XYZ");
            fs::OpenOptions::new().write(true).open(&p).unwrap().write_all(&text).unwrap();
        });
        fault::short_write(3, false);
        let r = call(&mut s, "request", append("inpl-0003", "second"));
        assert_eq!(r["isError"], true, "{r}");
        assert_eq!(fs::read(&path).unwrap(), b"base\nrewritten by a tool\nagent entry\nXYZ");
    }

    /// Settling an unconfirmed key checks the name right before confirming: a file renamed
    /// over the path after the entry was found in the old one is no duplicate.
    #[test]
    fn duplicate_settlement_rechecks_the_name() {
        use crate::notes::fault;
        use std::fs;
        let (db, notes) = (TempDb::new(), TempDir::new());
        let mut s = lab(&db, &notes, &["/"]);
        init(&mut s);
        notes.write(INBOX, "base\n");
        fault::fail_sync();
        assert_eq!(call(&mut s, "request", append("settle-01", "agent entry"))["isError"], true);
        let dir = notes.0.clone();
        let swap = move || {
            fs::write(dir.join(".Inbox.md.swp"), "base\neditor\n").unwrap();
            fs::rename(dir.join(".Inbox.md.swp"), dir.join(INBOX)).unwrap();
        };
        fault::at("settled", swap.clone());
        assert_eq!(status(&call(&mut s, "request", append("settle-01", "agent entry"))), "conflict");
        assert_eq!(fs::read(notes.0.join(INBOX)).unwrap(), b"base\neditor\n");

        // The same for a receipt from before in-place appends.
        notes.write(INBOX, "one\n");
        db.conn()
            .execute(
                "INSERT INTO note_appends(idem_key, payload_sha, result_rev, result_len) VALUES(?1, ?2, ?3, 4)",
                params!["settle-02", sha_hex("one"), rev(b"one\n")],
            )
            .unwrap();
        fault::at("settled", swap);
        assert_eq!(status(&call(&mut s, "request", append("settle-02", "one"))), "conflict");
        assert_eq!(fs::read(notes.0.join(INBOX)).unwrap(), b"base\neditor\n");
    }

    /// A confirmation that updates no receipt row is no confirmation.
    #[test]
    fn confirmation_needs_its_receipt_row() {
        let (db, notes) = (TempDb::new(), TempDir::new());
        let mut s = lab(&db, &notes, &["/"]);
        init(&mut s);
        let conn = db.conn();
        conn.execute_batch(
            "CREATE TRIGGER lost BEFORE UPDATE OF written ON note_appends BEGIN SELECT RAISE(IGNORE); END;",
        )
        .unwrap();
        let r = call(&mut s, "request", append("row-0001", "agent entry"));
        assert_eq!(r["isError"], true, "{r}");
        assert!(r["content"][0]["text"].as_str().unwrap().contains("unconfirmed"), "{r}");
        conn.execute_batch("DROP TRIGGER lost").unwrap();
        assert_eq!(status(&call(&mut s, "request", append("row-0001", "agent entry"))), "duplicate");
        assert_eq!(std::fs::read_to_string(notes.0.join(INBOX)).unwrap(), "agent entry\n");
    }

    /// A vault in a subdirectory of the repository commits Inbox.md at its place in the
    /// repository and keeps the index in step.
    #[test]
    fn subdirectory_vault_commits_at_the_right_path() {
        let (db, repo) = (TempDb::new(), TempDir::new());
        let git = |args: &[&str]| git_ok(&repo.0, args);
        git(&["init", "-q"]);
        repo.write("notes/Inbox.md", "# Inbox\n");
        repo.write("Inbox.md", "root file\n");
        git(&["add", "."]);
        git(&["commit", "-qm", "init"]);
        let notes = TempDir(repo.0.join("notes"));
        let mut s = git_lab(&db, &notes);
        let r = call(&mut s, "request", append("sub-0001", "agent entry"));
        std::mem::forget(notes);
        assert_eq!(r["structuredContent"]["commit"], git(&["rev-parse", "HEAD"]).trim(), "{r}");
        assert_eq!(git(&["show", "HEAD:notes/Inbox.md"]), "# Inbox\nagent entry\n");
        assert_eq!(git(&["show", "HEAD:Inbox.md"]), "root file\n");
        assert_eq!(git(&["status", "--porcelain"]), "");
    }

    /// With a git filter or line-ending conversion on Inbox.md the append happens but is
    /// not committed, and no filter runs.
    #[test]
    fn converted_inbox_is_written_but_not_committed() {
        for attrs in ["Inbox.md text eol=crlf\n", "Inbox.md filter=probe\n", ""] {
            let (db, notes) = (TempDb::new(), TempDir::new());
            let git = |args: &[&str]| git_ok(&notes.0, args);
            git(&["init", "-q"]);
            notes.write(INBOX, "# Inbox\n");
            notes.write(".gitattributes", attrs);
            git(&["add", "."]);
            git(&["commit", "-qm", "init"]);
            let probe = notes.0.join("filter-ran");
            git(&["config", "filter.probe.clean", &format!("touch {}; cat", probe.display())]);
            if attrs.is_empty() {
                git(&["config", "core.autocrlf", "true"]);
            }
            let head = git(&["rev-parse", "HEAD"]);
            let mut s = git_lab(&db, &notes);
            let r = call(&mut s, "request", append("conv-0001", "agent entry"));
            assert_eq!(status(&r), "written", "{attrs}: {r}");
            assert!(r["structuredContent"]["commit"].is_null(), "{attrs}: {r}");
            assert!(r["structuredContent"]["commit_error"].as_str().unwrap().contains("conversion"), "{attrs}: {r}");
            assert_eq!(git(&["rev-parse", "HEAD"]), head);
            assert!(!probe.exists(), "{attrs}: the filter ran");
            assert_eq!(std::fs::read_to_string(notes.0.join(INBOX)).unwrap(), "# Inbox\nagent entry\n");
        }
    }

    /// Git is checked again right before HEAD moves: a merge started, the entry changed in
    /// place or the owner staged Inbox.md meanwhile hold the commit and leave the index
    /// alone. A new inbox in a clean vault is committed.
    #[test]
    fn inbox_commit_rechecks_at_the_last_moment() {
        let (db, notes) = (TempDb::new(), TempDir::new());
        let git = |args: &[&str]| git_ok(&notes.0, args);
        git(&["init", "-q"]);
        notes.write("other.md", "base\n");
        git(&["add", "."]);
        git(&["commit", "-qm", "init"]);
        let mut s = git_lab(&db, &notes);
        let r = call(&mut s, "request", append("last-0001", "first"));
        assert_eq!(r["structuredContent"]["commit"], git(&["rev-parse", "HEAD"]).trim(), "{r}");
        assert_eq!(git(&["show", "HEAD:Inbox.md"]), "first\n");

        let held = |s: &mut Server<Lab>, key: &str, hook: Box<dyn FnOnce()>, why: &str| {
            let head = git(&["rev-parse", "HEAD"]);
            crate::notes::fault::at("verified", hook);
            let r = call(s, "request", append(key, key));
            assert_eq!(status(&r), "written", "{r}");
            assert!(r["structuredContent"]["commit_error"].as_str().unwrap().contains(why), "{r}");
            assert_eq!(git(&["rev-parse", "HEAD"]), head);
        };
        let gd = notes.0.join(".git");
        held(
            &mut s,
            "last-0002",
            Box::new(move || std::fs::write(gd.join("MERGE_HEAD"), "x\n").unwrap()),
            "in progress",
        );
        std::fs::remove_file(notes.0.join(".git/MERGE_HEAD")).unwrap();
        git(&["commit", "-qam", "owner commits"]);

        let path = notes.0.join(INBOX);
        let edit = Box::new(move || {
            let mut text = std::fs::read(&path).unwrap();
            let n = text.len();
            text[n - 3] = b'X';
            std::fs::OpenOptions::new().write(true).open(&path).unwrap().write_all(&text).unwrap();
        });
        // The entry itself changed in place: no commit, and no "written" either.
        let head = git(&["rev-parse", "HEAD"]);
        crate::notes::fault::at("verified", edit);
        assert_eq!(status(&call(&mut s, "request", append("last-0003", "last-0003"))), "conflict");
        assert_eq!(git(&["rev-parse", "HEAD"]), head);
        git(&["commit", "-qam", "owner commits"]);

        let dir = notes.0.clone();
        let stage = Box::new(move || {
            std::fs::write(dir.join("staged.tmp"), "owner staged\n").unwrap();
            let blob = git_ok(&dir, &["hash-object", "-w", "staged.tmp"]);
            git_ok(&dir, &["update-index", "--cacheinfo", &format!("100644,{},Inbox.md", blob.trim())]);
            std::fs::remove_file(dir.join("staged.tmp")).unwrap();
        });
        held(&mut s, "last-0004", stage, "staged");
        assert_eq!(git(&["show", ":Inbox.md"]), "owner staged\n");
        git(&["reset", "-q", "--", INBOX]);
        git(&["commit", "-qam", "owner commits"]);

        // Staged between the ref update and the index refresh: committed, index left alone.
        let dir = notes.0.clone();
        crate::notes::fault::at("index", move || {
            std::fs::write(dir.join("staged.tmp"), "owner staged\n").unwrap();
            let blob = git_ok(&dir, &["hash-object", "-w", "staged.tmp"]);
            git_ok(&dir, &["update-index", "--cacheinfo", &format!("100644,{},Inbox.md", blob.trim())]);
            std::fs::remove_file(dir.join("staged.tmp")).unwrap();
        });
        let r = call(&mut s, "request", append("last-0005", "late"));
        assert_eq!(r["structuredContent"]["commit"], git(&["rev-parse", "HEAD"]).trim(), "{r}");
        assert!(r["structuredContent"]["commit_error"].as_str().unwrap().contains("index entry"), "{r}");
        assert_eq!(git(&["show", ":Inbox.md"]), "owner staged\n");
        assert_eq!(git(&["show", "HEAD:other.md"]), "base\n");
    }

    /// An editor that keeps the old file under another name while the entry is written:
    /// the entry stays in that file and is not repeated, so it is never in two files.
    #[test]
    fn entry_in_a_file_renamed_away_is_not_repeated() {
        let (db, notes) = (TempDb::new(), TempDir::new());
        let mut s = lab(&db, &notes, &["/"]);
        init(&mut s);
        notes.write(INBOX, "# Inbox\n");
        let dir = notes.0.clone();
        crate::notes::fault::at("written", move || {
            std::fs::rename(dir.join(INBOX), dir.join("Inbox backup.md")).unwrap();
            std::fs::write(dir.join(INBOX), "# Fresh inbox\n").unwrap();
        });
        let r = call(&mut s, "request", append("away-0001", "agent entry"));
        assert!(r["content"][0]["text"].as_str().unwrap().contains("renamed"), "{r}");
        assert_eq!(std::fs::read_to_string(notes.0.join("Inbox backup.md")).unwrap(), "# Inbox\nagent entry\n");
        assert_eq!(std::fs::read_to_string(notes.0.join(INBOX)).unwrap(), "# Fresh inbox\n");
        assert_eq!(status(&call(&mut s, "request", append("away-0001", "agent entry"))), "conflict");
        assert_eq!(std::fs::read_to_string(notes.0.join(INBOX)).unwrap(), "# Fresh inbox\n");
    }

    /// A crash after the key was reserved but before the write: an untouched file proves
    /// nothing landed, so the retry writes once; a file changed since cannot prove it.
    #[test]
    fn crash_before_write_resolves_from_the_file() {
        use std::fs;
        let (db, notes) = (TempDb::new(), TempDir::new());
        let mut s = lab(&db, &notes, &["/"]);
        init(&mut s);
        notes.write(INBOX, "base\n");
        let path = notes.0.join(INBOX);
        let crash = |s: &mut Server<Lab>, key: &str, text: &str| {
            crate::notes::fault::at("reserved", || panic!("simulated crash"));
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| call(s, "request", append(key, text))));
            assert!(res.is_err());
        };
        crash(&mut s, "crash-001", "one");
        assert_eq!(fs::read(&path).unwrap(), b"base\n");
        let mut s = lab(&db, &notes, &["/"]);
        init(&mut s);
        assert_eq!(status(&call(&mut s, "request", append("crash-001", "one"))), "written");
        assert_eq!(status(&call(&mut s, "request", append("crash-001", "one"))), "duplicate");
        assert_eq!(fs::read(&path).unwrap(), b"base\none\n");

        crash(&mut s, "crash-002", "two");
        fs::OpenOptions::new().append(true).open(&path).unwrap().write_all(b"editor\n").unwrap();
        assert_eq!(status(&call(&mut s, "request", append("crash-002", "two"))), "conflict");
        assert_eq!(fs::read(&path).unwrap(), b"base\none\neditor\n");
    }

    fn git_run(dir: &std::path::Path, args: &[&str]) -> std::process::Output {
        std::process::Command::new("git")
            .current_dir(dir)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .args(["-c", "user.name=test", "-c", "user.email=test@example.invalid"])
            .args(args)
            .output()
            .unwrap()
    }

    fn git_ok(dir: &std::path::Path, args: &[&str]) -> String {
        let out = git_run(dir, args);
        assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap()
    }

    /// A `lab` whose vault is the git repository at `notes`.
    fn git_lab(db: &TempDb, notes: &TempDir) -> Server<Lab> {
        let mut cfg = crate::notes::Config::new(&notes.0);
        cfg.commit_author = Some(("test".into(), "test@example.invalid".into()));
        let mut s = lab(db, notes, &["/"]);
        s.backend.vault = Some(std::sync::Arc::new(Vault::open(cfg).unwrap()));
        init(&mut s);
        s
    }

    #[test]
    fn inbox_commit_preserves_owner_changes_and_skips_hooks() {
        use std::os::unix::fs::PermissionsExt;
        let (db, notes) = (TempDb::new(), TempDir::new());
        let git = |args: &[&str]| git_ok(&notes.0, args);
        git(&["init", "-q"]);
        notes.write(INBOX, "# Inbox\n");
        notes.write("other.md", "before");
        git(&["add", "."]);
        git(&["commit", "-qm", "initial"]);
        notes.write("other.md", "staged");
        git(&["add", "other.md"]);
        notes.write("other.md", "unstaged");
        notes.write(".git/hooks/reference-transaction", "#!/bin/sh\ntouch hook-ran\nexit 1\n");
        std::fs::set_permissions(
            notes.0.join(".git/hooks/reference-transaction"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        let mut s = git_lab(&db, &notes);
        let r = call(&mut s, "request", append("git-0001", "clean"));
        let head = git(&["rev-parse", "HEAD"]);
        assert_eq!(r["structuredContent"]["commit"], head.trim());
        assert_eq!(git(&["show", "HEAD:Inbox.md"]), "# Inbox\nclean\n");
        assert_eq!(git(&["show", "HEAD:other.md"]), "before");
        assert!(!notes.0.join("hook-ran").exists());

        notes.write(INBOX, "owner staged");
        git(&["add", INBOX]);
        notes.write(INBOX, "owner edits");
        let r = call(&mut s, "request", append("git-0002", "dirty"));
        assert_eq!(r["structuredContent"]["status"], "written");
        assert!(r["structuredContent"]["commit"].is_null());
        assert!(r["structuredContent"]["commit_error"].as_str().unwrap().contains("left uncommitted"));
        assert_eq!(git(&["rev-parse", "HEAD"]), head);
        assert_eq!(git(&["show", ":Inbox.md"]), "owner staged");
        assert_eq!(git(&["show", ":other.md"]), "staged");
        assert_eq!(std::fs::read_to_string(notes.0.join(INBOX)).unwrap(), "owner edits\ndirty\n");
        assert_eq!(std::fs::read_to_string(notes.0.join("other.md")).unwrap(), "unstaged");
    }

    /// Commits only what the hub appended to HEAD's Inbox.md, at any size. An outside
    /// append during ours or a merge in progress leaves the append written, not committed.
    #[test]
    fn inbox_commit_needs_exactly_head_plus_our_entry() {
        let (db, notes) = (TempDb::new(), TempDir::new());
        let git = |args: &[&str]| git_ok(&notes.0, args);
        git(&["init", "-q", "-b", "main"]);
        let big = "- old note\n".repeat(30_000);
        notes.write(INBOX, &big);
        notes.write("other.md", "base\n");
        git(&["add", "."]);
        git(&["commit", "-qm", "initial"]);
        let mut s = git_lab(&db, &notes);
        let r = call(&mut s, "request", append("big-0001", "large"));
        assert_eq!(r["structuredContent"]["commit"], git(&["rev-parse", "HEAD"]).trim());
        assert_eq!(git(&["show", "HEAD:Inbox.md"]), format!("{big}large\n"));
        assert_eq!(git(&["status", "--porcelain"]), "");

        let head = git(&["rev-parse", "HEAD"]);
        let path = notes.0.join(INBOX);
        crate::notes::fault::at("checked", move || {
            std::fs::OpenOptions::new().append(true).open(path).unwrap().write_all(b"editor\n").unwrap();
        });
        let r = call(&mut s, "request", append("big-0002", "raced"));
        assert_eq!(r["structuredContent"]["status"], "written");
        assert!(r["structuredContent"]["commit_error"].as_str().unwrap().contains("changed outside"), "{r}");
        assert_eq!(git(&["rev-parse", "HEAD"]), head);
        assert!(std::fs::read_to_string(notes.0.join(INBOX)).unwrap().ends_with("large\neditor\nraced\n"));
        git(&["commit", "-qam", "owner commits the inbox"]);

        // A conflicted merge of other.md: Inbox.md is clean, yet nothing is committed.
        git(&["checkout", "-qb", "side"]);
        notes.write("other.md", "side\n");
        git(&["commit", "-qam", "side"]);
        git(&["checkout", "-q", "main"]);
        notes.write("other.md", "main\n");
        git(&["commit", "-qam", "main"]);
        assert!(!git_run(&notes.0, &["merge", "-q", "side"]).status.success());
        let head = git(&["rev-parse", "HEAD"]);
        let before = std::fs::read(notes.0.join("other.md")).unwrap();
        let r = call(&mut s, "request", append("big-0003", "mid-merge"));
        assert_eq!(r["structuredContent"]["status"], "written");
        assert!(r["structuredContent"]["commit_error"].as_str().unwrap().contains("in progress"), "{r}");
        assert_eq!(git(&["rev-parse", "HEAD"]), head);
        assert!(notes.0.join(".git/MERGE_HEAD").exists());
        assert_eq!(std::fs::read(notes.0.join("other.md")).unwrap(), before);
        assert!(std::fs::read_to_string(notes.0.join(INBOX)).unwrap().ends_with("raced\nmid-merge\n"));
    }

    #[test]
    fn concurrent_inbox_appends_survive_restart_and_share_proposal_keys() {
        let (db, notes) = (TempDb::new(), TempDir::new());
        let keys = ["unique-1", "unique-2", "unique-1", "unique-2"];
        let start = std::sync::Arc::new(std::sync::Barrier::new(keys.len()));
        let workers = keys.map(|key| {
            let mut s = lab(&db, &notes, &[INBOX]);
            let start = start.clone();
            std::thread::spawn(move || {
                init(&mut s);
                start.wait();
                call(&mut s, "request", append(key, key))["structuredContent"]["status"].clone()
            })
        });
        let statuses = workers.map(|w| w.join().unwrap());
        assert_eq!(statuses.iter().filter(|v| *v == "written").count(), 2);
        assert_eq!(statuses.iter().filter(|v| *v == "duplicate").count(), 2);
        let mut s = lab(&db, &notes, &["/"]);
        init(&mut s);
        assert_eq!(call(&mut s, "request", append("unique-2", "unique-2"))["structuredContent"]["status"], "duplicate");
        let clash = call(&mut s, "request", append("unique-1", "different"));
        assert_eq!(clash["isError"], true);
        assert_eq!(clash["structuredContent"]["status"], "conflict");
        let job = Request::Job(Job { name: "backup".into(), args: BTreeMap::new() });
        assert!(s.queue.submit(&job, "unique-1").is_err());
        assert_eq!(s.queue.submit(&job, "job-0001").unwrap().id, 1);
        assert_eq!(call(&mut s, "request", append("job-0001", "different"))["structuredContent"]["status"], "conflict");
        let body = std::fs::read_to_string(notes.0.join(INBOX)).unwrap();
        let mut lines: Vec<_> = body.lines().collect();
        lines.sort();
        assert_eq!(lines, ["unique-1", "unique-2"]);
    }

    #[test]
    fn lost_receipt_never_repeats_an_append() {
        let (db, notes) = (TempDb::new(), TempDir::new());
        let mut s = lab(&db, &notes, &["/"]);
        init(&mut s);
        let conn = db.conn();
        conn.execute_batch(
            "CREATE TRIGGER fail_receipt BEFORE UPDATE ON note_appends
                            BEGIN SELECT RAISE(ABORT, 'interrupted'); END;",
        )
        .unwrap();
        let first = append("lost-001", "first");
        let second = append("lost-002", "second\n");
        for req in [&first, &second] {
            let r = call(&mut s, "request", req.clone());
            assert_eq!(r["isError"], true);
            assert!(r["content"][0]["text"].as_str().unwrap().contains("unconfirmed"));
        }
        drop(s);
        let log = crate::agent_log::list(&conn, None, 2).unwrap();
        assert!(log.entries.iter().all(|e| e.offset.is_none()));
        conn.execute_batch("DROP TRIGGER fail_receipt").unwrap();
        let mut s = lab(&db, &notes, &["/"]);
        init(&mut s);
        assert_eq!(call(&mut s, "request", first.clone())["structuredContent"]["status"], "duplicate");
        let log = crate::agent_log::list(&conn, None, 2).unwrap();
        assert_eq!(log.entries.iter().find(|e| e.result == "written").unwrap().offset, Some(0));
        let path = notes.0.join(INBOX);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "first\nsecond\n");
        notes.write(INBOX, "local edits\nsecond\n");
        assert_eq!(call(&mut s, "request", first)["structuredContent"]["status"], "duplicate");
        assert_eq!(call(&mut s, "request", second)["structuredContent"]["status"], "conflict");
        assert_eq!(std::fs::read_to_string(path).unwrap(), "local edits\nsecond\n");
    }

    fn legacy(conn: &Connection, key: &str, path: &str, text: &str) {
        let payload = json!({"path": path, "text": text}).to_string();
        conn.execute(
            "INSERT INTO proposals(kind,payload,payload_sha,idem_key,submitter,status,created)
             VALUES('note_append',?1,'old',?2,'mcp','pending',1)",
            params![payload, key],
        )
        .unwrap();
    }

    /// Notes filed for review before the upgrade are written once, in filing order, under
    /// their own keys, across crashes at each step; invalid ones stay archived.
    #[test]
    fn legacy_note_proposals_are_written_once_in_order() {
        let (db, notes) = (TempDb::new(), TempDir::new());
        let mut s = lab(&db, &notes, &["/"]);
        init(&mut s);
        let conn = db.conn();
        legacy(&conn, "old-0001", INBOX, "first legacy");
        legacy(&conn, "old-0002", INBOX, "token: hunter2-looks-secret");
        legacy(&conn, "old-0003", "ops/log.md", "elsewhere");
        let job = Request::Job(Job { name: "backup".into(), args: BTreeMap::new() });
        s.queue.submit(&job, "job-00001").unwrap();
        legacy(&conn, "old-0005", INBOX, "second legacy");
        legacy(&conn, "old-0006", INBOX, "third legacy");
        notes.write(INBOX, "# Inbox\n");
        let path = notes.0.join(INBOX);
        let vault = s.backend.inbox().unwrap();

        // Crash after the first note's proposal is marked and the second note is written,
        // before its proposal is marked.
        conn.execute_batch(
            "CREATE TRIGGER crash BEFORE UPDATE ON proposals WHEN OLD.id=5
             BEGIN SELECT RAISE(ABORT, 'crash'); END;",
        )
        .unwrap();
        assert!(s.queue.write_legacy_notes(vault).is_err());
        conn.execute_batch("DROP TRIGGER crash").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "# Inbox\nfirst legacy\nsecond legacy\n");

        // Crash between reserving the third note's key and writing it; the restart writes it.
        crate::notes::fault::at("reserved", || panic!("simulated crash"));
        let crashed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| s.queue.write_legacy_notes(vault)));
        assert!(crashed.is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "# Inbox\nfirst legacy\nsecond legacy\n");
        let s2 = lab(&db, &notes, &["/"]);
        assert_eq!(s2.queue.write_legacy_notes(vault).unwrap(), LegacyNotes { written: 1, archived: 2, left: 0 });

        // The same crash, then the owner edits the inbox: that note can never be confirmed
        // and is skipped; the one filed after it is still written.
        legacy(&conn, "old-0007", INBOX, "fourth legacy");
        legacy(&conn, "old-0008", INBOX, "fifth legacy");
        crate::notes::fault::at("reserved", || panic!("simulated crash"));
        let crashed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| s2.queue.write_legacy_notes(vault)));
        assert!(crashed.is_err());
        std::fs::OpenOptions::new().append(true).open(&path).unwrap().write_all(b"owner line\n").unwrap();
        assert_eq!(s2.queue.write_legacy_notes(vault).unwrap(), LegacyNotes { written: 1, archived: 2, left: 1 });
        assert_eq!(s2.queue.write_legacy_notes(vault).unwrap(), LegacyNotes { written: 0, archived: 2, left: 1 });
        let body = "# Inbox\nfirst legacy\nsecond legacy\nthird legacy\nowner line\nfifth legacy\n";
        assert_eq!(std::fs::read_to_string(&path).unwrap(), body);
        let stuck = call(&mut s, "request", append("old-0007", "fourth legacy"));
        assert_eq!(status(&stuck), "conflict");
        assert!(stuck["structuredContent"]["error"].as_str().unwrap().contains("new idempotency_key"));
        assert_eq!(status(&call(&mut s, "request", append("new-0007", "fourth legacy"))), "written");
        notes.write(INBOX, "# Inbox\nfirst legacy\nsecond legacy\nthird legacy\n");
        let state = |id| get(&conn, id).unwrap().unwrap();
        for id in [1, 5, 6, 8] {
            let p = state(id);
            assert_eq!((p.status, p.reviewer.as_deref()), (Status::Approved, Some("hub")), "{id}");
        }
        for id in [2, 3, 7] {
            let p = state(id);
            assert_eq!((p.status, p.reviewer), (Status::Recorded, None), "{id}");
        }
        assert_eq!(get(&conn, 4).unwrap().unwrap().status, Status::Recorded);
        assert!(history(&conn, None, 10).unwrap().is_empty());
        assert_eq!(call(&mut s, "read", json!({"id": "proposal:2"}))["structuredContent"]["status"], "archived");

        // Agents retrying their original request see it written once.
        assert_eq!(status(&call(&mut s, "request", append("old-0001", "first legacy"))), "duplicate");
        assert_eq!(status(&call(&mut s, "request", append("old-0001", "other text"))), "conflict");
        assert_eq!(status(&call(&mut s, "request", append("old-0002", "fixed text"))), "conflict");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "# Inbox\nfirst legacy\nsecond legacy\nthird legacy\n");
    }

    /// Receipts from before in-place appends keep their meaning, and both older binaries'
    /// statements still run on the migrated table.
    #[test]
    fn old_receipts_survive_the_schema_change() {
        let (db, notes) = (TempDb::new(), TempDir::new());
        let conn = db.conn();
        // The bcb5ef6 table with one confirmed and two unconfirmed whole-file receipts.
        conn.execute_batch(
            "CREATE TABLE note_appends(
                idem_key TEXT PRIMARY KEY NOT NULL,
                payload_sha TEXT NOT NULL,
                result_rev TEXT NOT NULL,
                result_len INTEGER NOT NULL,
                written INTEGER NOT NULL DEFAULT 0
            );",
        )
        .unwrap();
        notes.write(INBOX, "one\ntwo\n");
        let receipt = |key: &str, text: &str, body: &str, written: bool| {
            conn.execute(
                "INSERT INTO note_appends VALUES(?1, ?2, ?3, ?4, ?5)",
                params![key, sha_hex(text), rev(body.as_bytes()), body.len(), written],
            )
            .unwrap();
        };
        receipt("old-0001", "one", "one\n", true);
        receipt("old-0002", "two", "one\ntwo\n", false);
        receipt("old-0003", "lost", "one\nlost\n", false);

        let mut s = lab(&db, &notes, &["/"]);
        init(&mut s);
        assert_eq!(status(&call(&mut s, "request", append("old-0001", "one"))), "duplicate");
        assert_eq!(status(&call(&mut s, "request", append("old-0002", "two"))), "duplicate");
        assert_eq!(status(&call(&mut s, "request", append("old-0003", "lost"))), "conflict");
        assert_eq!(status(&call(&mut s, "request", append("old-0001", "changed"))), "conflict");
        assert_eq!(status(&call(&mut s, "request", append("new-0001", "three"))), "written");
        assert_eq!(std::fs::read_to_string(notes.0.join(INBOX)).unwrap(), "one\ntwo\nthree\n");
        let written = |k: &str| -> bool {
            conn.query_row("SELECT written FROM note_appends WHERE idem_key=?1", [k], |r| r.get(0)).unwrap()
        };
        assert!(written("old-0002") && !written("old-0003"));
        init_schema(&conn).unwrap();

        // bcb5ef6 statements: reserve, read and confirm a receipt.
        conn.execute(
            "INSERT INTO note_appends(idem_key, payload_sha, result_rev, result_len)
             SELECT ?1, ?2, ?3, ?4 WHERE NOT EXISTS (SELECT 1 FROM proposals WHERE idem_key=?1)
             ON CONFLICT(idem_key) DO NOTHING",
            params!["prev-0001", "x", "y", 1],
        )
        .unwrap();
        let (_, rev_, len, w): (String, String, usize, bool) = conn
            .query_row(
                "SELECT payload_sha, result_rev, result_len, written FROM note_appends WHERE idem_key=?1",
                ["new-0001"],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        // An older binary sees a new receipt as written, or as unconfirmed with a
        // revision no prefix matches, so it never appends again.
        assert!(w && rev_.is_empty() && len == 0);
        conn.execute("UPDATE note_appends SET written=1 WHERE idem_key=?1", ["prev-0001"]).unwrap();
        // 0b79320 statements: an in-place receipt, a proposal and a decision on a row this
        // version recorded; the log columns stay null and the rows still list.
        conn.execute(
            "INSERT INTO note_appends(idem_key, payload_sha, result_rev, result_len,
                                      entry_sha, entry_len, pre_ino, pre_size, pre_ctime)
             SELECT ?1, ?2, '', 0, ?3, ?4, ?5, ?6, ?7
             WHERE NOT EXISTS (SELECT 1 FROM proposals WHERE idem_key=?1 AND id IS NOT ?8)
             ON CONFLICT(idem_key) DO NOTHING",
            params!["prev-0002", "x", "y", 3, 1, 2, 3, None::<i64>],
        )
        .unwrap();
        let job = Request::Job(Job { name: "backup".into(), args: BTreeMap::new() });
        let mine = s.queue.submit(&job, "job-0001").unwrap().id;
        conn.execute(
            "INSERT INTO proposals(kind, payload, payload_sha, idem_key, submitter, status, created)
             SELECT 'job', '{}', 'z', ?1, 'mcp', 'pending', 7 WHERE NOT EXISTS (SELECT 1 FROM note_appends WHERE idem_key=?1)
             ON CONFLICT(idem_key) DO NOTHING",
            ["prev-0003"],
        )
        .unwrap();
        let decided = conn
            .execute(
                "UPDATE proposals SET status='approved', reviewer='admin', review_note='', reviewed=8
                 WHERE id=?1 AND status='pending' AND kind!='note_append'",
                [mine],
            )
            .unwrap();
        assert_eq!(decided, 1);
        let log = crate::agent_log::list(&conn, None, 50).unwrap().entries;
        assert_eq!(log.len(), 8, "{log:?}");
        assert!(log.iter().any(|e| e.id == format!("proposal:{mine}") && e.result == "approved"));
        // Only the new append has a verified offset. A previous binary can still confirm
        // an in-place receipt without recording where its bytes actually landed.
        conn.execute("UPDATE note_appends SET written=1 WHERE idem_key='prev-0002'", []).unwrap();
        let log = crate::agent_log::list(&conn, None, 50).unwrap();
        assert_eq!(log.entries.iter().filter_map(|e| e.offset).collect::<Vec<_>>(), [8]);
        // 9be6344 knows only the proposals table and creates it if missing.
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS proposals(id INTEGER PRIMARY KEY, kind TEXT NOT NULL, payload TEXT NOT NULL,
                payload_sha TEXT NOT NULL, idem_key TEXT NOT NULL UNIQUE, submitter TEXT NOT NULL,
                status TEXT NOT NULL CHECK(status IN ('pending','approved','rejected')), created INTEGER NOT NULL,
                reviewer TEXT, review_note TEXT, reviewed INTEGER);
             CREATE INDEX IF NOT EXISTS proposals_status ON proposals(status, id);",
        )
        .unwrap();
    }

    #[test]
    fn agent_label_is_short_printable_display_text() {
        let label = |v: Value| agent_label(&v);
        assert_eq!(label(json!({"name": "claude-code", "version": "2.1.3"})).as_deref(), Some("claude-code 2.1.3"));
        assert_eq!(label(json!({"name": "codex"})).as_deref(), Some("codex"));
        assert_eq!(label(json!({"name": "  t3  code ", "version": ""})).as_deref(), Some("t3 code"));
        assert_eq!(
            label(json!({"name": "<img src=x onerror=alert(1)>\u{1b}[31m\n\u{202e}evil", "version": "1\"&'"}))
                .as_deref(),
            Some("img src x onerror alert(1) 31m evil 1")
        );
        assert_eq!(label(json!({"name": "é".repeat(500), "version": "1"})).as_deref(), None);
        assert_eq!(label(json!({"name": 7, "version": "1"})), None);
        assert_eq!(label(json!({})), None);
        let long = label(json!({"name": "a".repeat(500), "version": "v".repeat(500)})).unwrap();
        assert_eq!(long, format!("{} {}", "a".repeat(LABEL_NAME), "v".repeat(LABEL_VERSION)));
        assert!(long.len() <= LABEL_MAX);
        assert_eq!(label_text("x\u{0}y\tz", LABEL_MAX), "x y z");
    }

    /// The label from `initialize` is stored with each request and append; none is stored
    /// when the client sends no usable name.
    #[test]
    fn requests_and_appends_keep_the_client_label() {
        let (db, notes) = (TempDb::new(), TempDir::new());
        let mut s = lab(&db, &notes, &["/"]);
        rpc(
            &mut s,
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"clientInfo":{"name":"claude-code\n<b>","version":"2.1"}}}),
        );
        s.handle(json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
        call(&mut s, "request", append("label-001", "hello"));
        call(&mut s, "request", json!({"kind":"job","payload":{"name":"x"},"idempotency_key":"label-002"}));
        let mut anon = lab(&db, &notes, &["/"]);
        rpc(&mut anon, json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"clientInfo":{"name":"\u{7}"}}}));
        anon.handle(json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
        call(&mut anon, "request", append("label-003", "hi"));
        let conn = db.conn();
        let agent = |sql: &str| -> Option<String> { conn.query_row(sql, [], |r| r.get(0)).unwrap() };
        assert_eq!(
            agent("SELECT agent FROM note_appends WHERE idem_key='label-001'").as_deref(),
            Some("claude-code b 2.1")
        );
        assert_eq!(
            agent("SELECT agent FROM proposals WHERE idem_key='label-002'").as_deref(),
            Some("claude-code b 2.1")
        );
        assert_eq!(agent("SELECT agent FROM note_appends WHERE idem_key='label-003'"), None);
        let created: Option<i64> =
            conn.query_row("SELECT created FROM note_appends WHERE idem_key='label-001'", [], |r| r.get(0)).unwrap();
        assert!(created.unwrap() > 1_700_000_000);
    }

    #[test]
    fn credential_like_agent_labels_are_withheld_on_write_and_read() {
        for (name, version) in [
            ("ghp_FAKE0123456789abcdefghij", ""),
            ("x/ghp_FAKE0123456789abcdefghij", ""),
            ("x@sk-FAKE0123456789abcdefghij", ""),
            ("fx", "1.AKIAFAKE0123456789abcdef"),
            ("token:abcdef123456", "1"),
            ("fx", "password:hunter2xyz"),
            ("to\u{200b}ken", "1"),
            ("private", "key"),
            ("private#key", ""),
        ] {
            let (db, notes) = (TempDb::new(), TempDir::new());
            let mut s = lab(&db, &notes, &["/"]);
            let info = json!({"name":name,"version":version});
            rpc(&mut s, json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"clientInfo":info}}));
            s.handle(json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
            assert_eq!(status(&call(&mut s, "request", job_req("label-job"))), "recorded");
            assert_eq!(status(&call(&mut s, "request", append("label-note", "hello"))), "written");

            let conn = db.conn();
            let check_log = || {
                let log = crate::agent_log::list(&conn, None, 10).unwrap();
                assert_eq!(log.entries.len(), 2);
                assert!(log.entries.iter().all(|e| e.agent == WITHHELD));
            };
            check_log();
            for table in ["proposals", "note_appends"] {
                let sql = format!("SELECT agent FROM {table}");
                let stored: String = conn.query_row(&sql, [], |row| row.get(0)).unwrap();
                assert_eq!(stored, WITHHELD);
                // Simulate a receipt or request stored by an older binary.
                let old = format!("{name} {version}");
                conn.execute(&format!("UPDATE {table} SET agent=?1"), [old.trim_end()]).unwrap();
            }
            check_log();
        }
    }

    #[test]
    fn credential_prefixes_on_write_and_in_old_activity_rows() {
        let mut queue = Submitter::new(Connection::open_in_memory().unwrap()).unwrap();
        let anywhere =
            ["ghp_", "gho_", "ghs_", "github_pat_", "glpat-", "xoxb-", "xoxp-", "AKIA", "AIza", "tskey-", "sk_live_"];
        for prefix in anywhere.into_iter().chain(["sk-", "hf_", "eyJ"]) {
            let token = format!("{prefix}{}", "x".repeat(20 - prefix.len()));
            assert!(!looks_secret(&format!("long-label/{}.", &token[..19])));
            for lead in ["", "fx/", "fx@", "1.", "fx+", "fx-", "fx_", "fx:", "fx=", "a", "8", "fx\t", "fx→"] {
                let value = format!("{lead}{token}");
                let flagged = anywhere.contains(&prefix) || !matches!(lead, "fx-" | "fx_" | "a" | "8");
                assert_eq!(looks_secret(&value), flagged, "{value}");
                assert_eq!(secret_like(&value), flagged, "{value}");
                let masked = crate::notes::redact(&value);
                assert_eq!(masked, if flagged { "[redacted]" } else { &value }, "{value}");

                let job = Request::Job(Job { name: value.clone(), args: BTreeMap::new() });
                let incident = Request::Incident(Incident {
                    title: value.clone(),
                    severity: Severity::High,
                    summary: "investigate".into(),
                });
                assert_eq!(incident.validate().is_err(), flagged);
                // Some separators are also invalid key syntax. Credentials must get the specific refusal.
                if flagged {
                    let error = queue.submit(&job, &value).unwrap_err();
                    assert!(error.to_string().contains("choose another key"));
                    assert_eq!(rows(&queue.conn, "proposals"), 0);
                } else {
                    assert!(check_key(&value).is_ok());
                }
                let expected = if flagged { WITHHELD } else { &value };
                for (req, field, info, raw, summary) in [
                    (&job, "name", json!({"name":value}), value.clone(), expected.to_string()),
                    (
                        &incident,
                        "title",
                        json!({"name":"fx","version":value}),
                        format!("fx {value}"),
                        format!("high: {expected}"),
                    ),
                ] {
                    queue.agent = agent_label(&info);
                    queue.submit(req, "test-key").unwrap();
                    let (agent, payload): (String, String) = queue
                        .conn
                        .query_row("SELECT agent, payload FROM proposals", [], |r| Ok((r.get(0)?, r.get(1)?)))
                        .unwrap();
                    assert_eq!(agent, if flagged { WITHHELD } else { &raw });
                    assert_eq!(serde_json::from_str::<Value>(&payload).unwrap()[field], expected);

                    // Simulate unscreened legacy storage, including a key the log must never return.
                    let key = format!("legacy-key-{value}");
                    queue
                        .conn
                        .execute(
                            "UPDATE proposals SET agent=?1, payload=?2, idem_key=?3",
                            params![raw, req.payload().to_string(), key],
                        )
                        .unwrap();
                    let page = crate::agent_log::list(&queue.conn, None, 1).unwrap();
                    assert_eq!(page.entries[0].agent, agent);
                    assert_eq!(page.entries[0].summary, summary);
                    assert!(!serde_json::to_string(&page).unwrap().contains(&key));
                    queue.conn.execute("DELETE FROM proposals", []).unwrap();
                }
            }
        }
    }

    #[test]
    fn ordinary_names_remain_visible() {
        let words = ["task", "desk", "disk", "mask", "work", "build", "start", "finish", "nightly", "release"];
        for (i, a) in words.iter().enumerate() {
            for (j, b) in words.iter().enumerate() {
                for (k, c) in words.iter().enumerate() {
                    let id = 100 * i + 10 * j + k;
                    for name in [
                        format!("feature/{a}-{b}_{c}-{id}"),
                        format!("{a}_{b}-{c}.{id}.json"),
                        format!("{a}-{b}-{c}-{id}.example.test"),
                        format!("{a}-{b}_{c}-weekly-report"),
                    ] {
                        assert!(!secret_like(&name), "{name}");
                        assert_eq!(crate::notes::redact(&name), name);
                    }
                }
            }
        }
    }

    #[test]
    fn credential_in_incident_title_is_refused_and_old_rows_are_screened() {
        let db = TempDb::new();
        let mut s = server(&db);
        init(&mut s);
        let title = "leak fx/ghp_FAKE0123456789abcdefghij";
        let payload = json!({"title":title,"severity":"high","summary":"investigate"});
        let req = json!({"kind":"incident","payload":payload,"idempotency_key":"incident-01"});
        let reply = call(&mut s, "request", req);
        assert_eq!(reply["isError"], true);
        assert!(!reply.to_string().contains("ghp_"));
        let conn = db.conn();
        assert_eq!(rows(&conn, "proposals"), 0);

        // The storage layer also screens typed requests and the log screens older rows.
        let incident = Request::Incident(serde_json::from_value(payload.clone()).unwrap());
        s.queue.submit(&incident, "incident-02").unwrap();
        let stored: String = conn.query_row("SELECT payload FROM proposals", [], |r| r.get(0)).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&stored).unwrap()["title"], WITHHELD);
        let old_key = "ghp_FAKE0123456789oldkey";
        conn.execute("UPDATE proposals SET payload=?1, idem_key=?2", [payload.to_string(), old_key.into()]).unwrap();
        let page = crate::agent_log::list(&conn, None, 1).unwrap();
        assert_eq!(page.entries[0].summary, "high: [withheld]");
        assert!(!serde_json::to_string(&page).unwrap().contains(old_key));
    }

    #[test]
    fn credential_keys_never_reserve_a_request_or_append() {
        let (db, notes) = (TempDb::new(), TempDir::new());
        let mut s = lab(&db, &notes, &["/"]);
        init(&mut s);
        let key = "ghp_FAKE0123456789abcdefghij";
        for req in [job_req(key), append(key, "hello"), job_req(&format!("fx.{key}"))] {
            let r = call(&mut s, "request", req);
            assert_eq!(r["isError"], true);
            assert!(r["content"][0]["text"].as_str().unwrap().contains("choose another"));
            assert!(!r.to_string().contains(key));
        }
        let conn = db.conn();
        assert_eq!(rows(&conn, "proposals"), 0);
        legacy(&conn, key, INBOX, "legacy");
        let counts = s.queue.write_legacy_notes(s.backend.inbox().unwrap()).unwrap();
        assert_eq!(counts.archived, 1);
        assert_eq!(rows(&conn, "note_appends"), 0);
        assert!(!notes.0.join(INBOX).exists());
    }

    #[test]
    fn ordinary_idempotency_keys_remain_valid() {
        for i in 0..1000 {
            let hex = sha_hex(&i.to_string());
            let uuid = format!("{}-{}-4{}-8{}-{}", &hex[..8], &hex[8..12], &hex[13..16], &hex[17..20], &hex[20..32]);
            let slug = format!("release-task-{}-{i}", &hex[..12]);
            let date = format!("2026-12-15T{:02}:{:02}:00Z", i / 60, i % 60);
            for key in [uuid, hex, slug, date] {
                assert!(check_key(&key).is_ok(), "{key}");
            }
        }
    }

    /// Past the burst a request is refused with a retryable status before anything is
    /// stored, so the same idempotency_key files normally once tokens refill.
    #[test]
    fn rate_limit_is_retryable_and_keeps_the_key_free() {
        let (db, notes) = (TempDb::new(), TempDir::new());
        let limit = Arc::new(Limiter::new(2, Duration::from_secs(3600)));
        let mut s = lab(&db, &notes, &["/"]).limited_by(limit.clone());
        init(&mut s);
        let job = |key: &str| json!({"kind":"job","payload":{"name":"x"},"idempotency_key":key});
        assert_eq!(status(&call(&mut s, "request", job("rate-0001"))), "recorded");
        assert_eq!(status(&call(&mut s, "request", append("rate-0002", "a"))), "written");
        // Invalid requests are refused before the limiter and cost nothing.
        assert_eq!(call(&mut s, "request", job("bad"))["isError"], true);
        for req in [job("rate-0003"), append("rate-0004", "b")] {
            let r = call(&mut s, "request", req);
            assert_eq!(r["isError"], true);
            let out = &r["structuredContent"];
            assert_eq!(out["status"], "rate_limited");
            assert!((3599..=3600).contains(&out["retry_after_s"].as_u64().unwrap()), "{out}");
            assert!(out["error"].as_str().unwrap().contains("nothing was recorded"));
        }
        let conn = db.conn();
        assert_eq!((rows(&conn, "proposals"), rows(&conn, "note_appends")), (1, 1));
        assert_eq!(std::fs::read_to_string(notes.0.join(INBOX)).unwrap(), "a\n");
        // A new process (fresh budget) files the same keys as first requests.
        let mut s = lab(&db, &notes, &["/"]);
        init(&mut s);
        let r = call(&mut s, "request", job("rate-0003"))["structuredContent"].clone();
        assert_eq!(r, json!({"id":"proposal:2","status":"recorded","replayed":false}));
        assert_eq!(status(&call(&mut s, "request", append("rate-0004", "b"))), "written");
    }

    #[test]
    fn limiter_refills_over_time_and_never_exceeds_the_burst() {
        let l = Limiter::new(2, Duration::from_secs(2));
        let take = |at: Instant| l.check(at).map(|()| l.charge(at));
        let t0 = Instant::now();
        assert_eq!(l.check(t0), Ok(()), "checking spends nothing");
        assert_eq!((take(t0), take(t0), take(t0)), (Ok(()), Ok(()), Err(2)));
        assert_eq!(take(t0 + Duration::from_secs(1)), Err(1));
        assert_eq!(take(t0 + Duration::from_secs(2)), Ok(()));
        let later = t0 + Duration::from_secs(3600);
        assert_eq!((take(later), take(later), take(later)), (Ok(()), Ok(()), Err(2)));
    }

    fn job_req(key: &str) -> Value {
        json!({"kind":"job","payload":{"name":"x"},"idempotency_key":key})
    }

    /// Two default sessions share the process ceiling but not each other's bucket: one agent
    /// filing as fast as it may never blocks another.
    #[test]
    fn each_session_has_its_own_bucket_under_the_process_ceiling() {
        let db = TempDb::new();
        let (mut a, mut b) = (
            Server::new(Fake, Submitter::new(db.conn()).unwrap()),
            Server::new(Fake, Submitter::new(db.conn()).unwrap()),
        );
        assert!(Arc::ptr_eq(&a.shared, &b.shared) && Arc::ptr_eq(&a.shared, &Limiter::process()));
        init(&mut a);
        init(&mut b);
        for i in 0..BURST {
            assert_eq!(status(&call(&mut a, "request", job_req(&format!("busy-{i:04}")))), "recorded", "{i}");
        }
        assert_eq!(status(&call(&mut a, "request", job_req("busy-9999"))), "rate_limited");
        assert_eq!(status(&call(&mut b, "request", job_req("calm-0001"))), "recorded");

        // The ceiling binds every session at once.
        let ceiling = Arc::new(Limiter::new(3, Duration::from_secs(3600)));
        let mut c = server(&db).limited_by(ceiling.clone());
        let mut d = server(&db).limited_by(ceiling);
        init(&mut c);
        init(&mut d);
        assert_eq!(status(&call(&mut c, "request", job_req("ceil-0001"))), "recorded");
        assert_eq!(status(&call(&mut c, "request", job_req("ceil-0002"))), "recorded");
        assert_eq!(status(&call(&mut d, "request", job_req("ceil-0003"))), "recorded");
        assert_eq!(status(&call(&mut d, "request", job_req("ceil-0004"))), "rate_limited");
        assert_eq!(status(&call(&mut c, "request", job_req("ceil-0005"))), "rate_limited");
    }

    /// Only newly stored rows are charged: replays, duplicates, key conflicts and requests
    /// that fail before anything is stored cost nothing.
    #[test]
    fn only_new_rows_are_charged() {
        let (db, notes) = (TempDb::new(), TempDir::new());
        let mut s = lab(&db, &notes, &["/"]).limited_by(Arc::new(Limiter::new(3, Duration::from_secs(3600))));
        init(&mut s);
        assert_eq!(status(&call(&mut s, "request", job_req("charge-001"))), "recorded");
        for _ in 0..5 {
            assert_eq!(call(&mut s, "request", job_req("charge-001"))["structuredContent"]["replayed"], true);
            let clash = json!({"kind":"job","payload":{"name":"other"},"idempotency_key":"charge-001"});
            assert_eq!(call(&mut s, "request", clash)["isError"], true);
            assert_eq!(call(&mut s, "request", append("charge-001", "x"))["structuredContent"]["status"], "conflict");
            assert_eq!(call(&mut s, "request", job_req("bad"))["isError"], true);
            let bad = json!({"kind":"incident","payload":{"title":"t","severity":"low","summary":"token: abcdefgh"},"idempotency_key":"charge-009"});
            assert_eq!(call(&mut s, "request", bad)["isError"], true);
        }
        // Inbox.md is not shared: the append fails before anything is stored.
        s.backend.notes_scope = vec!["ops".into()];
        for _ in 0..5 {
            assert_eq!(call(&mut s, "request", append("charge-002", "y"))["isError"], true);
        }
        s.backend.notes_scope = vec!["/".into()];
        assert_eq!(status(&call(&mut s, "request", append("charge-002", "y"))), "written");
        for _ in 0..5 {
            assert_eq!(status(&call(&mut s, "request", append("charge-002", "y"))), "duplicate");
        }
        // Two charges so far: one token is left, then none. An empty budget refuses
        // everything, replays included, until it refills.
        assert_eq!(status(&call(&mut s, "request", job_req("charge-003"))), "recorded");
        assert_eq!(status(&call(&mut s, "request", job_req("charge-004"))), "rate_limited");
        assert_eq!(status(&call(&mut s, "request", job_req("charge-001"))), "rate_limited");
    }

    /// Credential-like fields are stored and summarised as a fixed word; the request is
    /// accepted and its retry is still recognised.
    #[test]
    fn credential_like_fields_are_withheld_not_refused() {
        let db = TempDb::new();
        let mut s = server(&db);
        init(&mut s);
        let inc = json!({"kind":"incident","payload":{"title":"password hunter2","severity":"high","summary":"pass\u{200b}word in log"},"idempotency_key":"secret-001"});
        assert_eq!(call(&mut s, "request", inc.clone())["structuredContent"]["status"], "recorded");
        assert_eq!(call(&mut s, "request", inc)["structuredContent"]["replayed"], true);
        let job = json!({"kind":"job","payload":{"name":"rotate-tokens","args":{"api_key":"x","host":"uses token rotation"}},"idempotency_key":"secret-002"});
        assert_eq!(call(&mut s, "request", job)["structuredContent"]["status"], "recorded");
        let mnt = json!({"kind":"maintenance","payload":{"target":"hvx1","action":"reboot","reason":"new secret rotated","window":"after token expiry"},"idempotency_key":"secret-003"});
        assert_eq!(call(&mut s, "request", mnt)["structuredContent"]["status"], "recorded");
        let conn = db.conn();
        let stored: Vec<String> = conn
            .prepare("SELECT payload FROM proposals ORDER BY id")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        let v: Vec<Value> = stored.iter().map(|p| serde_json::from_str(p).unwrap()).collect();
        assert_eq!(v[0], json!({"title": WITHHELD, "severity": "high", "summary": WITHHELD}));
        assert_eq!(v[1], json!({"name": WITHHELD, "args": {"host": WITHHELD, "withheld-0": "x"}}));
        assert_eq!(v[2], json!({"target": "hvx1", "action": "reboot", "reason": WITHHELD, "window": WITHHELD}));
        for p in &stored {
            assert!(!p.contains("hunter2") && !p.contains("ghp_") && !p.to_lowercase().contains("token"), "{p}");
        }
        let summaries: Vec<String> =
            crate::agent_log::list(&conn, None, 10).unwrap().entries.into_iter().map(|e| e.summary).collect();
        assert_eq!(
            summaries,
            ["reboot hvx1 in [withheld]: [withheld]", "[withheld] (args: host, withheld-0)", "high: [withheld]"]
        );
    }

    /// With nobody deciding anything, 600 requests and as many appends all go through; the
    /// log keeps the newest rows and Inbox.md keeps every note.
    #[test]
    fn six_hundred_requests_never_wedge_and_retention_keeps_inbox_notes() {
        let (db, notes) = (TempDb::new(), TempDir::new());
        let conn = db.conn();
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS proposals(id INTEGER PRIMARY KEY, kind TEXT NOT NULL, payload TEXT NOT NULL,
                payload_sha TEXT NOT NULL, idem_key TEXT NOT NULL UNIQUE, submitter TEXT NOT NULL,
                status TEXT NOT NULL CHECK(status IN ('pending','approved','rejected')), created INTEGER NOT NULL,
                reviewer TEXT, review_note TEXT, reviewed INTEGER);
             INSERT INTO proposals(kind,payload,payload_sha,idem_key,submitter,status,created,reviewer,reviewed)
               VALUES('job','{\"name\":\"old\"}','x','hist-0001','mcp','rejected',1,'admin',2);",
        )
        .unwrap();
        let mut s = lab(&db, &notes, &["/"]).limited_by(Arc::new(Limiter::new(2000, REFILL)));
        s.session = Limiter::new(2000, REFILL);
        init(&mut s);
        let first = append("note-first", "first note");
        assert_eq!(status(&call(&mut s, "request", first.clone())), "written");
        for i in 0..600 {
            let r = call(
                &mut s,
                "request",
                json!({"kind":"job","payload":{"name":"x"},"idempotency_key":format!("wedge-{i:04}")}),
            );
            assert_eq!(status(&r), "recorded", "{i}: {r}");
        }
        let n = 60;
        for i in 0..n {
            assert_eq!(
                status(&call(&mut s, "request", append(&format!("note-{i:04}"), &format!("note {i}")))),
                "written"
            );
        }
        let kept: (i64, i64) = conn
            .query_row("SELECT min(id), count(*) FROM proposals WHERE status='pending'", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!(kept, (601 - KEEP_REQUESTS + 1, KEEP_REQUESTS));
        assert_eq!(get(&conn, 1).unwrap().unwrap().status, Status::Rejected, "history is kept");
        // Every append receipt is kept, so the first note's retry after all of them is
        // still a duplicate and Inbox.md holds it once.
        assert_eq!(rows(&conn, "note_appends"), n as i64 + 1);
        assert_eq!(status(&call(&mut s, "request", first)), "duplicate");
        let body = std::fs::read_to_string(notes.0.join(INBOX)).unwrap();
        assert_eq!(body.lines().count(), n + 1);
        assert!(body.starts_with("first note\nnote 0\n") && body.ends_with(&format!("note {}\n", n - 1)));
        // A pruned request's key is free again; reusing it records a new row.
        let r = call(&mut s, "request", json!({"kind":"job","payload":{"name":"x"},"idempotency_key":"wedge-0000"}));
        assert_eq!(r["structuredContent"]["replayed"], false);
    }

    #[test]
    fn search_notes_over_json_rpc() {
        let (db, notes) = (TempDb::new(), TempDir::new());
        notes.write(
            "Hosts/HVX3 CT729 demo-ci.md",
            "# HVX3 CT729 demo-ci\n\nBuild box for heavy checks.\n\n## Limits\nCT729 can use 12 GiB; builds share a queue.\n",
        );
        notes
            .write("Hosts/HVX2 CT726 Mirror.md", "# HVX2 CT726 Mirror\n\nMirror box. The CT7290 archive lives here.\n");
        notes.write(
            "Runbooks/Memory limits.md",
            "# Memory limits\n\n## Targets\nHeavy builds run on CT729 under a 6G cap.\nroot password: hunter2hunter2\n",
        );
        notes.write("Private/diary.md", "# Diary\n\nCT729 limits and plans.\n");
        notes.write("credentials/ct729.md", "# CT729 creds\n\nCT729 limits\n");
        notes.write("Hosts/ct729-token.md", "CT729 limits\n");
        std::os::unix::fs::symlink(notes.0.join("Private"), notes.0.join("Hosts/private-dir")).unwrap();
        std::os::unix::fs::symlink(notes.0.join("Private/diary.md"), notes.0.join("Hosts/diary-link.md")).unwrap();
        std::fs::hard_link(notes.0.join("Private/diary.md"), notes.0.join("Hosts/diary-hard.md")).unwrap();
        let mut s = lab(&db, &notes, &["Hosts", "Runbooks"]);
        init(&mut s);

        let list = rpc(&mut s, json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}));
        let tools = list["result"]["tools"].as_array().unwrap();
        let tool = tools.iter().find(|t| t["name"] == SEARCH_TOOL).unwrap();
        assert_eq!(tool["inputSchema"]["required"], json!(["query"]));
        assert_eq!(tool["annotations"]["readOnlyHint"], true);

        // Ranked by matched terms, then weight; whole-ID matches only; secrets stay redacted.
        let r = call(&mut s, SEARCH_TOOL, json!({"query": "CT729 limits"}));
        assert_eq!(r["isError"], false, "{r}");
        assert_eq!(hit_ids(&r), ["notes:Hosts/HVX3 CT729 demo-ci.md", "notes:Runbooks/Memory limits.md"]);
        assert!(!r.to_string().contains("hunter2"));
        let top = r["structuredContent"]["hits"][0].clone();
        assert_eq!((top["line"].clone(), top["section"].clone()), (json!(6), json!("Limits")));
        assert_eq!(top["snippets"][0]["text"], "CT729 can use 12 GiB; builds share a queue.");
        let page = call(&mut s, "read", json!({"id": top["id"], "cursor": top["cursor"]}));
        assert!(page["structuredContent"]["text"].as_str().unwrap().starts_with("CT729 can use 12 GiB"));

        // Fleet context: the guest the query names first, then the host a top title names.
        let fleet = r["structuredContent"]["fleet"].as_array().unwrap();
        let ids: Vec<&str> = fleet.iter().map(|f| f["id"].as_str().unwrap()).collect();
        assert_eq!(ids, ["fleet:guest:hvx3/729", "fleet:host:hvx3"]);
        assert_eq!(fleet[0]["state"], "729 running on hvx3 (fresh)");
        assert!(fleet[0]["age_s"].as_u64().unwrap() >= 30);
        // IDs in the query come before plain words, which can name a pool on every host.
        let r = call(&mut s, SEARCH_TOOL, json!({"query": "backup CT729"}));
        let fleet = r["structuredContent"]["fleet"].as_array().unwrap();
        let ids: Vec<&str> = fleet.iter().map(|f| f["id"].as_str().unwrap()).collect();
        assert_eq!(ids, ["fleet:guest:hvx3/729", "fleet:storage:hvx1:backup", "fleet:host:hvx3"]);
        let r = call(&mut s, SEARCH_TOOL, json!({"query": "demo-ci", "context": false, "limit": 1}));
        assert!(r["structuredContent"].get("fleet").is_none());
        assert_eq!(hit_ids(&r), ["notes:Hosts/HVX3 CT729 demo-ci.md"]);
        let r = call(&mut s, SEARCH_TOOL, json!({"query": "CT729", "limit": 1}));
        assert_eq!(r["structuredContent"]["more"], true);
        assert_eq!(r["structuredContent"]["index"]["notes"], 3);

        assert!(hit_ids(&call(&mut s, SEARCH_TOOL, json!({"query": "ct72"}))).is_empty());
        assert_eq!(
            hit_ids(&call(&mut s, SEARCH_TOOL, json!({"query": "CT7290"}))),
            ["notes:Hosts/HVX2 CT726 Mirror.md"]
        );
        // Nothing outside the scope, under denied names, or behind symlinks and hard links.
        for q in ["diary", "creds", "plans", "hunter2hunter2"] {
            assert!(hit_ids(&call(&mut s, SEARCH_TOOL, json!({"query": q}))).is_empty(), "{q}");
        }

        // Outside creates, edits and deletes show on the next query.
        notes.write("Hosts/new.md", "# New\n\nquasar relay on CT729\n");
        assert_eq!(hit_ids(&call(&mut s, SEARCH_TOOL, json!({"query": "quasar"}))), ["notes:Hosts/new.md"]);
        notes.write("Hosts/new.md", "# New\n\npulsar relay\n");
        assert!(hit_ids(&call(&mut s, SEARCH_TOOL, json!({"query": "quasar"}))).is_empty());
        assert_eq!(hit_ids(&call(&mut s, SEARCH_TOOL, json!({"query": "pulsar"}))), ["notes:Hosts/new.md"]);
        std::fs::remove_file(notes.0.join("Hosts/new.md")).unwrap();
        assert!(hit_ids(&call(&mut s, SEARCH_TOOL, json!({"query": "pulsar"}))).is_empty());

        for bad in [
            json!({"query": "x", "limit": 0}),
            json!({"query": "x", "limit": 21}),
            json!({"query": "x", "scope": "notes"}),
            json!({"query": "  "}),
            json!({}),
        ] {
            assert_eq!(call(&mut s, SEARCH_TOOL, bad.clone())["isError"], true, "{bad}");
        }

        let db2 = TempDb::new();
        let mut unshared = lab(&db2, &notes, &[]);
        init(&mut unshared);
        let r = call(&mut unshared, SEARCH_TOOL, json!({"query": "CT729"}));
        assert_eq!(r["content"][0]["text"], "search failed: notes are not shared with MCP");
        let db3 = TempDb::new();
        let mut fake = server(&db3);
        init(&mut fake);
        assert_eq!(call(&mut fake, SEARCH_TOOL, json!({"query": "x"}))["isError"], true);
    }

    #[test]
    fn serve_skips_oversized_lines() {
        let db = TempDb::new();
        let mut s = server(&db);
        let mut input = Vec::new();
        input.extend_from_slice(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n");
        input.extend(std::iter::repeat_n(b'a', MAX_LINE + 10));
        input.extend_from_slice(b"\n\n\xff\n");
        input.extend_from_slice(b"{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}");
        let mut out = Vec::new();
        s.serve(&input[..], &mut out).unwrap();
        let lines: Vec<Value> =
            String::from_utf8(out).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        assert_eq!(lines.len(), 4);
        assert_eq!(lines[0]["id"], 1);
        assert_eq!(lines[1]["error"]["code"], INVALID_REQUEST);
        assert_eq!(lines[2]["error"]["code"], PARSE_ERROR);
        assert_eq!(lines[3]["id"], 2);
    }
}
