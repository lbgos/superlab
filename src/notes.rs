//! Markdown notes vault: scoped agent access, ranked search with snippets, wiki links,
//! atomic saves with optimistic revisions and single-file git commits.
//!
//! One in-memory index per vault serves every reader. It re-reads only files whose size
//! or mtime changed, and checks the vault for changes at most once per
//! `Config::rescan_after`; saves through the vault clear that wait.

use anyhow::{Context, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::MetadataExt;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Directory names hidden from agents unless the operator removes them from `Config::deny_dirs`.
pub const DEFAULT_DENY_DIRS: &[&str] = &["cyber", "credentials", "secrets", "chats", "transcripts"];
/// File-name fragments hidden from agents unless removed from `Config::deny_names`.
pub const DEFAULT_DENY_NAMES: &[&str] = &[
    "credential",
    "password",
    "passwd",
    "secret",
    "token",
    "apikey",
    "api-key",
    "api_key",
    "private-key",
    "id_rsa",
    "id_ed25519",
    "парол",
];
const SECRET_KEYS: &[&str] =
    &["password", "passwd", "secret", "token", "api_key", "apikey", "api-key", "private_key", "пароль", "Пароль"];
const SECRET_PREFIXES: &[&str] = &[
    "ghp_",
    "gho_",
    "ghs_",
    "ghu_",
    "ghr_",
    "github_pat_",
    "glpat-",
    "xoxb-",
    "xoxp-",
    "AKIA",
    "AIza",
    "tskey-",
    "sk_live_",
    "rk_live_",
    "sk_test_",
    "rk_test_",
    "xapp-",
    "xoxa-",
    "GOCSPX-",
    "shpat_",
    "shpss_",
    "shpca_",
    "shppa_",
    "npm_",
    "pypi-",
];
const BOUNDARY_PREFIXES: &[&str] = &["sk-", "hf_", "eyJ"];
const REDACTED: &str = "[redacted]";
const HELD_LOCAL: &str = "note had uncommitted local changes in git; saved, left uncommitted";
const HELD_IGNORED: &str = "note is ignored by git; saved, left uncommitted";
const GIT_FAILED: &str = "git commit failed; saved, left uncommitted";
const HELD_BUSY: &str = "a git merge, rebase, cherry-pick or bisect is in progress; saved, left uncommitted";
const HELD_STAGED: &str = "note was staged in git meanwhile; saved, left uncommitted";
const HELD_CONVERTED: &str = "note has a git filter or line-ending conversion; saved, left uncommitted";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoteError {
    NotFound,
    Denied(String),
    Invalid(String),
    /// The note changed since `expected_rev`; `current` is its revision now (None: absent).
    Conflict {
        current: Option<String>,
    },
}

impl fmt::Display for NoteError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Self::NotFound => write!(f, "note not found"),
            Self::Denied(m) => write!(f, "access denied: {m}"),
            Self::Invalid(m) => write!(f, "invalid request: {m}"),
            Self::Conflict { current } => write!(f, "revision conflict (current: {current:?})"),
        }
    }
}
impl std::error::Error for NoteError {}

#[derive(Clone, Debug)]
pub struct Config {
    pub root: PathBuf,
    pub deny_dirs: Vec<String>,
    pub deny_names: Vec<String>,
    pub max_results: usize,
    pub max_open_bytes: usize,
    pub max_index_bytes: u64,
    pub git: bool,
    /// Lock file shared by every process that writes or backs up this vault when it is
    /// not a git repository. Git vaults lock `superlab-notes.lock` in their git directory.
    pub lock_file: Option<PathBuf>,
    /// (name, email) for commits; falls back to the repository identity.
    pub commit_author: Option<(String, String)>,
    /// How long readers reuse the index before checking the vault for outside changes.
    pub rescan_after: Duration,
}

impl Config {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            deny_dirs: DEFAULT_DENY_DIRS.iter().map(|s| s.to_string()).collect(),
            deny_names: DEFAULT_DENY_NAMES.iter().map(|s| s.to_string()).collect(),
            max_results: 50,
            max_open_bytes: 256 * 1024,
            max_index_bytes: 2 * 1024 * 1024,
            git: true,
            lock_file: None,
            commit_author: None,
            rescan_after: Duration::from_secs(1),
        }
    }
}

/// Path prefixes a caller may read or write. `""` grants the whole (non-denied) vault.
#[derive(Clone, Debug, Default)]
pub struct Access {
    pub read: Vec<String>,
    pub write: Vec<String>,
}

impl Access {
    pub fn full() -> Self {
        Self { read: vec![String::new()], write: vec![String::new()] }
    }
    pub fn read_only() -> Self {
        Self { read: vec![String::new()], write: vec![] }
    }
    fn allows(list: &[String], path: &str) -> bool {
        list.iter().any(|p| {
            let p = p.trim_matches('/');
            p.is_empty() || path == p || path.strip_prefix(p).is_some_and(|r| r.starts_with('/'))
        })
    }
    pub fn can_read(&self, path: &str) -> bool {
        Self::allows(&self.read, path)
    }
    pub fn can_write(&self, path: &str) -> bool {
        Self::allows(&self.write, path)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Note {
    pub path: String,
    pub title: String,
    #[serde(rename = "revision")]
    pub rev: String,
    #[serde(rename = "body")]
    pub content: String,
    pub truncated: bool,
    pub redacted: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct Entry {
    pub path: String,
    pub title: String,
    pub size: u64,
    pub modified: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Hit {
    pub path: String,
    pub title: String,
    pub snippet: String,
    pub score: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct Link {
    pub target: String,
    pub path: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Links {
    pub outgoing: Vec<Link>,
    pub backlinks: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Saved {
    pub path: String,
    #[serde(rename = "revision")]
    pub rev: String,
    pub commit: Option<String>,
    pub commit_error: Option<String>,
}

/// Ranked notes for agents from [`Vault::find`].
#[derive(Debug, Clone, Serialize)]
pub struct Found {
    pub hits: Vec<FoundNote>,
    /// More notes matched than the limit allowed.
    pub more: bool,
    /// Notes in the caller's scope.
    pub notes: usize,
    /// Milliseconds since the index last checked the vault for changes.
    pub age_ms: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct FoundNote {
    pub path: String,
    pub title: String,
    /// Heading above the first snippet, when it is not the title.
    pub section: Option<String>,
    /// 1-based line of the first snippet.
    pub line: usize,
    /// Byte offset of that line in the text [`Vault::read`] returns; None past its size cap.
    pub cursor: Option<usize>,
    pub snippets: Vec<Snippet>,
    /// Query terms the note lacks.
    pub missing: Vec<String>,
    /// Unix seconds.
    pub modified: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Snippet {
    pub line: usize,
    pub text: String,
}

struct Doc {
    mtime: SystemTime,
    len: u64,
    title: String,
    title_l: String,
    path_l: String,
    body: String,
    body_l: String,
    /// Headings outside code fences: (byte offset of the line in `body`, text).
    heads: Vec<(usize, String)>,
    heads_l: String,
    links: Vec<String>,
}

#[derive(Default)]
struct Index {
    docs: HashMap<String, Doc>,
    /// Start of the last walk; None makes the next reader walk.
    walked: Option<Instant>,
}

pub struct Vault {
    cfg: Config,
    root: PathBuf,
    git_dir: Option<PathBuf>,
    /// The vault root relative to the repository top level, `""` or ending in `/`.
    git_prefix: String,
    index: Mutex<Index>,
    writer: Mutex<()>,
}

/// Held while saving; hold it around `backup::create` for a coherent snapshot.
pub struct WriteLock<'a> {
    vault: &'a Vault,
    _guard: MutexGuard<'a, ()>,
    _file: Option<File>,
}

pub fn rev(data: &[u8]) -> String {
    Sha256::digest(data)[..16].iter().map(|b| format!("{b:02x}")).collect()
}

fn denied(m: impl Into<String>) -> anyhow::Error {
    NoteError::Denied(m.into()).into()
}
fn invalid(m: impl Into<String>) -> anyhow::Error {
    NoteError::Invalid(m.into()).into()
}

impl Vault {
    pub fn open(cfg: Config) -> Result<Self> {
        let root = fs::canonicalize(&cfg.root).with_context(|| format!("notes root {}", cfg.root.display()))?;
        anyhow::ensure!(root.is_dir(), "notes root is not a directory");
        let repo = if cfg.git {
            git_in(&root, &["rev-parse", "--absolute-git-dir", "--show-prefix"], None, None)
                .ok()
                .filter(|o| o.status.success())
                .and_then(|o| {
                    let out = String::from_utf8(o.stdout).ok()?;
                    let mut lines = out.lines();
                    Some((PathBuf::from(lines.next()?), lines.next().unwrap_or("").to_string()))
                })
        } else {
            None
        };
        let (git_dir, git_prefix) = repo.map_or((None, String::new()), |(d, p)| (Some(d), p));
        Ok(Self { cfg, root, git_dir, git_prefix, index: Mutex::default(), writer: Mutex::default() })
    }

    pub fn config(&self) -> &Config {
        &self.cfg
    }

    pub fn write_lock(&self) -> Result<WriteLock<'_>> {
        let guard = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        let path = self.git_dir.as_ref().map(|d| d.join("superlab-notes.lock")).or_else(|| self.cfg.lock_file.clone());
        let file = match path {
            Some(p) => {
                let f = OpenOptions::new().create(true).append(true).open(p)?;
                // SAFETY: valid fd owned by `f`; the lock is released when `f` closes.
                if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX) } != 0 {
                    return Err(std::io::Error::last_os_error().into());
                }
                Some(f)
            }
            None => None,
        };
        Ok(WriteLock { vault: self, _guard: guard, _file: file })
    }

    fn is_hidden_name(&self, rel: &str, is_dir: bool) -> Option<String> {
        let parts: Vec<&str> = rel.split('/').collect();
        let dirs = if is_dir { &parts[..] } else { &parts[..parts.len() - 1] };
        for d in dirs {
            if self.cfg.deny_dirs.iter().any(|x| d.to_lowercase() == x.to_lowercase()) {
                return Some(format!("protected directory {d}"));
            }
        }
        if !is_dir {
            let name = parts[parts.len() - 1].to_lowercase();
            if let Some(x) = self.cfg.deny_names.iter().find(|x| name.contains(&x.to_lowercase())) {
                return Some(format!("protected file name ({x})"));
            }
        }
        None
    }

    /// Validates a vault-relative markdown path and returns its normalized form and full path.
    fn resolve(&self, path: &str) -> Result<(String, PathBuf)> {
        let rel = path.trim().trim_start_matches("./");
        if rel.is_empty() || rel.contains('\\') || rel.contains('\0') || rel.starts_with('/') {
            return Err(invalid("path must be relative"));
        }
        if rel.split('/').any(|c| c.is_empty() || c.starts_with('.') || c.starts_with('-')) {
            return Err(invalid("path has empty, dot, dash or hidden components"));
        }
        if !rel.ends_with(".md") || rel.len() <= 3 {
            return Err(invalid("only .md notes are accessible"));
        }
        if let Some(m) = self.is_hidden_name(rel, false) {
            return Err(denied(m));
        }
        let mut full = self.root.clone();
        for c in rel.split('/') {
            full.push(c);
            match fs::symlink_metadata(&full) {
                Ok(m) if m.file_type().is_symlink() => return Err(denied("symlinks are not followed")),
                Ok(_) => {}
                Err(e) if e.kind() == ErrorKind::NotFound => break,
                Err(e) => return Err(e.into()),
            }
        }
        if let Ok(m) = fs::symlink_metadata(&full) {
            if !m.is_file() {
                return Err(denied("not a regular file"));
            }
            if m.nlink() > 1 {
                return Err(denied("hard-linked notes are not accessible"));
            }
        }
        Ok((rel.to_string(), self.root.join(rel)))
    }

    fn walk(&self, rel: &str, out: &mut Vec<(String, SystemTime, u64)>) {
        let Ok(rd) = fs::read_dir(self.root.join(rel)) else { return };
        for e in rd.flatten() {
            let Ok(name) = e.file_name().into_string() else { continue };
            let Ok(ft) = e.file_type() else { continue };
            // Mirrors `resolve`: no hidden, dash-led, symlinked or hard-linked entries.
            if name.starts_with('.') || name.starts_with('-') || ft.is_symlink() {
                continue;
            }
            let p = if rel.is_empty() { name.clone() } else { format!("{rel}/{name}") };
            if ft.is_dir() {
                if self.is_hidden_name(&p, true).is_none() {
                    self.walk(&p, out);
                }
            } else if ft.is_file()
                && name.ends_with(".md")
                && self.is_hidden_name(&p, false).is_none()
                && let Ok(m) = e.metadata()
                && m.nlink() == 1
            {
                out.push((p, m.modified().unwrap_or(UNIX_EPOCH), m.len()));
            }
        }
    }

    /// Walks the vault at most once per `rescan_after` and re-reads only files whose size
    /// or mtime changed since the last walk.
    fn refresh(&self) -> MutexGuard<'_, Index> {
        let mut idx = self.index.lock().unwrap_or_else(|e| e.into_inner());
        if idx.walked.is_some_and(|t| t.elapsed() < self.cfg.rescan_after) {
            return idx;
        }
        let started = Instant::now();
        let mut files = Vec::new();
        self.walk("", &mut files);
        let live: HashSet<&str> = files.iter().map(|f| f.0.as_str()).collect();
        idx.docs.retain(|k, _| live.contains(k.as_str()));
        for (path, mtime, len) in &files {
            if idx.docs.get(path).is_some_and(|d| d.mtime == *mtime && d.len == *len) {
                continue;
            }
            idx.docs.remove(path);
            if *len > self.cfg.max_index_bytes {
                continue;
            }
            let Ok(text) = fs::read_to_string(self.root.join(path)) else { continue };
            let body = redact(&text).into_owned();
            let title = title_of(path, &body);
            let heads = headings(&body);
            let heads_l = norm(&heads.iter().map(|h| h.1.as_str()).collect::<Vec<_>>().join("\n"));
            idx.docs.insert(
                path.clone(),
                Doc {
                    mtime: *mtime,
                    len: *len,
                    title_l: norm(&title),
                    path_l: norm(path),
                    body_l: norm(&body),
                    links: wiki_links(&body),
                    title,
                    body,
                    heads,
                    heads_l,
                },
            );
        }
        idx.walked = Some(started);
        idx
    }

    /// Whether `read` would open `path` now, scope aside: same path checks, still a file.
    fn readable(&self, path: &str) -> bool {
        self.resolve(path).is_ok_and(|(_, full)| fs::symlink_metadata(full).is_ok_and(|m| m.is_file()))
    }

    pub fn read(&self, acc: &Access, path: &str) -> Result<Note> {
        let (rel, full) = self.resolve(path)?;
        if !acc.can_read(&rel) {
            return Err(denied("outside read scope"));
        }
        let data = match fs::read(&full) {
            Ok(d) => d,
            Err(e) if e.kind() == ErrorKind::NotFound => return Err(NoteError::NotFound.into()),
            Err(e) => return Err(e.into()),
        };
        let text = String::from_utf8(data).map_err(|_| invalid("note is not UTF-8"))?;
        let rev = rev(text.as_bytes());
        let red = redact(&text);
        let redacted = matches!(red, Cow::Owned(_));
        let (content, truncated) = cut(&red, self.cfg.max_open_bytes);
        Ok(Note { title: title_of(&rel, &red), path: rel, rev, content: content.to_string(), truncated, redacted })
    }

    pub fn list(&self, acc: &Access, prefix: &str, limit: usize) -> Vec<Entry> {
        let idx = self.refresh();
        let prefix = prefix.trim_matches('/');
        let mut out: Vec<Entry> = idx
            .docs
            .iter()
            .filter(|(p, _)| acc.can_read(p) && (prefix.is_empty() || p.starts_with(&format!("{prefix}/"))))
            .map(|(p, d)| Entry {
                path: p.clone(),
                title: d.title.clone(),
                size: d.len,
                modified: d.mtime.duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0),
            })
            .collect();
        out.sort_by(|a, b| a.path.cmp(&b.path));
        out.truncate(limit.min(self.cfg.max_results));
        out
    }

    pub fn search(&self, acc: &Access, query: &str, limit: usize) -> Vec<Hit> {
        let q = norm(query.trim());
        let terms: Vec<&str> = q.split_whitespace().take(8).collect();
        if terms.is_empty() {
            return vec![];
        }
        let idx = self.refresh();
        let mut hits: Vec<(u32, &String, &Doc)> = Vec::new();
        'docs: for (path, d) in idx.docs.iter().filter(|(p, _)| acc.can_read(p)) {
            let mut score = 0u32;
            for t in &terms {
                let s = 8 * d.title_l.contains(t) as u32
                    + 4 * d.path_l.contains(t) as u32
                    + d.body_l.matches(t).take(5).count() as u32;
                if s == 0 {
                    continue 'docs;
                }
                score += s;
            }
            if terms.len() > 1 {
                score += 10 * d.title_l.contains(q.as_str()) as u32 + 3 * d.body_l.contains(q.as_str()) as u32;
            }
            hits.push((score, path, d));
        }
        hits.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(b.1)));
        hits.into_iter()
            .filter(|h| self.readable(h.1))
            .take(limit.min(self.cfg.max_results))
            .map(|(score, path, d)| Hit {
                path: path.clone(),
                title: d.title.clone(),
                snippet: snippet(&d.body, &d.body_l, &terms),
                score,
            })
            .collect()
    }

    /// Snapshot the same redacted index as agent search. Apply both scopes before
    /// inspecting content and release the index lock before processing excerpts.
    pub(crate) fn question_notes(
        &self,
        acc: &Access,
        excluded: &[String],
        matches: impl Fn(&str, &str) -> bool,
    ) -> Vec<(String, String, String)> {
        let idx = self.refresh();
        let mut bytes = 0;
        let mut out = Vec::new();
        for (path, doc) in &idx.docs {
            if acc.can_read(path)
                && !Access::allows(excluded, path)
                && self.readable(path)
                && matches(&doc.title_l, &doc.body_l)
            {
                bytes += doc.body.len();
                if bytes > 16 * 1024 * 1024 || out.len() == 512 {
                    return vec![];
                }
                out.push((path.clone(), doc.title.clone(), doc.body.clone()));
            }
        }
        out
    }

    /// Ranked search for agents. Each term scores its best fit in the title, path and
    /// headings plus its body occurrences, weighted by how rare it is in scope. Notes
    /// matching the most terms come first; notes missing more than half drop out. Every hit
    /// passes `read`'s path checks again at query time, so deleted or swapped files vanish
    /// before the next rescan.
    pub fn find(&self, acc: &Access, query: &str, limit: usize) -> Found {
        self.find_excluding(acc, query, limit, &[])
    }

    pub(crate) fn find_excluding(&self, acc: &Access, query: &str, limit: usize, excluded: &[String]) -> Found {
        let terms = Term::parse(query);
        let idx = self.refresh();
        let age_ms = idx.walked.map_or(0, |t| t.elapsed().as_millis() as u64);
        let docs: Vec<(&String, &Doc)> =
            idx.docs.iter().filter(|(p, _)| acc.can_read(p) && !Access::allows(excluded, p)).collect();
        let mut found = Found { hits: vec![], more: false, notes: docs.len(), age_ms };
        if terms.is_empty() {
            return found;
        }
        let need = terms.len().div_ceil(2);
        let mut df = vec![0usize; terms.len()];
        let mut cands: Vec<(&String, &Doc, Vec<u32>)> = Vec::new();
        for &(path, d) in &docs {
            let s: Vec<u32> = terms.iter().map(|t| term_score(d, t)).collect();
            for (n, x) in df.iter_mut().zip(&s) {
                if *x > 0 {
                    *n += 1;
                }
            }
            if s.iter().filter(|&&x| x > 0).count() >= need {
                cands.push((path, d, s));
            }
        }
        let n = docs.len() as f64;
        let idf: Vec<f64> = df.iter().map(|&k| 1.0 + ((n + 1.0) / (k as f64 + 1.0)).ln()).collect();
        let phrase = terms.iter().map(|t| t.text.as_str()).collect::<Vec<_>>().join(" ");
        let mut ranked: Vec<(usize, f64, &String, &Doc, Vec<u32>)> = cands
            .into_iter()
            .map(|(path, d, s)| {
                let matched = s.iter().filter(|&&x| x > 0).count();
                let mut score: f64 = s.iter().zip(&idf).map(|(&x, w)| x as f64 * w).sum();
                if terms.len() > 1 {
                    let has = |hay: &String| if hay.contains(phrase.as_str()) { 1.0 } else { 0.0 };
                    score += 15.0 * has(&d.title_l) + 8.0 * has(&d.heads_l) + 5.0 * has(&d.body_l);
                }
                (matched, score, path, d, s)
            })
            .collect();
        ranked.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.total_cmp(&a.1)).then_with(|| a.2.cmp(b.2)));
        let limit = limit.min(self.cfg.max_results);
        for (_, _, path, d, s) in ranked {
            if found.hits.len() == limit {
                found.more = true;
                break;
            }
            if self.readable(path) {
                found.hits.push(self.found_note(path, d, &terms, &s));
            }
        }
        found
    }

    /// Up to two snippet lines (the best one, then one adding terms it lacks), the section
    /// heading above the first and a cursor to it.
    fn found_note(&self, path: &str, d: &Doc, terms: &[Term], scores: &[u32]) -> FoundNote {
        let starts = line_starts(&d.body);
        // `norm` keeps every char and newline in place, so line numbers agree between the two.
        let starts_l = line_starts(&d.body_l);
        // The title's own heading line only repeats the title.
        let title_at = d.heads.iter().find(|h| h.1 == d.title).map(|h| h.0);
        let mut by_line: BTreeMap<usize, (u32, u32, usize)> = BTreeMap::new();
        for (bit, t) in terms.iter().enumerate() {
            for (at, _) in occurrences(&d.body_l, t).take(64) {
                let line = starts_l.partition_point(|&s| s <= at) - 1;
                if title_at == Some(starts[line]) {
                    continue;
                }
                let e = by_line.entry(line).or_insert((0, 0, at));
                e.0 |= 1 << bit;
                e.1 += 1;
                e.2 = e.2.min(at);
            }
        }
        let is_head = |line: usize| d.heads.binary_search_by_key(&starts[line], |h| h.0).is_ok();
        let rank = |line: usize, mask: u32, n: u32| -> i64 {
            i64::from(mask.count_ones()) * 10 + i64::from(n.min(5)) - if is_head(line) { 2 } else { 0 }
        };
        let mut lines: Vec<(usize, (u32, u32, usize))> = by_line.into_iter().collect();
        lines.sort_by_key(|&(line, (mask, n, _))| (Reverse(rank(line, mask, n)), line));
        let mut picked: Vec<(usize, usize)> = Vec::new();
        let mut covered = 0u32;
        for &(line, (mask, _, at)) in &lines {
            if picked.len() == 2 {
                break;
            }
            if picked.is_empty() || mask & !covered != 0 {
                picked.push((line, at));
                covered |= mask;
            }
        }
        if picked.is_empty() {
            // Title or path hit only: lead with the first line of text.
            let lead = (0..starts.len().min(50)).find(|&i| {
                let t = line_at(&d.body, &starts, i).trim();
                !t.is_empty() && !t.starts_with('#') && t != "---"
            });
            picked.extend(lead.map(|i| (i, starts_l[i])));
        }
        let snippets: Vec<Snippet> = picked
            .iter()
            .map(|&(line, at)| {
                let col = d.body_l[starts_l[line]..at].chars().count();
                Snippet { line: line + 1, text: window(line_at(&d.body, &starts, line), col) }
            })
            .collect();
        let first = picked.first().map_or(0, |p| p.0);
        let at = starts[first];
        let section = d.heads.iter().take_while(|h| h.0 <= at).last().map(|h| h.1.clone()).filter(|s| *s != d.title);
        FoundNote {
            path: path.to_string(),
            title: d.title.clone(),
            section,
            line: first + 1,
            cursor: (at < self.cfg.max_open_bytes).then_some(at),
            snippets,
            missing: terms.iter().zip(scores).filter(|(_, s)| **s == 0).map(|(t, _)| t.text.clone()).collect(),
            modified: d.mtime.duration_since(UNIX_EPOCH).map_or(0, |x| x.as_secs()),
        }
    }

    pub fn links(&self, acc: &Access, path: &str) -> Result<Links> {
        let (rel, _) = self.resolve(path)?;
        if !acc.can_read(&rel) {
            return Err(denied("outside read scope"));
        }
        let idx = self.refresh();
        let doc = idx.docs.get(&rel).ok_or(NoteError::NotFound)?;
        let stems = stems(&idx.docs);
        let outgoing = doc
            .links
            .iter()
            .map(|t| Link { target: t.clone(), path: resolve_link(&stems, t).filter(|p| acc.can_read(p)) })
            .collect();
        let mut backlinks: Vec<String> = idx
            .docs
            .iter()
            .filter(|(p, d)| {
                acc.can_read(p) && d.links.iter().any(|t| resolve_link(&stems, t).as_deref() == Some(rel.as_str()))
            })
            .map(|(p, _)| p.clone())
            .collect();
        backlinks.sort();
        Ok(Links { outgoing, backlinks })
    }

    /// Writes `content` if the note's revision still equals `expected_rev`
    /// (`None`: the note must not exist yet), then commits exactly these bytes at this path.
    /// A note with local git changes (staged, unstaged, untracked or ignored) is saved but
    /// left uncommitted so the owner's edits never land in a service commit.
    pub fn save(
        &self,
        acc: &Access,
        path: &str,
        content: &str,
        expected_rev: Option<&str>,
        message: &str,
    ) -> Result<Saved> {
        self.write_lock()?.save(acc, path, content, expected_rev, message)
    }
}

impl WriteLock<'_> {
    /// Keep the vault locked across a read-modify-write and its durable receipt.
    pub(crate) fn save(
        &self,
        acc: &Access,
        path: &str,
        content: &str,
        expected_rev: Option<&str>,
        message: &str,
    ) -> Result<Saved> {
        let (rel, full) = self.vault.resolve(path)?;
        if !acc.can_write(&rel) {
            return Err(denied("outside write scope"));
        }
        if content.len() > self.vault.cfg.max_open_bytes {
            return Err(invalid("content too large"));
        }
        let committable = self.vault.committable(&rel);
        let current = match fs::read(&full) {
            Ok(d) => Some(d),
            Err(e) if e.kind() == ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        let current_rev = current.as_deref().map(rev);
        if current_rev.as_deref() != expected_rev {
            return Err(NoteError::Conflict { current: current_rev }.into());
        }
        if let Some(cur) = &current {
            let text = std::str::from_utf8(cur).map_err(|_| invalid("note is not UTF-8"))?;
            if cur.len() > self.vault.cfg.max_open_bytes || matches!(redact(text), Cow::Owned(_)) {
                return Err(denied("note is truncated or holds secrets; edit it directly"));
            }
        }
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent)?;
        }
        self.vault.resolve(&rel)?;
        write_atomic(&full, content.as_bytes())?;
        self.vault.index.lock().unwrap_or_else(|e| e.into_inner()).walked = None;
        let msg = if message.trim().is_empty() { format!("notes: update {rel}") } else { message.trim().to_string() };
        let committed = committable.and_then(|_| {
            let head = self.vault.git_out(&["rev-parse", "-q", "--verify", "HEAD^{commit}"], None, None).ok();
            self.vault.commit(&rel, content.as_bytes(), &msg, head.as_deref(), &|| Ok(()))
        });
        let (commit, commit_error) = match committed {
            Ok((c, warn)) => (c, warn.map(str::to_string)),
            Err(e) => (None, Some(e.to_string())),
        };
        Ok(Saved { path: rel, rev: rev(content.as_bytes()), commit, commit_error })
    }

    /// Opens `path` for appending in place: the same path checks as [`Vault::read`], no
    /// symlink as the last component, a regular file with one link and the inode the path
    /// names. Returns None when the note is absent and `create` is false. Whether git may
    /// commit the note is checked first, before a missing note is created.
    pub fn open_append(&self, acc: &Access, path: &str, create: bool) -> Result<Option<AppendTarget<'_, '_>>> {
        use std::os::unix::fs::OpenOptionsExt;
        let (rel, full) = self.vault.resolve(path)?;
        if !acc.can_write(&rel) {
            return Err(denied("outside write scope"));
        }
        // A filter or line-ending conversion would commit other bytes than the file holds.
        let committable = match self.vault.converts(&rel) {
            Ok(false) => self.vault.committable(&rel),
            Ok(true) => Err(HELD_CONVERTED),
            Err(e) => Err(e),
        };
        if committable == Err(HELD_CONVERTED) {
            tracing::warn!("{rel} has a git filter or line-ending conversion; appends to it are not committed");
        }
        let head = self.vault.git_out(&["rev-parse", "-q", "--verify", "HEAD^{commit}"], None, None).ok();
        #[cfg(test)]
        fault::point("git");
        let open = |new: bool| {
            let mut o = OpenOptions::new();
            o.read(true).append(true).custom_flags(libc::O_NOFOLLOW);
            if new {
                o.create_new(true);
            }
            o.open(&full)
        };
        let (file, created) = loop {
            match open(false) {
                Ok(f) => break (f, false),
                Err(e) if e.kind() == ErrorKind::NotFound && create => {}
                Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
                Err(e) if e.raw_os_error() == Some(libc::ELOOP) => return Err(denied("symlinks are not followed")),
                Err(e) => return Err(e.into()),
            }
            if let Some(parent) = full.parent() {
                fs::create_dir_all(parent)?;
            }
            self.vault.resolve(&rel)?;
            match open(true) {
                Ok(f) => break (f, true),
                Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.into()),
            }
        };
        let target = AppendTarget { lock: self, file, rel, full, committable, head };
        if created {
            sync_parent(&target.full)?;
        }
        if !target.named()? {
            return Err(denied("not a single-link regular file"));
        }
        #[cfg(test)]
        fault::point("opened");
        Ok(Some(target))
    }
}

/// What a file looked like at one moment; any write or truncation changes `ctime_ns`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileState {
    pub ino: u64,
    pub size: u64,
    pub ctime_ns: i64,
}

/// A note opened by [`WriteLock::open_append`]; the vault stays locked while it lives.
/// Nothing here truncates, rewrites or removes a file: bytes others put there stay.
pub struct AppendTarget<'l, 'a> {
    lock: &'l WriteLock<'a>,
    file: File,
    rel: String,
    full: PathBuf,
    /// Whether git may commit the note, checked before it was opened.
    committable: Result<(), &'static str>,
    head: Option<String>,
}

pub enum Append {
    Written(Appended),
    /// The path no longer names the opened file and none of the entry is in a file anyone
    /// can open by name: open the note again and append there.
    Moved,
    /// The entry was written, but the file the path names no longer holds it; it is not
    /// repeated.
    Gone(&'static str),
}

#[derive(Debug, Clone)]
pub struct Appended {
    /// Where the appended bytes start in the file.
    pub offset: u64,
    pub commit: Option<String>,
    pub commit_error: Option<String>,
}

impl AppendTarget<'_, '_> {
    pub fn state(&self) -> Result<FileState> {
        let m = self.file.metadata()?;
        Ok(FileState { ino: m.ino(), size: m.len(), ctime_ns: m.ctime() * 1_000_000_000 + m.ctime_nsec() })
    }

    /// Exactly `len` bytes at `offset`, or None when the file ends before them.
    pub fn read_at(&self, offset: u64, len: usize) -> Result<Option<Vec<u8>>> {
        use std::os::unix::fs::FileExt;
        let mut buf = vec![0; len];
        match self.file.read_exact_at(&mut buf, offset) {
            Ok(()) => Ok(Some(buf)),
            Err(e) if e.kind() == ErrorKind::UnexpectedEof => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// Whether the path still passes the open checks and names this file.
    fn named(&self) -> Result<bool> {
        let m = self.file.metadata()?;
        Ok(m.is_file()
            && m.nlink() == 1
            && self.lock.vault.resolve(&self.rel).is_ok()
            && fs::symlink_metadata(&self.full).is_ok_and(|p| p.is_file() && p.dev() == m.dev() && p.ino() == m.ino()))
    }

    /// Whether the path still names this file and it holds exactly `bytes` at `offset`. The
    /// last check before a confirmation: an outside writer can still act in the syscall-sized
    /// gap after it, which no check can close while outside writers do not take the lock.
    pub fn holds(&self, offset: u64, bytes: &[u8]) -> Result<bool> {
        Ok(self.named()? && self.read_at(offset, bytes.len())?.is_some_and(|b| b == bytes))
    }

    /// Allocates disk space for `len` bytes past the end without changing the size, so the
    /// write does not run out of space halfway. Filesystems without fallocate skip this.
    pub fn reserve(&self, len: u64) -> Result<()> {
        let size = self.state()?.size;
        // SAFETY: valid fd owned by `self.file`; KEEP_SIZE leaves the visible contents alone.
        let r = unsafe { libc::fallocate(self.file.as_raw_fd(), libc::FALLOC_FL_KEEP_SIZE, size as i64, len as i64) };
        if r != 0 {
            let e = std::io::Error::last_os_error();
            if !matches!(e.raw_os_error(), Some(libc::EOPNOTSUPP | libc::ENOSYS | libc::EINVAL)) {
                return Err(anyhow::Error::new(e).context("nothing was written"));
            }
        }
        #[cfg(test)]
        fault::point("allocated");
        Ok(())
    }

    /// The file's state now and `text` as an entry on its own line, ending in a newline.
    pub fn plan(&self, text: &str) -> Result<(FileState, String)> {
        let state = self.state()?;
        let mut entry = String::with_capacity(text.len() + 2);
        if state.size > 0 && self.read_at(state.size - 1, 1)? != Some(vec![b'\n']) {
            entry.push('\n');
        }
        entry.push_str(text);
        if !entry.ends_with('\n') {
            entry.push('\n');
        }
        #[cfg(test)]
        fault::point("planned");
        Ok((state, entry))
    }

    /// Appends `entry` if the path still names this file and it is still as `planned`;
    /// otherwise [`Append::Moved`] and nothing is written. A short write is completed only
    /// while the file still ends with our bytes. On any failure the bytes that landed stay.
    /// After the sync the path must still name this file; if it was renamed over, the
    /// entry only reached an unlinked file and is [`Append::Moved`]; if this file was
    /// renamed elsewhere, the entry stays there and the append is [`Append::Gone`], as it
    /// is when the bytes at the offset are not the entry. Commits only when the note was clean in git
    /// before, is HEAD's version plus exactly `entry` and HEAD did not move. The caller
    /// checks [`AppendTarget::holds`] once more right before it confirms anything.
    pub fn write(&self, planned: FileState, entry: &[u8], message: &str) -> Result<Append> {
        use std::io::Seek;
        if !self.named()? || self.state()? != planned {
            return Ok(Append::Moved);
        }
        #[cfg(test)]
        fault::point("checked");
        let incomplete = |done: usize, e: &dyn fmt::Display| {
            if done == 0 {
                anyhow::anyhow!("nothing was written: {e}")
            } else {
                anyhow::anyhow!("{done} of {} bytes of the entry landed and were left in place: {e}", entry.len())
            }
        };
        let (mut done, mut end) = (0, 0);
        while done < entry.len() {
            if done > 0 {
                #[cfg(test)]
                fault::point("short");
                let ours = &entry[..done];
                if !self.named()? || self.state()?.size != end || !self.holds(end - done as u64, ours)? {
                    return Err(incomplete(done, &"the file changed after a short write"));
                }
            }
            let n = match write_once(&self.file, &entry[done..]) {
                Ok(0) => return Err(incomplete(done, &std::io::Error::from(ErrorKind::WriteZero))),
                Ok(n) => n,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) => return Err(incomplete(done, &e)),
            };
            let pos = (&self.file).stream_position()?;
            if done > 0 && pos - n as u64 != end {
                return Err(incomplete(done + n, &"another write landed inside the entry"));
            }
            (done, end) = (done + n, pos);
        }
        let offset = end - entry.len() as u64;
        #[cfg(test)]
        fault::point("written");
        sync_file(&self.file).context("the entry was written but not synced")?;
        #[cfg(test)]
        fault::point("synced");
        if !self.named()? {
            if self.file.metadata()?.nlink() == 0 {
                return Ok(Append::Moved);
            }
            return Ok(Append::Gone("the note was renamed while the entry was written; it stays in the renamed file"));
        }
        if !self.holds(offset, entry)? {
            return Ok(Append::Gone("the note changed right after the entry was written; it is not repeated"));
        }
        #[cfg(test)]
        fault::point("verified");
        self.lock.vault.index.lock().unwrap_or_else(|e| e.into_inner()).walked = None;
        let (commit, commit_error) =
            match self.committable.and_then(|_| self.commit(planned.size, offset, entry, message)) {
                Ok((c, warn)) => (c, warn.map(str::to_string)),
                Err(e) => (None, Some(e.to_string())),
            };
        Ok(Append::Written(Appended { offset, commit, commit_error }))
    }

    fn commit(
        &self,
        before: u64,
        offset: u64,
        entry: &[u8],
        message: &str,
    ) -> Result<(Option<String>, Option<&'static str>), &'static str> {
        const CHANGED: &str = "note changed outside the hub during the append; saved, left uncommitted";
        let vault = self.lock.vault;
        let size = before + entry.len() as u64;
        // Unchanged since the write: still named, nothing added, our entry at the end.
        let intact = || {
            self.named().unwrap_or(false)
                && self.state().is_ok_and(|s| s.size == size)
                && self.read_at(before, entry.len()).ok().flatten().is_some_and(|t| t == entry)
        };
        if offset != before || !intact() {
            return Err(CHANGED);
        }
        let head = self.head.as_deref();
        if vault.git_out(&["rev-parse", "-q", "--verify", "HEAD^{commit}"], None, None).ok().as_deref() != head {
            return Err("git HEAD moved during the append; saved, left uncommitted");
        }
        let data = self.read_at(0, size as usize).ok().flatten().ok_or(GIT_FAILED)?;
        // The status check ran before the write; prove the bytes we appended to are still HEAD's.
        let path = format!("--path={}", self.rel);
        let prefix = vault.git_out(&["hash-object", "--stdin", &path], None, Some(&data[..before as usize]))?;
        let top = format!("{}{}", vault.git_prefix, self.rel);
        let base =
            head.and_then(|h| vault.git_out(&["rev-parse", "-q", "--verify", &format!("{h}:{top}")], None, None).ok());
        if base.map_or(before != 0, |b| b != prefix) {
            return Err(CHANGED);
        }
        vault.commit(&self.rel, &data, message, head, &|| if intact() { Ok(()) } else { Err(CHANGED) })
    }
}

/// One write call.
fn write_once(file: &File, data: &[u8]) -> std::io::Result<usize> {
    #[cfg(test)]
    if let Some(r) = fault::write(file, data) {
        return r;
    }
    (&*file).write(data)
}

fn sync_file(file: &File) -> std::io::Result<()> {
    #[cfg(test)]
    if fault::sync_fails() {
        return Err(std::io::Error::from_raw_os_error(libc::EIO));
    }
    file.sync_all()
}

fn sync_parent(full: &Path) -> std::io::Result<()> {
    File::open(full.parent().unwrap_or(Path::new(".")))?.sync_all()
}

/// Test hooks for appends and commits, set per thread.
#[cfg(test)]
pub(crate) mod fault {
    use std::cell::{Cell, RefCell};
    use std::fs::File;
    use std::io::Write;

    type Hook = Box<dyn FnOnce()>;

    thread_local! {
        static AT: RefCell<Option<(&'static str, Hook)>> = RefCell::new(None);
        static SEEN: RefCell<Vec<&'static str>> = const { RefCell::new(Vec::new()) };
        static SHORT: Cell<Option<(usize, bool)>> = const { Cell::new(None) };
        static FAILING: Cell<bool> = const { Cell::new(false) };
        static SYNC_FAILS: Cell<bool> = const { Cell::new(false) };
    }

    /// Runs `f` once when an append on this thread reaches `point`.
    pub fn at(point: &'static str, f: impl FnOnce() + 'static) {
        AT.with(|a| *a.borrow_mut() = Some((point, Box::new(f))));
    }

    /// The points appends on this thread reached since the last call, in order.
    pub fn seen() -> Vec<&'static str> {
        SEEN.with(|s| s.take())
    }

    /// The next write call writes only `n` bytes (fails when 0); with `then_fail` the one
    /// after it fails like a full disk.
    pub fn short_write(n: usize, then_fail: bool) {
        SHORT.with(|s| s.set(Some((n, then_fail))));
    }

    /// The next sync fails.
    pub fn fail_sync() {
        SYNC_FAILS.with(|s| s.set(true));
    }

    pub(crate) fn point(name: &'static str) {
        SEEN.with(|s| s.borrow_mut().push(name));
        let hook = AT.with(|a| {
            let mut a = a.borrow_mut();
            if a.as_ref().is_some_and(|(p, _)| *p == name) { a.take().map(|(_, f)| f) } else { None }
        });
        if let Some(f) = hook {
            f();
        }
    }

    pub(super) fn write(file: &File, data: &[u8]) -> Option<std::io::Result<usize>> {
        let full = || std::io::Error::from_raw_os_error(libc::ENOSPC);
        if FAILING.with(|f| f.take()) {
            return Some(Err(full()));
        }
        let (n, then_fail) = SHORT.with(|s| s.take())?;
        if n == 0 {
            return Some(Err(full()));
        }
        FAILING.with(|f| f.set(then_fail));
        Some((&*file).write(&data[..n.min(data.len())]))
    }

    pub(super) fn sync_fails() -> bool {
        SYNC_FAILS.with(|s| s.take())
    }
}

impl Vault {
    fn git(&self, args: &[&str], index: Option<&Path>, input: Option<&[u8]>) -> Result<Output, &'static str> {
        // No hooks and no fsmonitor daemon: nothing configured to run can hold the vault lock.
        let mut cmd =
            vec!["-c", "commit.gpgsign=false", "-c", "core.hooksPath=/dev/null", "-c", "core.fsmonitor=false"];
        let ident;
        if let Some((n, e)) = &self.cfg.commit_author {
            ident = [format!("user.name={n}"), format!("user.email={e}")];
            cmd.extend(["-c", &ident[0], "-c", &ident[1]]);
        }
        cmd.extend(args);
        git_in(&self.root, &cmd, index, input).map_err(|_| GIT_FAILED)
    }

    /// Trimmed stdout of a successful git command.
    fn git_out(&self, args: &[&str], index: Option<&Path>, input: Option<&[u8]>) -> Result<String, &'static str> {
        let o = self.git(args, index, input)?;
        if !o.status.success() {
            return Err(GIT_FAILED);
        }
        String::from_utf8(o.stdout).map(|s| s.trim().to_string()).map_err(|_| GIT_FAILED)
    }

    /// Ok when `rel` is clean in git: tracked and unchanged, or absent and not ignored,
    /// and no merge, rebase, cherry-pick, revert or bisect is in progress.
    fn committable(&self, rel: &str) -> Result<(), &'static str> {
        if self.git_dir.is_none() {
            return Err("not a git repository");
        }
        if self.busy() {
            return Err(HELD_BUSY);
        }
        let st = self.git(
            &["status", "--porcelain", "-z", "--untracked-files=all", "--ignored=matching", "--", rel],
            None,
            None,
        )?;
        if !st.status.success() {
            return Err(GIT_FAILED);
        }
        if st.stdout.starts_with(b"!!") {
            return Err(HELD_IGNORED);
        }
        if !st.stdout.is_empty() {
            return Err(HELD_LOCAL);
        }
        // check-ignore rejects GIT_LITERAL_PATHSPECS; "./" keeps a leading ':' literal.
        match self.git(&["check-ignore", "-q", "--", &format!("./{rel}")], None, None)?.status.code() {
            Some(1) => Ok(()),
            Some(0) => Err(HELD_IGNORED),
            _ => Err(GIT_FAILED),
        }
    }

    /// Whether git would convert `rel` between the worktree and a blob: a filter, text or
    /// eol attribute, ident, a working-tree encoding, or core.autocrlf for a text path.
    /// Reads attributes and config only; no filter runs.
    fn converts(&self, rel: &str) -> Result<bool, &'static str> {
        if self.git_dir.is_none() {
            return Ok(false);
        }
        let attrs = ["filter", "text", "eol", "ident", "working-tree-encoding", "crlf"];
        let mut args = vec!["check-attr"];
        args.extend(attrs);
        let path = format!("./{rel}");
        args.extend(["--", &path]);
        let out = self.git_out(&args, None, None)?;
        let mut text_unset = false;
        for line in out.lines() {
            let mut parts = line.rsplitn(3, ": ");
            let (value, attr) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
            match (attr, value) {
                (_, "unspecified") => {}
                ("text" | "crlf", "unset") => text_unset = true,
                (_, "unset") => {}
                _ => return Ok(true),
            }
        }
        let autocrlf = self.git(&["config", "--get", "core.autocrlf"], None, None)?;
        let autocrlf = String::from_utf8_lossy(&autocrlf.stdout).trim().to_lowercase();
        Ok(!text_unset && !matches!(autocrlf.as_str(), "" | "false" | "no" | "off" | "0"))
    }

    /// A merge, rebase, cherry-pick, revert or bisect is in progress.
    fn busy(&self) -> bool {
        const BUSY: &[&str] = &[
            "rebase-merge",
            "rebase-apply",
            "MERGE_HEAD",
            "CHERRY_PICK_HEAD",
            "REVERT_HEAD",
            "BISECT_LOG",
            "sequencer",
        ];
        self.git_dir.as_ref().is_some_and(|d| BUSY.iter().any(|f| fs::symlink_metadata(d.join(f)).is_ok()))
    }

    /// `rel`'s entry in `head` as "mode object", None when absent; and whether the real
    /// index holds exactly that entry, unconflicted.
    fn head_entry(&self, rel: &str, head: Option<&str>) -> Result<(Option<String>, bool), &'static str> {
        let tree = match head {
            Some(h) => self.git_out(&["ls-tree", h, "--", rel], None, None)?,
            None => String::new(),
        };
        // ls-tree: "<mode> blob <object>\t<path>"; ls-files -s: "<mode> <object> <stage>\t<path>".
        let want = tree.split_once('\t').and_then(|(m, _)| m.split_once(" blob ")).map(|(m, o)| format!("{m} {o}"));
        let index = self.git_out(&["ls-files", "-s", "--", rel], None, None)?;
        let have = (!index.contains('\n')).then(|| index.split_once('\t').map(|(m, _)| m.to_string()));
        let staged = match (&want, have) {
            (None, Some(None)) => index.is_empty(),
            (Some(w), Some(Some(h))) => h == format!("{w} 0"),
            _ => false,
        };
        Ok((want, staged))
    }

    /// Commits `data` at `rel` on top of `head` through a private index, so the worktree and
    /// every other staged entry stay untouched. Right before HEAD moves, and only if nobody
    /// else moved it: no merge, rebase, cherry-pick, revert or bisect in progress, `verify`
    /// passes and the real index still holds `head`'s entry for `rel`. Returns the new
    /// commit (None: nothing changed) and a warning when it could not refresh the real
    /// index entry afterwards.
    fn commit(
        &self,
        rel: &str,
        data: &[u8],
        msg: &str,
        head: Option<&str>,
        verify: &dyn Fn() -> Result<(), &'static str>,
    ) -> Result<(Option<String>, Option<&'static str>), &'static str> {
        let git_dir = self.git_dir.as_deref().ok_or("not a git repository")?;
        let top = format!("{}{rel}", self.git_prefix);
        let (base, _) = self.head_entry(rel, head)?;
        let head = head.map(str::to_string);
        let mode = if base.as_deref().is_some_and(|b| b.starts_with("100755 ")) { "100755" } else { "100644" };
        let blob = self.git_out(&["hash-object", "-w", "--stdin", &format!("--path={rel}")], None, Some(data))?;
        let entry = format!("{mode},{blob},{top}");

        let tmp = git_dir.join("superlab-notes.index");
        let _ = fs::remove_file(&tmp);
        let tree = (|| {
            if let Some(h) = &head {
                self.git_out(&["read-tree", h], Some(&tmp), None)?;
            }
            self.git_out(&["update-index", "--add", "--cacheinfo", &entry], Some(&tmp), None)?;
            self.git_out(&["write-tree"], Some(&tmp), None)
        })();
        let _ = fs::remove_file(&tmp);
        let tree = tree?;
        if let Some(h) = &head
            && self.git_out(&["rev-parse", &format!("{h}^{{tree}}")], None, None)? == tree
        {
            return Ok((None, None));
        }

        let mut args = vec!["commit-tree", &tree, "-m", msg];
        if let Some(h) = &head {
            args.extend(["-p", h]);
        }
        let new = self.git_out(&args, None, None)?;
        if !self.head_entry(rel, head.as_deref())?.1 {
            return Err(HELD_STAGED);
        }
        if self.busy() {
            return Err(HELD_BUSY);
        }
        verify()?;
        #[cfg(test)]
        fault::point("ref");
        let reflog = format!("commit: {msg}");
        self.git_out(&["update-ref", "-m", &reflog, "HEAD", &new, head.as_deref().unwrap_or("")], None, None)?;
        #[cfg(test)]
        fault::point("index");
        // The index still holds the old HEAD's entry: nobody staged the note meanwhile.
        let unchanged = self.head_entry(rel, head.as_deref()).is_ok_and(|(_, same)| same);
        let refreshed =
            unchanged && self.git_out(&["update-index", "--add", "--cacheinfo", &entry], None, None).is_ok();
        let warn = "committed; the git index entry for the note was left as it was";
        Ok((Some(new), (!refreshed).then_some(warn)))
    }
}

/// Runs git at `dir` with literal pathspecs (except for check-ignore, which rejects them),
/// an optional index file and optional stdin. Accepted: no timeout, so a hung clean filter
/// holds the caller (and the vault lock) until it exits.
fn git_in(dir: &Path, args: &[&str], index: Option<&Path>, input: Option<&[u8]>) -> std::io::Result<Output> {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(dir).args(args);
    for v in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_OBJECT_DIRECTORY", "GIT_ALTERNATE_OBJECT_DIRECTORIES"]
    {
        cmd.env_remove(v);
    }
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    let mut sub = args.iter();
    while sub.as_slice().first() == Some(&"-c") {
        sub.nth(1);
    }
    if sub.next() != Some(&"check-ignore") {
        cmd.env("GIT_LITERAL_PATHSPECS", "1");
    }
    if let Some(i) = index {
        cmd.env("GIT_INDEX_FILE", i);
    }
    cmd.stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() });
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn()?;
    if let (Some(data), Some(mut stdin)) = (input, child.stdin.take()) {
        stdin.write_all(data)?;
    }
    child.wait_with_output()
}

fn write_atomic(full: &Path, data: &[u8]) -> Result<()> {
    let dir = full.parent().context("no parent")?;
    let name = full.file_name().context("no file name")?.to_string_lossy();
    let tmp = dir.join(format!(".{name}.tmp{}", std::process::id()));
    let _ = fs::remove_file(&tmp);
    let mut f = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
    if let Ok(m) = fs::metadata(full) {
        f.set_permissions(m.permissions())?;
    }
    let res = f.write_all(data).and_then(|_| f.sync_all()).and_then(|_| fs::rename(&tmp, full));
    if let Err(e) = res {
        let _ = fs::remove_file(&tmp);
        return Err(e.into());
    }
    File::open(dir)?.sync_all()?;
    Ok(())
}

/// Lowercases char by char (one char out per char in) so offsets map back to the source.
fn norm(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '\u{2019}' | '\u{02BC}' | '\u{2018}' | '`' => '\'',
            c => c.to_lowercase().next().unwrap_or(c),
        })
        .collect()
}

fn cut(s: &str, max: usize) -> (&str, bool) {
    if s.len() <= max {
        return (s, false);
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    (&s[..end], true)
}

fn title_of(path: &str, body: &str) -> String {
    body.lines()
        .find_map(|l| l.strip_prefix("# ").map(|t| t.trim().to_string()))
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| path.rsplit('/').next().unwrap_or(path).trim_end_matches(".md").to_string())
}

fn snippet(body: &str, body_l: &str, terms: &[&str]) -> String {
    let at = terms.iter().filter_map(|t| body_l.find(t)).min().unwrap_or(0);
    let start_char = body_l[..at].chars().count().saturating_sub(60);
    let raw: String = body.chars().skip(start_char).take(180).collect();
    let mut s = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if start_char > 0 {
        s.insert(0, '…');
    }
    if body.chars().count() > start_char + 180 {
        s.push('…');
    }
    s
}

/// Dropped with single characters (I, a) unless nothing else is left.
const STOP_WORDS: &[&str] = &[
    "an", "and", "are", "at", "be", "by", "can", "do", "does", "for", "from", "how", "in", "is", "it", "my", "of",
    "on", "or", "should", "that", "the", "this", "to", "what", "when", "where", "which", "who", "why", "with",
];
const MAX_TERMS: usize = 8;
const SNIPPET_CHARS: usize = 160;

/// How a match sits in the surrounding text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Fit {
    Inside = 0,
    /// Starts a word.
    Start = 1,
    /// Is a whole word.
    Word = 2,
}

struct Term {
    text: String,
    /// Weakest fit that counts: terms with digits (CT729, hvx2, 10.0.0.5) match whole
    /// words only, short words (zfs, dns) must start a word, longer words match anywhere.
    min: Fit,
}

impl Term {
    fn parse(query: &str) -> Vec<Term> {
        let q = norm(query);
        let words: Vec<&str> = q
            .split_whitespace()
            .map(|w| w.trim_matches(|c: char| !c.is_alphanumeric()))
            .filter(|w| !w.is_empty() && w.chars().count() <= 64)
            .collect();
        let content: Vec<&str> =
            words.iter().copied().filter(|w| w.chars().nth(1).is_some() && !STOP_WORDS.contains(w)).collect();
        let keep = if content.is_empty() { words } else { content };
        let mut out: Vec<Term> = Vec::new();
        for w in keep {
            if out.len() == MAX_TERMS {
                break;
            }
            if out.iter().any(|t| t.text == w) {
                continue;
            }
            let min = if w.chars().any(|c| c.is_ascii_digit()) {
                Fit::Word
            } else if w.chars().count() <= 3 {
                Fit::Start
            } else {
                Fit::Inside
            };
            out.push(Term { text: w.to_string(), min });
        }
        out
    }
}

/// Byte offsets in `hay` where `t` occurs with at least its required fit.
fn occurrences<'a>(hay: &'a str, t: &'a Term) -> impl Iterator<Item = (usize, Fit)> + 'a {
    hay.match_indices(t.text.as_str()).filter_map(move |(i, m)| {
        let before = hay[..i].chars().next_back().is_none_or(|c| !c.is_alphanumeric());
        let after = hay[i + m.len()..].chars().next().is_none_or(|c| !c.is_alphanumeric());
        let fit = match (before, after) {
            (true, true) => Fit::Word,
            (true, false) => Fit::Start,
            _ => Fit::Inside,
        };
        (fit >= t.min).then_some((i, fit))
    })
}

/// Points for the best fit of `t` in a short field, indexed by [`Fit`].
fn field(hay: &str, t: &Term, points: [u32; 3]) -> u32 {
    occurrences(hay, t).map(|(_, f)| f).max().map_or(0, |f| points[f as usize])
}

fn term_score(d: &Doc, t: &Term) -> u32 {
    let body: u32 = occurrences(&d.body_l, t).take(8).map(|(_, f)| if f == Fit::Word { 2 } else { 1 }).sum();
    field(&d.title_l, t, [4, 8, 12]) + field(&d.path_l, t, [3, 5, 8]) + field(&d.heads_l, t, [2, 4, 6]) + body
}

/// Markdown headings outside fenced code: (byte offset of the line, text).
fn headings(body: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let mut fence = false;
    let mut at = 0;
    for line in body.split_inclusive('\n') {
        let t = line.trim();
        if t.starts_with("```") || t.starts_with("~~~") {
            fence = !fence;
        } else if !fence {
            let text = t.trim_start_matches('#');
            let level = t.len() - text.len();
            let text = text.trim().trim_end_matches('#').trim();
            if (1..=6).contains(&level) && t[level..].starts_with(' ') && !text.is_empty() {
                out.push((at, text.to_string()));
            }
        }
        at += line.len();
    }
    out
}

fn line_starts(s: &str) -> Vec<usize> {
    std::iter::once(0).chain(s.match_indices('\n').map(|(i, _)| i + 1)).collect()
}

fn line_at<'a>(s: &'a str, starts: &[usize], i: usize) -> &'a str {
    let end = starts.get(i + 1).map_or(s.len(), |&e| e - 1);
    &s[starts[i]..end]
}

/// At most `SNIPPET_CHARS` chars of `line` around char `col`, whitespace collapsed.
fn window(line: &str, col: usize) -> String {
    let n = line.chars().count();
    let start = if n <= SNIPPET_CHARS { 0 } else { col.saturating_sub(SNIPPET_CHARS / 3).min(n - SNIPPET_CHARS) };
    let raw: String = line.chars().skip(start).take(SNIPPET_CHARS).collect();
    let mut s = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if start > 0 {
        s.insert(0, '…');
    }
    if start + SNIPPET_CHARS < n {
        s.push('…');
    }
    s
}

fn wiki_links(body: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = body;
    while let Some(i) = rest.find("[[") {
        rest = &rest[i + 2..];
        let Some(j) = rest.find("]]") else { break };
        let inner = &rest[..j];
        if !inner.contains('\n') {
            let t = inner.split('|').next().unwrap_or("").split('#').next().unwrap_or("").trim();
            if !t.is_empty() && !out.iter().any(|o| o == t) {
                out.push(t.to_string());
            }
        }
        rest = &rest[j + 2..];
    }
    out
}

type Stems<'a> = HashMap<&'a str, Vec<(&'a str, &'a str)>>;

/// Groups notes by lowercase file stem so link resolution is a map lookup.
fn stems(idx: &HashMap<String, Doc>) -> Stems<'_> {
    let mut m: Stems = HashMap::new();
    for (p, d) in idx {
        let pl = d.path_l.trim_end_matches(".md");
        m.entry(pl.rsplit('/').next().unwrap_or(pl)).or_default().push((p, pl));
    }
    m
}

/// Exact path match wins, then the shortest path with the same stem.
fn resolve_link(stems: &Stems, target: &str) -> Option<String> {
    let t = norm(target.trim_end_matches(".md"));
    stems
        .get(t.rsplit('/').next().unwrap_or(&t))?
        .iter()
        .map(|(p, pl)| (*pl != t, p.len(), *p))
        .min()
        .map(|(_, _, p)| p.to_string())
}

/// Byte offset just past the `:`/`=` of a `key: value` pair whose key ends in `k`.
/// A plural key (`tokens`, `passwords`) counts only when its value is not a plain number,
/// so `max tokens: 4096` stays readable while `passwords: hunter2` is masked.
fn secret_value_at(body: &str, lower: &str, k: &str) -> Option<usize> {
    lower.match_indices(k).find_map(|(i, _)| {
        let mut at = i + k.len();
        let plural = lower[at..].starts_with('s');
        if plural {
            at += 1;
        }
        if lower[at..].starts_with(|c: char| c.is_alphabetic()) {
            return None;
        }
        let sep = lower[at..].find([':', '='])? + at;
        let value = body[sep + 1..].trim();
        let numeric = value.chars().all(|c| c.is_ascii_digit() || c == '_' || c == ',' || c == '.');
        (sep - at <= 24 && !value.is_empty() && !(plural && numeric)).then_some(sep + 1)
    })
}

// Formats without a long, distinctive prefix need their structure checked.
// Inspect them here so that notes, MCP activity and build logs agree.
fn service_token(text: &str) -> bool {
    let base = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_');
    for word in text.split(|c: char| !base(c) && !matches!(c, '.' | ':')) {
        if word.len() < 32 {
            continue;
        }
        for (i, _) in word.match_indices(':') {
            let before = &word[..i];
            let id = before.rsplit(|c: char| !c.is_ascii_digit()).next().unwrap_or_default();
            if (5..=12).contains(&id.len()) && word[i + 1..].chars().take_while(|&c| base(c)).take(35).count() == 35 {
                return true;
            }
        }
        for part in word.split(':') {
            let mut pieces = part.split('.');
            if let (Some(id), Some(time), Some(mac)) = (pieces.next(), pieces.next(), pieces.next())
                && ((id.starts_with("eyJ") && time.starts_with("eyJ") && !mac.is_empty())
                    || ((23..=28).contains(&id.len()) && (6..=7).contains(&time.len()) && mac.len() >= 27))
            {
                return true;
            }
        }
    }
    false
}

/// Count the minimum length from the prefix, even when attached to a label.
/// Ambiguous prefixes still need a boundary so words like `task-runner` stay visible.
pub(crate) fn contains_secret_token(text: &str) -> bool {
    text.split(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '_' | '-')).any(|word| {
        word.as_bytes().windows(20).enumerate().any(|(offset, token)| {
            let matches = |p: &&str| token[..p.len()].eq_ignore_ascii_case(p.as_bytes());
            let rest = &word.as_bytes()[offset..];
            let hex_key = |prefix: &[u8]| {
                rest.strip_prefix(prefix)
                    .and_then(|s| s.get(..32))
                    .is_some_and(|key| key.iter().all(u8::is_ascii_hexdigit))
            };
            SECRET_PREFIXES.iter().any(matches)
                || (offset == 0 && BOUNDARY_PREFIXES.iter().any(matches))
                || (token.starts_with(b"ASIA")
                    && token[4..].iter().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit()))
                || hex_key(b"SK")
                || hex_key(b"key-")
        })
    }) || service_token(text)
}

/// Masks private keys, `key: value` secrets and well-known token formats.
pub fn redact(text: &str) -> Cow<'_, str> {
    let mut out = String::with_capacity(text.len());
    let mut changed = false;
    let mut in_key = false;
    for line in text.split_inclusive('\n') {
        let body = line.trim_end_matches(['\n', '\r']);
        let eol = &line[body.len()..];
        if body.contains("-----BEGIN") && body.contains("PRIVATE KEY") {
            in_key = true;
        }
        if in_key {
            in_key = !(body.contains("-----END") && body.contains("PRIVATE KEY"));
            out.push_str(REDACTED);
            out.push_str(eol);
            changed = true;
            continue;
        }
        let lower = body.to_ascii_lowercase();
        let kv = SECRET_KEYS.iter().find_map(|k| secret_value_at(body, &lower, k));
        let visible = match kv {
            Some(sep) => &body[..sep],
            None => body,
        };
        // Mask the whole word so any trailing segments of a dotted token stay hidden.
        for (i, word) in visible.split(' ').enumerate() {
            if i != 0 {
                out.push(' ');
            }
            if contains_secret_token(word) {
                changed = true;
                out.push_str(REDACTED);
            } else {
                out.push_str(word);
            }
        }
        if kv.is_some() {
            changed = true;
            out.push(' ');
            out.push_str(REDACTED);
        }
        out.push_str(eol);
    }
    if changed { Cow::Owned(out) } else { Cow::Borrowed(text) }
}

#[cfg(test)]
mod tests {
    #[test]
    fn service_credentials_are_recognized_in_shared_text() {
        for prefix in ["ghu_", "sk_live_", "rk_live_", "shpat_", "SK", "key-"] {
            assert!(super::contains_secret_token(&format!("log:{prefix}{}", "abcdef12".repeat(4))));
        }
        for text in [
            format!("ASIA{}", "XYZ1".repeat(4)),
            format!("123456789:{}", "a".repeat(35)),
            format!("{}.{}.{}", "A".repeat(24), "t".repeat(6), "b".repeat(27)),
        ] {
            assert!(super::contains_secret_token(&text));
        }
        assert!(super::contains_secret_token("eyJfixtureheader.eyJfixturepayload.fixture"));
        assert!(!super::contains_secret_token("AsiaPacificRegionExtensions"));
    }

    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("notes-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }
    fn sh(dir: &Path, args: &[&str]) -> String {
        let o = git_in(dir, &[&["-c", "user.name=t", "-c", "user.email=t@t"], args].concat(), None, None).unwrap();
        assert!(o.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8_lossy(&o.stdout).into_owned()
    }
    fn vault(dir: &Path) -> Vault {
        let mut c = Config::new(dir);
        c.commit_author = Some(("notes".into(), "notes@example.invalid".into()));
        Vault::open(c).unwrap()
    }
    fn err(r: Result<impl fmt::Debug>) -> NoteError {
        r.unwrap_err().downcast::<NoteError>().unwrap()
    }

    fn repo(name: &str) -> PathBuf {
        let d = tmp(name);
        sh(&d, &["init", "-q"]);
        fs::write(d.join("other.md"), "a").unwrap();
        fs::write(d.join("note.md"), "a").unwrap();
        fs::write(d.join("n[1].md"), "a").unwrap();
        fs::write(d.join("n1.md"), "a").unwrap();
        sh(&d, &["add", "."]);
        sh(&d, &["commit", "-qm", "init"]);
        d
    }

    #[test]
    fn save_conflicts_and_clean_commits() {
        let d = repo("save");
        fs::write(d.join("other.md"), "staged").unwrap();
        sh(&d, &["add", "other.md"]);
        fs::write(d.join("n1.md"), "owner").unwrap();

        let v = vault(&d);
        let a = Access::full();
        let s = v.save(&a, "Projects/plan.md", "# Plan\nv1", None, "").unwrap();
        assert!(s.commit.is_some(), "{:?}", s.commit_error);
        assert_eq!(
            err(v.save(&a, "Projects/plan.md", "x", None, "")),
            NoteError::Conflict { current: Some(s.rev.clone()) }
        );
        let s2 = v.save(&a, "Projects/plan.md", "# Plan\nv2", Some(&s.rev), "edit plan").unwrap();
        assert_eq!(s2.commit_error, None);
        assert!(matches!(err(v.save(&a, "Projects/plan.md", "v3", Some(&s.rev), "")), NoteError::Conflict { .. }));
        assert_eq!(sh(&d, &["log", "-1", "--format=%an %s"]).trim(), "notes edit plan");

        // A wildcard name commits only itself; the owner's staged and unstaged work stays put.
        let w = v.read(&a, "n[1].md").unwrap();
        let s3 = v.save(&a, "n[1].md", "wild", Some(&w.rev), "").unwrap();
        assert_eq!(s3.commit, Some(sh(&d, &["rev-parse", "HEAD"]).trim().to_string()));
        assert_eq!(sh(&d, &["show", "--name-only", "--format=", "HEAD"]).trim(), "n[1].md");
        assert_eq!(sh(&d, &["show", "HEAD:n[1].md"]), "wild");
        assert_eq!(sh(&d, &["show", "HEAD:n1.md"]), "a");
        assert_eq!(sh(&d, &["status", "--porcelain"]), " M n1.md\nM  other.md\n");
        assert_eq!(sh(&d, &["show", ":other.md"]), "staged");

        let plain = tmp("plain");
        let s4 = vault(&plain).save(&a, "n.md", "x", None, "").unwrap();
        assert!(s4.commit.is_none() && s4.commit_error.is_some());
    }

    #[test]
    fn save_keeps_local_edits_uncommitted() {
        let d = repo("held");
        let v = vault(&d);
        let a = Access::full();
        let head = sh(&d, &["rev-parse", "HEAD"]);
        let held = |path: &str, body: &str| {
            let r = v.read(&a, path).unwrap();
            let s = v.save(&a, path, body, Some(&r.rev), "").unwrap();
            assert!(s.commit.is_none(), "{path}");
            assert!(s.commit_error.unwrap().contains("left uncommitted"), "{path}");
            assert_eq!(fs::read_to_string(d.join(path)).unwrap(), body);
        };

        fs::write(d.join("note.md"), "owner").unwrap();
        held("note.md", "agent");
        assert_eq!(sh(&d, &["status", "--porcelain", "--", "note.md"]), " M note.md\n");

        fs::write(d.join("other.md"), "owner staged").unwrap();
        sh(&d, &["add", "other.md"]);
        held("other.md", "agent");
        assert_eq!(sh(&d, &["show", ":other.md"]), "owner staged");

        fs::write(d.join("new.md"), "untracked").unwrap();
        held("new.md", "agent");
        assert_eq!(sh(&d, &["ls-files", "--", "new.md"]), "");
        assert_eq!(sh(&d, &["rev-parse", "HEAD"]), head);

        // An absent ignored note is held; a ':'-prefixed name is not read as pathspec magic.
        fs::write(d.join(".git/info/exclude"), "ig*\n").unwrap();
        let s = v.save(&a, "igx.md", "x", None, "").unwrap();
        assert_eq!(s.commit_error.as_deref(), Some(HELD_IGNORED));
        let s = v.save(&a, ":igx.md", "x", None, "").unwrap();
        assert!(s.commit.is_some(), "{:?}", s.commit_error);

        assert!(matches!(err(v.save(&a, "-n.md", "x", None, "")), NoteError::Invalid(_)));
        fs::hard_link(d.join("n1.md"), d.join("hard.md")).unwrap();
        assert!(matches!(err(v.save(&a, "hard.md", "x", None, "")), NoteError::Denied(_)));
    }

    #[test]
    fn escapes_and_protected_paths() {
        let d = tmp("esc");
        let outside = tmp("esc-out");
        fs::write(outside.join("leak.md"), "leak").unwrap();
        fs::create_dir_all(d.join("Cyber")).unwrap();
        fs::write(d.join("Cyber/ops.md"), "secret ops").unwrap();
        fs::write(d.join("github-token.md"), "tok").unwrap();
        fs::write(d.join(".hidden.md"), "hidden").unwrap();
        fs::write(d.join("ok.md"), "fine leak").unwrap();
        std::os::unix::fs::symlink(&outside, d.join("linkdir")).unwrap();
        std::os::unix::fs::symlink(outside.join("leak.md"), d.join("link.md")).unwrap();
        let v = vault(&d);
        let a = Access::full();
        for p in [
            "../esc-out/leak.md",
            "/etc/passwd.md",
            "a/../../x.md",
            ".git/config.md",
            ".hidden.md",
            "ok.txt",
            "",
            "a//b.md",
        ] {
            assert!(matches!(err(v.read(&a, p)), NoteError::Invalid(_)), "{p}");
        }
        for p in ["linkdir/leak.md", "link.md", "Cyber/ops.md", "cyber/x.md", "github-token.md"] {
            assert!(matches!(err(v.read(&a, p)), NoteError::Denied(_)), "{p}");
            assert!(matches!(err(v.save(&a, p, "x", None, "")), NoteError::Denied(_)), "{p}");
        }
        let paths: Vec<_> = v.search(&a, "leak", 10).into_iter().map(|h| h.path).collect();
        assert_eq!(paths, ["ok.md"]);
        assert_eq!(v.list(&a, "", 100).len(), 1);
        assert!(v.search(&a, "ops", 10).is_empty());

        let mut c = Config::new(&d);
        c.deny_dirs.clear();
        assert_eq!(Vault::open(c).unwrap().read(&a, "Cyber/ops.md").unwrap().content, "secret ops");
    }

    #[test]
    fn search_ranking_ukrainian_and_redaction() {
        let d = tmp("search");
        fs::create_dir_all(d.join("Мережа")).unwrap();
        fs::write(
            d.join("Мережа/київ.md"),
            "# Київ роутер\nНалаштування VLAN для пам’яті.\npassword: hunter2hunter2\n",
        )
        .unwrap();
        fs::write(d.join("misc.md"), "# Misc\nзгадка про Київ у тексті\nkey ghp_abcdefghijklmnopqrstuvwxyz0123 end")
            .unwrap();
        for i in 0..2000 {
            fs::write(d.join(format!("n{i}.md")), format!("# Note {i}\nfiller text about servers and backups {i}\n"))
                .unwrap();
        }
        let v = vault(&d);
        let a = Access::full();
        let t = std::time::Instant::now();
        let cold = v.search(&a, "київ", 10);
        let cold_t = t.elapsed();
        let t = std::time::Instant::now();
        let hits = v.search(&a, "КИЇВ", 10);
        eprintln!("search 2002 notes: cold {cold_t:?}, warm {:?}", t.elapsed());
        assert_eq!(cold.len(), 2);
        assert_eq!(hits[0].path, "Мережа/київ.md");
        assert_eq!(hits[0].title, "Київ роутер");
        assert_eq!(v.search(&a, "пам'яті vlan", 10)[0].path, "Мережа/київ.md");
        assert!(v.search(&a, "hunter2hunter2", 10).is_empty());
        assert!(v.search(&a, "ghp_abc", 10).is_empty());
        assert!(!hits.iter().any(|h| h.snippet.contains("hunter2")));
        assert_eq!(v.search(&a, "servers", 500).len(), 50);
        assert!(v.search(&a, "servers 7", 3).len() == 3);

        let n = v.read(&a, "Мережа/київ.md").unwrap();
        assert!(n.redacted && n.content.contains("password: [redacted]") && !n.content.contains("hunter2"));
        assert!(matches!(err(v.save(&a, "Мережа/київ.md", &n.content, Some(&n.rev), "")), NoteError::Denied(_)));

        for kept in ["max tokens: 4096", "tokens = 128_000", "tokenizer: bpe", "secretary: Ann"] {
            assert_eq!(redact(kept), kept);
        }
        for masked in ["passwords: hunter2", "api_token: 4096", "token=abc", "Пароль: 1234"] {
            assert!(redact(masked).ends_with(REDACTED), "{masked}");
        }

        let mut c = Config::new(&d);
        c.max_open_bytes = 10;
        let n = Vault::open(c).unwrap().read(&a, "Мережа/київ.md").unwrap();
        assert!(n.truncated && n.content.len() <= 10);
    }

    #[test]
    fn wiki_links_and_scoped_access() {
        let d = tmp("links");
        fs::create_dir_all(d.join("Projects")).unwrap();
        fs::write(d.join("Projects/Router.md"), "# Router\nsee [[Index]] and [[Missing|x]]").unwrap();
        fs::write(d.join("Index.md"), "[[Router#setup|the router]] [[Projects/Router]]").unwrap();
        let v = vault(&d);
        let l = v.links(&Access::full(), "Projects/Router.md").unwrap();
        assert_eq!(l.outgoing[0].path.as_deref(), Some("Index.md"));
        assert_eq!(l.outgoing[1].path, None);
        assert_eq!(l.backlinks, ["Index.md"]);
        let l = v.links(&Access::full(), "Index.md").unwrap();
        assert_eq!(l.outgoing.len(), 2);
        assert!(l.outgoing.iter().all(|o| o.path.as_deref() == Some("Projects/Router.md")));

        let scoped = Access { read: vec!["Projects".into()], write: vec![] };
        assert!(matches!(err(v.read(&scoped, "Index.md")), NoteError::Denied(_)));
        assert!(matches!(err(v.save(&scoped, "Projects/n.md", "x", None, "")), NoteError::Denied(_)));
        assert!(v.search(&scoped, "router", 10).iter().all(|h| h.path.starts_with("Projects/")));
        let l = v.links(&scoped, "Projects/Router.md").unwrap();
        assert_eq!(l.outgoing[0].path, None);
        assert!(l.backlinks.is_empty());
        assert!(!Access { read: vec!["Proj".into()], write: vec![] }.can_read("Projects/Router.md"));
    }

    fn put(dir: &Path, path: &str, text: &str) {
        let f = dir.join(path);
        fs::create_dir_all(f.parent().unwrap()).unwrap();
        fs::write(f, text).unwrap();
    }

    fn paths(f: &Found) -> Vec<&str> {
        f.hits.iter().map(|h| h.path.as_str()).collect()
    }

    #[test]
    fn find_ranks_ids_headings_and_snippets() {
        let d = tmp("find");
        put(
            &d,
            "Runbooks/ZFS scrub.md",
            "# ZFS scrub\n\n## Schedule\nMonthly scrub of the tank pool.\n```sh\n# zfs scrub tank\n```\n",
        );
        put(&d, "Notes/misc.md", "# Misc\n\nInstall zfsutils first.\n");
        put(&d, "Notes/other.md", "# Other\n\nlazfs only.\n");
        put(&d, "Hosts/CT729.md", "# CT729 demo-ci\n\nNotes.\n\n## Limits\nCT729 can use 10 GiB.\n");
        put(&d, "Hosts/CT7290.md", "# CT7290 archive\n\nOld.\n");
        put(&d, "Ops/keys.md", "# Keys\n\nvault unlock: password: hunter2hunter2\n");
        let long = format!("# Київ\n\n{}роутер VLAN {}\n", "слово ".repeat(80), "кінець ".repeat(80));
        put(&d, "Мережа/київ.md", &long);
        let v = vault(&d);
        let a = Access::read_only();

        // Short words must start a word; IDs match whole words only.
        assert_eq!(paths(&v.find(&a, "ZFS", 10)), ["Runbooks/ZFS scrub.md", "Notes/misc.md"]);
        assert_eq!(paths(&v.find(&a, "ct729", 10)), ["Hosts/CT729.md"]);
        assert_eq!(paths(&v.find(&a, "CT7290", 10)), ["Hosts/CT7290.md"]);
        assert!(v.find(&a, "ct72", 10).hits.is_empty());

        // The best line wins, its section skips fenced comments, and the cursor opens it.
        let f = v.find(&a, "zfs tank", 10);
        let h = &f.hits[0];
        assert_eq!((h.path.as_str(), h.line, h.section.as_deref()), ("Runbooks/ZFS scrub.md", 6, Some("Schedule")));
        assert_eq!(h.snippets.len(), 1);
        assert_eq!(h.snippets[0].text, "# zfs scrub tank");
        assert!(v.read(&a, &h.path).unwrap().content[h.cursor.unwrap()..].starts_with("# zfs scrub tank"));
        assert_eq!(f.hits[1].missing, ["tank"]);

        // Stop words and single characters drop; a note lacking more than half the terms drops.
        let f = v.find(&a, "how do I scrub the pool", 10);
        assert_eq!((paths(&f), f.hits[0].missing.len()), (vec!["Runbooks/ZFS scrub.md"], 0));
        assert!(v.find(&a, "scrub quasar nebula", 10).hits.is_empty());

        // Title-only hits lead with the first line of text; snippets come from redacted text.
        assert_eq!(v.find(&a, "keys", 10).hits[0].snippets[0].text, "vault unlock: password: [redacted]");
        assert!(v.find(&a, "hunter2hunter2", 10).hits.is_empty());

        // Long lines give a window around the match; cursors are byte offsets into `read`.
        let h = v.find(&a, "vlan", 10).hits.remove(0);
        let s = &h.snippets[0].text;
        assert!(s.starts_with('…') && s.ends_with('…') && s.contains("роутер VLAN"), "{s}");
        assert!(s.chars().count() <= SNIPPET_CHARS + 2);
        assert!(v.read(&a, &h.path).unwrap().content[h.cursor.unwrap()..].starts_with("слово"));
    }

    #[test]
    fn find_enforces_read_rules_and_tracks_changes() {
        let d = tmp("find-scope");
        let outside = tmp("find-scope-out");
        put(&outside, "leak.md", "# Leak\nnebula\n");
        put(&d, "Shared/ok.md", "# Ok\nnebula ok\n");
        put(&d, "Private/p.md", "# P\nnebula private\n");
        put(&d, "Shared/secrets/s.md", "nebula\n");
        put(&d, "Shared/nebula-password.md", "nebula\n");
        put(&d, "Shared/.hidden.md", "nebula\n");
        put(&d, "Shared/-dash.md", "nebula\n");
        std::os::unix::fs::symlink(&outside, d.join("Shared/linkdir")).unwrap();
        std::os::unix::fs::symlink(outside.join("leak.md"), d.join("Shared/link.md")).unwrap();
        fs::hard_link(outside.join("leak.md"), d.join("Shared/hard.md")).unwrap();
        let mut c = Config::new(&d);
        c.git = false;
        c.rescan_after = Duration::from_secs(3600);
        let v = Vault::open(c).unwrap();
        let shared = Access { read: vec!["Shared".into()], write: vec!["Shared".into()] };
        assert_eq!(paths(&v.find(&shared, "nebula", 50)), ["Shared/ok.md"]);
        assert_eq!(paths(&v.find(&Access::read_only(), "nebula", 50)), ["Private/p.md", "Shared/ok.md"]);
        // Hard-linked notes leave the index for every reader, as `read` refuses them.
        assert!(v.search(&Access::read_only(), "leak", 10).is_empty());

        // Outside writes wait for the next rescan; saves show at once.
        put(&d, "Shared/new.md", "# New\nnebula new\n");
        assert_eq!(paths(&v.find(&shared, "nebula", 50)), ["Shared/ok.md"]);
        v.save(&shared, "Shared/saved.md", "# Saved\nnebula saved\n", None, "").unwrap();
        assert_eq!(paths(&v.find(&shared, "nebula", 50)), ["Shared/new.md", "Shared/ok.md", "Shared/saved.md"]);

        // Deleted notes and notes swapped for symlinks drop before any rescan.
        fs::remove_file(d.join("Shared/ok.md")).unwrap();
        fs::remove_file(d.join("Shared/new.md")).unwrap();
        std::os::unix::fs::symlink(outside.join("leak.md"), d.join("Shared/new.md")).unwrap();
        let f = v.find(&shared, "nebula", 50);
        assert_eq!(paths(&f), ["Shared/saved.md"]);
        assert!(f.age_ms < 3_600_000);
    }

    const QUERIES: &[&str] =
        &["ct729 backup", "zfs scrub", "hvx2 memory pressure", "nginx proxy cert", "how do I restore a guest", "vm721"];

    /// `n` notes of `lines` lines each, spread over 20 folders.
    fn synthetic(dir: &Path, n: usize, lines: usize) {
        const WORDS: &[&str] = &[
            "backup", "restore", "proxy", "nginx", "cert", "memory", "pressure", "scrub", "pool", "guest", "gpu",
            "build", "cache", "lock", "deploy", "timer",
        ];
        for i in 0..n {
            let mut s = format!("# Note {i} HVX{} CT{}\n\n## Services\n", i % 4, 700 + i % 300);
            for l in 0..lines {
                let words: Vec<&str> = (0..10).map(|k| WORDS[(i * 7 + l * 3 + k) % WORDS.len()]).collect();
                s.push_str(&format!("{} vm{} zfs line {l}\n", words.join(" "), 700 + (i + l) % 50));
            }
            put(dir, &format!("area{}/note-{i}.md", i % 20), &s);
        }
    }

    #[test]
    fn find_stays_fast_on_a_large_vault() {
        let d = tmp("find-perf");
        synthetic(&d, 2000, 8);
        let v = vault(&d);
        let a = Access::read_only();
        let t = Instant::now();
        assert!(!v.find(&a, "ct729 backup", 10).hits.is_empty());
        let cold = t.elapsed();
        let t = Instant::now();
        for q in QUERIES {
            v.find(&a, q, 10);
        }
        let warm = t.elapsed() / QUERIES.len() as u32;
        eprintln!("find over 2000 notes: cold {cold:?}, warm {warm:?} per query");
        assert!(warm < Duration::from_millis(250), "warm find took {warm:?}");
    }

    /// Benchmark for independent runs:
    /// `cargo test --release --lib notes::tests::find_bench -- --ignored --nocapture`.
    /// `SUPERLAB_BENCH_NOTES` sets the vault size (default 5000 notes of about 2 KB).
    #[test]
    #[ignore]
    fn find_bench() {
        let n = std::env::var("SUPERLAB_BENCH_NOTES").ok().and_then(|v| v.parse().ok()).unwrap_or(5000);
        let d = tmp("find-bench");
        synthetic(&d, n, 30);
        let a = Access::read_only();
        let pct = |mut v: Vec<Duration>| {
            v.sort();
            (v[v.len() / 2], v[v.len() * 95 / 100])
        };
        let run = |v: &Vault, rounds: usize| -> Vec<Duration> {
            (0..rounds)
                .map(|i| {
                    let t = Instant::now();
                    v.find(&a, QUERIES[i % QUERIES.len()], 10);
                    t.elapsed()
                })
                .collect()
        };
        let cached = vault(&d);
        let t = Instant::now();
        cached.find(&a, QUERIES[0], 10);
        let cold = t.elapsed();
        let warm = pct(run(&cached, 300));
        let mut c = Config::new(&d);
        c.git = false;
        c.rescan_after = Duration::ZERO;
        let rescan = Vault::open(c).unwrap();
        rescan.find(&a, QUERIES[0], 10);
        let walked = pct(run(&rescan, 100));
        let edits: Vec<Duration> = (0..50)
            .map(|i| {
                put(&d, &format!("area0/note-{}.md", i * 20), &format!("# Edited {i}\nct729 backup edit {i}\n"));
                let t = Instant::now();
                rescan.find(&a, "ct729 backup", 10);
                t.elapsed()
            })
            .collect();
        let edited = pct(edits);
        eprintln!(
            "find_bench {n} notes: cold {cold:?}; warm p50 {:?} p95 {:?}; with rescan p50 {:?} p95 {:?}; \
             after one edit p50 {:?} p95 {:?}",
            warm.0, warm.1, walked.0, walked.1, edited.0, edited.1
        );
        let _ = fs::remove_dir_all(&d);
    }
}
