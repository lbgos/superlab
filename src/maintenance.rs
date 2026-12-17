//! Maintenance backend: "Update all" (apt) and safe cache cleaning.
//!
//! Both flows share one shape:
//! 1. build a read-only [`Sealed`] preview (pure, safe for UI and CLI),
//! 2. record an approval bound to the preview id with [`Store::approve`],
//! 3. apply it inside a [`Worker`], which holds the exclusive maintenance lock.
//!
//! The preview id is a SHA-256 over its full content, so an edited preview has
//! no approval. Apply re-checks expiry, policy, host and the live system state
//! and rejects any drift before acting. Each approval is consumed once.

use anyhow::{Context, Result, anyhow, bail, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::ffi::{CStr, CString, OsStr};
use std::fs;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const CLEAN_KIND: &str = "cache-clean";
pub const UPDATE_KIND: &str = "package-update";
const MAX_WALK_DEPTH: usize = 64;
const MOVING: &str = "moving";
const QUARANTINED: &str = "quarantined";
const RESTORED: &str = "restored";
const PURGED: &str = "purged";

pub fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

// ---------------------------------------------------------------------------
// Sealed previews

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sealed<T> {
    pub id: String,
    pub kind: String,
    pub created_at: u64,
    pub expires_at: u64,
    pub body: T,
}

impl<T: Serialize> Sealed<T> {
    fn seal(kind: &str, body: T, now: u64, ttl_secs: u64) -> Result<Self> {
        let expires_at = now.saturating_add(ttl_secs);
        let id = plan_hash(kind, now, expires_at, &body)?;
        Ok(Self { id, kind: kind.to_owned(), created_at: now, expires_at, body })
    }

    fn check(&self, kind: &str, now: u64) -> Result<()> {
        ensure!(self.kind == kind, "expected a {kind} plan, got {}", self.kind);
        let hash = plan_hash(&self.kind, self.created_at, self.expires_at, &self.body)?;
        ensure!(hash == self.id, "plan content does not match its id");
        ensure!(now >= self.created_at && now < self.expires_at, "plan {} has expired", self.id);
        Ok(())
    }
}

fn plan_hash<T: Serialize>(kind: &str, created_at: u64, expires_at: u64, body: &T) -> Result<String> {
    hash_json(&(kind, created_at, expires_at, body))
}

fn hash_json<T: Serialize>(value: &T) -> Result<String> {
    let digest = Sha256::digest(serde_json::to_vec(value)?);
    Ok(digest.iter().map(|b| format!("{b:02x}")).collect())
}

// ---------------------------------------------------------------------------
// State store and worker

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS approvals (
  plan_id TEXT PRIMARY KEY,
  kind TEXT NOT NULL,
  actor TEXT NOT NULL,
  approved_at INTEGER NOT NULL,
  consumed_at INTEGER
);
CREATE TABLE IF NOT EXISTS quarantine (
  id INTEGER PRIMARY KEY,
  plan_id TEXT NOT NULL,
  root TEXT NOT NULL,
  rel_path TEXT NOT NULL,
  qname TEXT NOT NULL UNIQUE,
  size INTEGER NOT NULL,
  moved_at INTEGER NOT NULL,
  state TEXT NOT NULL,
  quarantine_dev INTEGER NOT NULL,
  quarantine_ino INTEGER NOT NULL,
  stamp TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS runs (
  id INTEGER PRIMARY KEY,
  plan_id TEXT NOT NULL,
  kind TEXT NOT NULL,
  finished_at INTEGER NOT NULL,
  report TEXT NOT NULL
);";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuarantineEntry {
    pub id: i64,
    pub plan_id: String,
    pub root: PathBuf,
    pub rel_path: PathBuf,
    pub qname: String,
    pub size: u64,
    pub moved_at: u64,
    pub state: String,
    pub quarantine_dev: u64,
    pub quarantine_ino: u64,
    /// File identity in the quarantine. While `moving`, the pre-move identity.
    pub stamp: FileStamp,
}

/// Approvals, quarantine index and run log. Safe to open from the UI.
pub struct Store {
    conn: Connection,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open(path).with_context(|| format!("open {}", path.display()))?;
        conn.busy_timeout(Duration::from_secs(5))?;
        conn.execute_batch(SCHEMA)?;
        Ok(Self { conn })
    }

    pub fn approve<T: Serialize>(&self, plan: &Sealed<T>, actor: &str, now: u64) -> Result<()> {
        plan.check(&plan.kind, now)?;
        ensure!(!actor.trim().is_empty(), "approval needs an actor");
        self.conn
            .execute(
                "INSERT INTO approvals (plan_id, kind, actor, approved_at) VALUES (?1, ?2, ?3, ?4)",
                params![plan.id, plan.kind, actor, now as i64],
            )
            .with_context(|| format!("plan {} is already approved", plan.id))?;
        Ok(())
    }

    fn ensure_approved(&self, plan_id: &str) -> Result<()> {
        let consumed: Option<Option<i64>> = self
            .conn
            .query_row("SELECT consumed_at FROM approvals WHERE plan_id = ?1", [plan_id], |r| r.get(0))
            .optional()?;
        match consumed {
            None => bail!("plan {plan_id} is not approved"),
            Some(Some(_)) => bail!("plan {plan_id} was already applied; replay rejected"),
            Some(None) => Ok(()),
        }
    }

    fn consume(&self, plan_id: &str, now: u64) -> Result<()> {
        let n = self.conn.execute(
            "UPDATE approvals SET consumed_at = ?2 WHERE plan_id = ?1 AND consumed_at IS NULL",
            params![plan_id, now as i64],
        )?;
        if n != 1 {
            self.ensure_approved(plan_id)?;
            bail!("plan {plan_id} could not be consumed");
        }
        Ok(())
    }

    fn record_run<R: Serialize>(&self, plan_id: &str, kind: &str, now: u64, report: &R) -> Result<()> {
        self.conn.execute(
            "INSERT INTO runs (plan_id, kind, finished_at, report) VALUES (?1, ?2, ?3, ?4)",
            params![plan_id, kind, now as i64, serde_json::to_string(report)?],
        )?;
        Ok(())
    }

    pub fn quarantine_entries(&self) -> Result<Vec<QuarantineEntry>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, plan_id, root, rel_path, qname, size, moved_at, state, quarantine_dev, quarantine_ino, stamp
             FROM quarantine ORDER BY id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(QuarantineEntry {
                id: r.get(0)?,
                plan_id: r.get(1)?,
                root: PathBuf::from(r.get::<_, String>(2)?),
                rel_path: PathBuf::from(r.get::<_, String>(3)?),
                qname: r.get(4)?,
                size: r.get::<_, i64>(5)? as u64,
                moved_at: r.get::<_, i64>(6)? as u64,
                state: r.get(7)?,
                quarantine_dev: r.get::<_, i64>(8)? as u64,
                quarantine_ino: r.get::<_, i64>(9)? as u64,
                stamp: serde_json::from_str(&r.get::<_, String>(10)?).map_err(|e| {
                    rusqlite::Error::FromSqlConversionFailure(10, rusqlite::types::Type::Text, e.into())
                })?,
            })
        })?;
        let entries = rows.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(entries)
    }

    /// Records the intent before the move, so no file reaches the quarantine unindexed.
    fn insert_moving(
        &self,
        plan_id: &str,
        root: &Path,
        c: &CleanCandidate,
        quarantine: &DirId,
        qname: &str,
        now: u64,
    ) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO quarantine (plan_id, root, rel_path, qname, size, moved_at, state, quarantine_dev, quarantine_ino, stamp)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                plan_id,
                utf8(root)?,
                utf8(&c.rel_path)?,
                qname,
                c.size as i64,
                now as i64,
                MOVING,
                quarantine.dev as i64,
                quarantine.ino as i64,
                serde_json::to_string(&c.stamp())?
            ],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    fn set_quarantined(&self, id: i64, stamp: &FileStamp) -> Result<()> {
        let n = self.conn.execute(
            "UPDATE quarantine SET state = ?2, stamp = ?3 WHERE id = ?1 AND state = ?4",
            params![id, QUARANTINED, serde_json::to_string(stamp)?, MOVING],
        )?;
        ensure!(n == 1, "quarantine entry {id} is not moving");
        Ok(())
    }

    fn set_state(&self, id: i64, from: &str, to: &str) -> Result<()> {
        let n = self
            .conn
            .execute("UPDATE quarantine SET state = ?3 WHERE id = ?1 AND state = ?2", params![id, from, to])?;
        ensure!(n == 1, "quarantine entry {id} is not {from}");
        Ok(())
    }

    fn delete_entry(&self, id: i64) -> Result<()> {
        self.conn.execute("DELETE FROM quarantine WHERE id = ?1 AND state = ?2", params![id, MOVING])?;
        Ok(())
    }
}

/// The only context that changes the system. Holds an exclusive, non-blocking
/// lock on `<state_dir>/maintenance.lock`, so maintenance runs are serialized.
pub struct Worker {
    store: Store,
    _lock: fs::File,
}

impl Worker {
    pub fn acquire(state_dir: &Path) -> Result<Self> {
        fs::create_dir_all(state_dir)?;
        let lock =
            fs::OpenOptions::new().create(true).truncate(false).write(true).open(state_dir.join("maintenance.lock"))?;
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            bail!("another maintenance run is active");
        }
        let store = Store::open(&state_dir.join("maintenance.db"))?;
        Ok(Self { store, _lock: lock })
    }

    pub fn store(&self) -> &Store {
        &self.store
    }
}

// ---------------------------------------------------------------------------
// Cache cleaning

/// An explicitly opted-in cache directory. Regular files whose mtime is at
/// least `max_age_secs` old are candidates.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheRoot {
    pub path: PathBuf,
    pub max_age_secs: u64,
}

/// Opt-in automation: clean when at least `min_reclaim_bytes` are stale, and
/// purge quarantined files older than `purge_after_secs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoClean {
    pub min_reclaim_bytes: u64,
    pub purge_after_secs: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanPolicy {
    pub roots: Vec<CacheRoot>,
    pub quarantine_dir: PathBuf,
    pub ttl_secs: u64,
    pub auto: Option<AutoClean>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirId {
    pub path: PathBuf,
    pub dev: u64,
    pub ino: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanCandidate {
    pub root: usize,
    pub rel_path: PathBuf,
    pub size: u64,
    pub mtime: i64,
    pub mtime_nsec: i64,
    /// ctime cannot be set from userspace, so a recreated file with a reused
    /// inode and restored mtime still differs here.
    pub ctime: i64,
    pub ctime_nsec: i64,
    pub dev: u64,
    pub ino: u64,
}

impl CleanCandidate {
    fn stamp(&self) -> FileStamp {
        FileStamp {
            dev: self.dev,
            ino: self.ino,
            size: self.size,
            mtime: self.mtime,
            mtime_nsec: self.mtime_nsec,
            ctime: self.ctime,
            ctime_nsec: self.ctime_nsec,
        }
    }
}

/// Identity of a regular file: inode, size and nanosecond mtime and ctime.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileStamp {
    pub dev: u64,
    pub ino: u64,
    pub size: u64,
    pub mtime: i64,
    pub mtime_nsec: i64,
    pub ctime: i64,
    pub ctime_nsec: i64,
}

impl FileStamp {
    fn of(st: &libc::stat) -> Option<Self> {
        is_regular(st).then_some(Self {
            dev: st.st_dev,
            ino: st.st_ino,
            size: st.st_size as u64,
            mtime: st.st_mtime,
            mtime_nsec: st.st_mtime_nsec,
            ctime: st.st_ctime,
            ctime_nsec: st.st_ctime_nsec,
        })
    }

    /// Same file, ignoring ctime, which a rename updates.
    fn same_moved(&self, other: &Self) -> bool {
        Self { ctime: 0, ctime_nsec: 0, ..*self } == Self { ctime: 0, ctime_nsec: 0, ..*other }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanBody {
    pub policy_hash: String,
    pub roots: Vec<DirId>,
    pub quarantine: DirId,
    pub candidates: Vec<CleanCandidate>,
    pub total_bytes: u64,
}

pub type CleanPreview = Sealed<CleanBody>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanItem {
    pub root: usize,
    pub rel_path: PathBuf,
    pub size: u64,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanReport {
    pub plan_id: String,
    pub moved_bytes: u64,
    pub items: Vec<CleanItem>,
}

impl CleanReport {
    pub fn failed(&self) -> usize {
        self.items.iter().filter(|i| i.error.is_some()).count()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoCleanReport {
    pub purged_bytes: u64,
    pub applied: Option<CleanReport>,
}

/// Validates roots and quarantine, returning their identities.
/// Paths must be absolute, canonical (no symlinks), at least two levels deep,
/// non-overlapping and on the quarantine's filesystem. The quarantine must be
/// owned by the current user and not group/world writable.
pub fn validate_clean_policy(policy: &CleanPolicy) -> Result<(Vec<DirId>, DirId)> {
    ensure!(!policy.roots.is_empty(), "no cache roots opted in");
    let quarantine = dir_id(&policy.quarantine_dir)?;
    let meta = fs::symlink_metadata(&quarantine.path)?;
    ensure!(
        meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o022 == 0,
        "quarantine {} must be owned by this user and not group/world writable",
        quarantine.path.display()
    );
    let mut roots: Vec<DirId> = Vec::new();
    for root in &policy.roots {
        let id = dir_id(&root.path)?;
        ensure!(!overlaps(&id.path, &quarantine.path), "cache root {} overlaps the quarantine", id.path.display());
        ensure!(
            id.dev == quarantine.dev,
            "cache root {} is on another filesystem than the quarantine",
            id.path.display()
        );
        ensure!(
            roots.iter().all(|r| !overlaps(&r.path, &id.path)),
            "cache root {} overlaps another root",
            id.path.display()
        );
        roots.push(id);
    }
    Ok((roots, quarantine))
}

fn overlaps(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

fn dir_id(path: &Path) -> Result<DirId> {
    ensure!(path.is_absolute(), "{} must be absolute", path.display());
    ensure!(path.components().count() >= 3, "{} is too close to the filesystem root", path.display());
    let canonical = fs::canonicalize(path).with_context(|| format!("resolve {}", path.display()))?;
    ensure!(canonical == path, "{} must be canonical and contain no symlinks", path.display());
    let meta = fs::symlink_metadata(path)?;
    ensure!(meta.is_dir(), "{} is not a directory", path.display());
    utf8(path)?;
    Ok(DirId { path: canonical, dev: meta.dev(), ino: meta.ino() })
}

/// Read-only scan of the opted-in roots. Symlinks, special files, other
/// filesystems and non-UTF-8 names are never candidates or descended into.
pub fn preview_clean(policy: &CleanPolicy, now: u64) -> Result<CleanPreview> {
    let (roots, quarantine) = validate_clean_policy(policy)?;
    let mut candidates = Vec::new();
    for (index, (root, id)) in policy.roots.iter().zip(&roots).enumerate() {
        let cutoff = (now as i64).saturating_sub(root.max_age_secs as i64);
        let scan = Scan { root: index, dev: id.dev, cutoff };
        fs::read_dir(&id.path).with_context(|| format!("read {}", id.path.display()))?;
        scan.walk(&id.path, Path::new(""), 0, &mut candidates);
    }
    candidates.sort_by(|a, b| (a.root, &a.rel_path).cmp(&(b.root, &b.rel_path)));
    let total_bytes = candidates.iter().map(|c| c.size).sum();
    let body = CleanBody { policy_hash: hash_json(policy)?, roots, quarantine, candidates, total_bytes };
    Sealed::seal(CLEAN_KIND, body, now, policy.ttl_secs)
}

struct Scan {
    root: usize,
    dev: u64,
    cutoff: i64,
}

impl Scan {
    fn walk(&self, dir: &Path, rel: &Path, depth: usize, out: &mut Vec<CleanCandidate>) {
        let Ok(entries) = fs::read_dir(dir) else { return };
        for entry in entries.flatten() {
            let name = entry.file_name();
            if name.to_str().is_none() {
                continue;
            }
            // DirEntry::metadata does not follow symlinks.
            let Ok(meta) = entry.metadata() else { continue };
            if meta.dev() != self.dev {
                continue;
            }
            let child = rel.join(&name);
            if meta.is_dir() && depth + 1 < MAX_WALK_DEPTH {
                self.walk(&entry.path(), &child, depth + 1, out);
            } else if meta.is_file() && meta.mtime() <= self.cutoff {
                out.push(CleanCandidate {
                    root: self.root,
                    rel_path: child,
                    size: meta.size(),
                    mtime: meta.mtime(),
                    mtime_nsec: meta.mtime_nsec(),
                    ctime: meta.ctime(),
                    ctime_nsec: meta.ctime_nsec(),
                    dev: meta.dev(),
                    ino: meta.ino(),
                });
            }
        }
    }
}

impl Worker {
    /// Moves an approved preview's files into the quarantine. Every candidate
    /// is re-verified first; any drift rejects the whole plan untouched.
    /// Per-file failures after that are reported, never hidden.
    pub fn apply_clean(&mut self, plan: &CleanPreview, policy: &CleanPolicy, now: u64) -> Result<CleanReport> {
        plan.check(CLEAN_KIND, now)?;
        ensure!(hash_json(policy)? == plan.body.policy_hash, "cleanup policy changed since preview");
        let (roots, quarantine) = validate_clean_policy(policy)?;
        ensure!(roots == plan.body.roots, "cache roots changed since preview");
        ensure!(quarantine == plan.body.quarantine, "quarantine changed since preview");
        self.store.ensure_approved(&plan.id)?;

        let qfd = open_verified_dir(&quarantine)?;
        let root_fds = roots.iter().map(open_verified_dir).collect::<Result<Vec<_>>>()?;
        for c in &plan.body.candidates {
            let root = root_fds.get(c.root).ok_or_else(|| anyhow!("candidate root out of range"))?;
            locate(root, c).with_context(|| format!("drift at {}", c.rel_path.display()))?;
        }
        self.store.consume(&plan.id, now)?;

        let mut report = CleanReport { plan_id: plan.id.clone(), moved_bytes: 0, items: Vec::new() };
        for (i, c) in plan.body.candidates.iter().enumerate() {
            let qname = format!("{}-{i}", &plan.id[..16]);
            let root = (&root_fds[c.root], roots[c.root].path.as_path());
            let result = self.quarantine_one(root, (&qfd, &quarantine), c, &plan.id, &qname, now);
            if result.is_ok() {
                report.moved_bytes += c.size;
            }
            report.items.push(CleanItem {
                root: c.root,
                rel_path: c.rel_path.clone(),
                size: c.size,
                error: result.err().map(|e| format!("{e:#}")),
            });
        }
        self.store.record_run(&plan.id, CLEAN_KIND, now, &report)?;
        Ok(report)
    }

    fn quarantine_one(
        &self,
        (root_fd, root): (&OwnedFd, &Path),
        (qfd, quarantine): (&OwnedFd, &DirId),
        c: &CleanCandidate,
        plan_id: &str,
        qname: &str,
        now: u64,
    ) -> Result<()> {
        let qname_c = CString::new(qname)?;
        let id = self.store.insert_moving(plan_id, root, c, quarantine, qname, now)?;
        // Last check right before the move; the row is dropped if nothing moved.
        let moved = locate(root_fd, c).and_then(|(parent, leaf)| rename_noreplace(&parent, &leaf, qfd, &qname_c));
        if let Err(e) = moved {
            self.store.delete_entry(id)?;
            return Err(e);
        }
        // A crash or failure from here leaves a `moving` row that restore accepts.
        let stamp = FileStamp::of(&stat_at(qfd, &qname_c)?).filter(|s| s.same_moved(&c.stamp()));
        let stamp = stamp.ok_or_else(|| anyhow!("{qname} changed while moving"))?;
        self.store.set_quarantined(id, &stamp)
    }

    /// Moves a quarantined file back. Refuses to overwrite, needs the original
    /// parent directory to still exist inside a current root, and only moves
    /// the exact file recorded in the quarantine the entry was moved into.
    /// Also recovers entries left `moving` by an interrupted clean.
    pub fn restore(&mut self, policy: &CleanPolicy, entry_id: i64) -> Result<()> {
        let entry = self
            .store
            .quarantine_entries()?
            .into_iter()
            .find(|e| e.id == entry_id)
            .ok_or_else(|| anyhow!("no quarantine entry {entry_id}"))?;
        ensure!(entry.state == QUARANTINED || entry.state == MOVING, "entry {entry_id} is {}", entry.state);
        let (roots, quarantine) = validate_clean_policy(policy)?;
        let root = roots
            .iter()
            .find(|r| r.path == entry.root)
            .ok_or_else(|| anyhow!("{} is no longer an opted-in root", entry.root.display()))?;
        let qfd = open_entry_quarantine(&quarantine, &entry)?;
        let (parent, leaf) = open_parent(&open_verified_dir(root)?, &entry.rel_path)?;
        let qname = verify_quarantined(&qfd, &entry)?;
        rename_noreplace(&qfd, &qname, &parent, &leaf)
            .with_context(|| format!("restore {}", entry.rel_path.display()))?;
        self.store.set_state(entry.id, &entry.state, RESTORED)
    }

    /// Deletes quarantined files moved at least `older_than_secs` ago.
    /// Only the exact recorded file in the entry's own quarantine is deleted;
    /// any mismatch stops the purge. Entries still `moving` are never purged.
    pub fn purge_quarantine(&mut self, policy: &CleanPolicy, older_than_secs: u64, now: u64) -> Result<u64> {
        let (_, quarantine) = validate_clean_policy(policy)?;
        let cutoff = now.saturating_sub(older_than_secs);
        let mut freed = 0;
        for e in self.store.quarantine_entries()? {
            if e.state != QUARANTINED || e.moved_at > cutoff {
                continue;
            }
            let qfd = open_entry_quarantine(&quarantine, &e)?;
            let name = CString::new(e.qname.as_str())?;
            let gone = matches!(
                stat_at(&qfd, &name).map_err(|e| e.downcast::<io::Error>().map(|e| e.kind())),
                Err(Ok(io::ErrorKind::NotFound))
            );
            if !gone {
                verify_quarantined(&qfd, &e)?;
                if unsafe { libc::unlinkat(qfd.as_raw_fd(), name.as_ptr(), 0) } != 0 {
                    return Err(io::Error::last_os_error()).with_context(|| format!("purge {}", e.qname));
                }
                freed += e.size;
            }
            self.store.set_state(e.id, QUARANTINED, PURGED)?;
        }
        Ok(freed)
    }

    /// Threshold automation. Does nothing unless `policy.auto` is set.
    pub fn auto_clean(&mut self, policy: &CleanPolicy, now: u64) -> Result<Option<AutoCleanReport>> {
        let Some(auto) = &policy.auto else { return Ok(None) };
        let purged_bytes = self.purge_quarantine(policy, auto.purge_after_secs, now)?;
        let plan = preview_clean(policy, now)?;
        let applied = if !plan.body.candidates.is_empty() && plan.body.total_bytes >= auto.min_reclaim_bytes {
            self.store.approve(&plan, "auto", now)?;
            Some(self.apply_clean(&plan, policy, now)?)
        } else {
            None
        };
        Ok(Some(AutoCleanReport { purged_bytes, applied }))
    }
}

fn locate(root: &OwnedFd, c: &CleanCandidate) -> Result<(OwnedFd, CString)> {
    let (parent, leaf) = open_parent(root, &c.rel_path)?;
    let st = stat_at(&parent, &leaf)?;
    ensure!(FileStamp::of(&st) == Some(c.stamp()), "{} changed since preview", c.rel_path.display());
    Ok((parent, leaf))
}

/// Opens the policy's quarantine only if it is the directory the entry was moved into.
fn open_entry_quarantine(quarantine: &DirId, e: &QuarantineEntry) -> Result<OwnedFd> {
    ensure!(
        (quarantine.dev, quarantine.ino) == (e.quarantine_dev, e.quarantine_ino),
        "quarantine {} is not the directory entry {} was moved into",
        quarantine.path.display(),
        e.id
    );
    open_verified_dir(quarantine)
}

/// Checks the quarantined file is the one recorded for the entry.
fn verify_quarantined(qfd: &OwnedFd, e: &QuarantineEntry) -> Result<CString> {
    let name = CString::new(e.qname.as_str())?;
    let stamp = FileStamp::of(&stat_at(qfd, &name)?);
    let same = match e.state.as_str() {
        MOVING => stamp.is_some_and(|s| s.same_moved(&e.stamp)),
        _ => stamp == Some(e.stamp),
    };
    ensure!(same, "quarantined {} is not the file moved there", e.qname);
    Ok(name)
}

// ---------------------------------------------------------------------------
// Symlink-safe filesystem primitives (openat with O_NOFOLLOW on every step)

fn utf8(path: &Path) -> Result<&str> {
    path.to_str().ok_or_else(|| anyhow!("{} is not valid UTF-8", path.display()))
}

fn cstr(name: &OsStr) -> Result<CString> {
    Ok(CString::new(name.as_bytes())?)
}

fn openat_dir(dir: RawFd, name: &CStr) -> Result<OwnedFd> {
    let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    let fd = unsafe { libc::openat(dir, name.as_ptr(), flags) };
    if fd < 0 {
        return Err(io::Error::last_os_error()).with_context(|| format!("open directory {name:?}"));
    }
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn open_verified_dir(id: &DirId) -> Result<OwnedFd> {
    let mut fd = openat_dir(libc::AT_FDCWD, &CString::new("/")?)?;
    for comp in id.path.components() {
        match comp {
            Component::RootDir => {}
            Component::Normal(name) => fd = openat_dir(fd.as_raw_fd(), &cstr(name)?)?,
            _ => bail!("unexpected component in {}", id.path.display()),
        }
    }
    let st = fstat(&fd)?;
    ensure!(st.st_dev as u64 == id.dev && st.st_ino as u64 == id.ino, "{} was replaced", id.path.display());
    Ok(fd)
}

fn open_parent(root: &OwnedFd, rel: &Path) -> Result<(OwnedFd, CString)> {
    let mut names = Vec::new();
    for comp in rel.components() {
        match comp {
            Component::Normal(name) => names.push(name),
            _ => bail!("invalid relative path {}", rel.display()),
        }
    }
    let leaf = names.pop().ok_or_else(|| anyhow!("empty relative path"))?;
    let mut dir = root.try_clone()?;
    for name in names {
        dir = openat_dir(dir.as_raw_fd(), &cstr(name)?)?;
    }
    Ok((dir, cstr(leaf)?))
}

fn stat_at(dir: &OwnedFd, name: &CStr) -> Result<libc::stat> {
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstatat(dir.as_raw_fd(), name.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) } != 0 {
        return Err(io::Error::last_os_error()).with_context(|| format!("stat {name:?}"));
    }
    Ok(st)
}

fn fstat(fd: &OwnedFd) -> Result<libc::stat> {
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(fd.as_raw_fd(), &mut st) } != 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(st)
}

fn is_regular(st: &libc::stat) -> bool {
    st.st_mode & libc::S_IFMT == libc::S_IFREG
}

fn rename_noreplace(from_dir: &OwnedFd, from: &CStr, to_dir: &OwnedFd, to: &CStr) -> Result<()> {
    let r = unsafe {
        libc::renameat2(from_dir.as_raw_fd(), from.as_ptr(), to_dir.as_raw_fd(), to.as_ptr(), libc::RENAME_NOREPLACE)
    };
    if r != 0 {
        return Err(io::Error::last_os_error()).with_context(|| format!("move {from:?} to {to:?}"));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Package updates

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdatePolicy {
    /// Hosts that never receive automated updates (short names, any case).
    pub protected_hosts: Vec<String>,
    /// A verified rollback point must be at most this old.
    pub max_rollback_age_secs: u64,
    pub ttl_secs: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PkgAction {
    pub name: String,
    pub arch: String,
    pub from: String,
    pub to: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateBody {
    pub host: String,
    pub backend: String,
    pub policy_hash: String,
    pub actions: Vec<PkgAction>,
}

pub type UpdatePreview = Sealed<UpdateBody>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CmdOutput {
    pub success: bool,
    pub log: String,
}

/// A package manager restricted to in-place upgrades of installed packages.
pub trait PackageBackend {
    fn name(&self) -> &str;
    /// Simulated upgrade output in `apt-get --simulate` format.
    fn simulate_upgrade(&self) -> Result<String>;
    /// Installs exactly these versions; must never remove packages.
    fn install_exact(&self, actions: &[PkgAction]) -> Result<CmdOutput>;
    fn installed_version(&self, name: &str, arch: &str) -> Result<Option<String>>;
    /// Problems left after an update; empty means healthy.
    fn health(&self) -> Result<Vec<String>>;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RollbackPoint {
    pub id: String,
    pub created_at: u64,
    pub verified: bool,
}

/// Host-side safety: where to roll back to, and service health afterwards.
pub trait HostGuard {
    fn rollback_point(&self, host: &str) -> Result<Option<RollbackPoint>>;
    fn health(&self, _host: &str) -> Result<Vec<String>> {
        Ok(Vec::new())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PkgState {
    Updated,
    Unchanged,
    Unexpected(Option<String>),
    Unknown(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PkgResult {
    pub action: PkgAction,
    pub state: PkgState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Outcome {
    Complete,
    Partial,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateReport {
    pub plan_id: String,
    pub host: String,
    pub rollback_point: String,
    pub outcome: Outcome,
    pub install_ok: bool,
    pub install_log: String,
    pub packages: Vec<PkgResult>,
    pub health: Vec<String>,
}

pub fn local_hostname() -> Result<String> {
    let mut buf = [0u8; 256];
    if unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) } != 0 {
        return Err(io::Error::last_os_error().into());
    }
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    Ok(String::from_utf8_lossy(&buf[..end]).into_owned())
}

fn ensure_unprotected(host: &str, policy: &UpdatePolicy) -> Result<()> {
    let short = |h: &str| h.split('.').next().unwrap_or(h).to_ascii_lowercase();
    ensure!(!host.trim().is_empty(), "unknown host");
    ensure!(
        !policy.protected_hosts.iter().any(|p| short(p) == short(host)),
        "{host} is a protected host; automated updates are blocked"
    );
    Ok(())
}

pub fn preview_updates(
    backend: &dyn PackageBackend,
    host: &str,
    policy: &UpdatePolicy,
    now: u64,
) -> Result<UpdatePreview> {
    ensure_unprotected(host, policy)?;
    let actions = parse_apt_simulation(&backend.simulate_upgrade()?)?;
    let body = UpdateBody {
        host: host.to_owned(),
        backend: backend.name().to_owned(),
        policy_hash: hash_json(policy)?,
        actions,
    };
    Sealed::seal(UPDATE_KIND, body, now, policy.ttl_secs)
}

/// Parses `apt-get --simulate upgrade`. Removals and new installs are errors.
pub fn parse_apt_simulation(output: &str) -> Result<Vec<PkgAction>> {
    let mut actions = Vec::new();
    for line in output.lines().map(str::trim_end) {
        if let Some(rest) = line.strip_prefix("Inst ") {
            actions.push(parse_inst(rest).with_context(|| format!("rejected apt line: {line}"))?);
        } else if line.starts_with("Remv ") || line.starts_with("Purg ") {
            bail!("upgrade would remove a package: {line}");
        }
    }
    actions.sort_by(|a, b| (&a.name, &a.arch).cmp(&(&b.name, &b.arch)));
    Ok(actions)
}

// "<name>[:arch] [<old>] (<new> <origins> [<arch>])"
fn parse_inst(rest: &str) -> Result<PkgAction> {
    let (name, rest) = rest.split_once(' ').ok_or_else(|| anyhow!("missing version"))?;
    let name = name.split_once(':').map_or(name, |(n, _)| n);
    let rest = rest.strip_prefix('[').ok_or_else(|| anyhow!("new package installs are not allowed"))?;
    let (from, rest) = rest.split_once("] (").ok_or_else(|| anyhow!("missing candidate version"))?;
    let (inner, _) = rest.split_once(')').ok_or_else(|| anyhow!("unterminated candidate"))?;
    let (to, _) = inner.split_once(' ').ok_or_else(|| anyhow!("missing origin"))?;
    let arch =
        inner.rsplit_once('[').and_then(|(_, a)| a.strip_suffix(']')).ok_or_else(|| anyhow!("missing architecture"))?;
    ensure!(valid_pkg_name(name) && valid_pkg_name(arch), "invalid package name or architecture");
    ensure!(valid_version(from) && valid_version(to), "invalid version");
    Ok(PkgAction { name: name.into(), arch: arch.into(), from: from.into(), to: to.into() })
}

fn valid_pkg_name(s: &str) -> bool {
    s.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && s.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "+-.".contains(c))
}

fn valid_version(s: &str) -> bool {
    s.starts_with(|c: char| c.is_ascii_alphanumeric())
        && s.chars().all(|c| c.is_ascii_alphanumeric() || ".+~:-".contains(c))
}

impl Worker {
    /// Applies an approved update preview on this host. Blocks protected hosts,
    /// missing/unverified/stale rollback points and any drift in the available
    /// upgrades. Reports each package's final state.
    pub fn apply_updates(
        &mut self,
        plan: &UpdatePreview,
        policy: &UpdatePolicy,
        backend: &dyn PackageBackend,
        guard: &dyn HostGuard,
        host: &str,
        now: u64,
    ) -> Result<UpdateReport> {
        plan.check(UPDATE_KIND, now)?;
        ensure!(plan.body.host == host, "plan is for {}, not {host}", plan.body.host);
        ensure!(plan.body.backend == backend.name(), "plan is for backend {}", plan.body.backend);
        ensure!(plan.body.policy_hash == hash_json(policy)?, "update policy changed since preview");
        ensure_unprotected(host, policy)?;
        let point = guard.rollback_point(host)?.ok_or_else(|| anyhow!("no rollback point for {host}"))?;
        ensure!(point.verified, "rollback point {} is not verified", point.id);
        ensure!(
            point.created_at <= now && now - point.created_at <= policy.max_rollback_age_secs,
            "rollback point {} is too old",
            point.id
        );
        self.store.ensure_approved(&plan.id)?;
        let current = parse_apt_simulation(&backend.simulate_upgrade()?)?;
        ensure!(current == plan.body.actions, "drift: available upgrades changed since preview");
        self.store.consume(&plan.id, now)?;

        let install = if plan.body.actions.is_empty() {
            CmdOutput { success: true, log: String::new() }
        } else {
            backend
                .install_exact(&plan.body.actions)
                .unwrap_or_else(|e| CmdOutput { success: false, log: format!("{e:#}") })
        };
        let packages: Vec<PkgResult> = plan
            .body
            .actions
            .iter()
            .map(|a| {
                let state = match backend.installed_version(&a.name, &a.arch) {
                    Ok(Some(v)) if v == a.to => PkgState::Updated,
                    Ok(Some(v)) if v == a.from => PkgState::Unchanged,
                    Ok(v) => PkgState::Unexpected(v),
                    Err(e) => PkgState::Unknown(format!("{e:#}")),
                };
                PkgResult { action: a.clone(), state }
            })
            .collect();
        let mut health = backend.health().unwrap_or_else(|e| vec![format!("package health check failed: {e:#}")]);
        health.extend(guard.health(host).unwrap_or_else(|e| vec![format!("host health check failed: {e:#}")]));

        let updated = packages.iter().filter(|p| p.state == PkgState::Updated).count();
        let outcome = if install.success && updated == packages.len() && health.is_empty() {
            Outcome::Complete
        } else if updated == 0 && !packages.is_empty() {
            Outcome::Failed
        } else {
            Outcome::Partial
        };
        let report = UpdateReport {
            plan_id: plan.id.clone(),
            host: host.to_owned(),
            rollback_point: point.id,
            outcome,
            install_ok: install.success,
            install_log: install.log,
            packages,
            health,
        };
        self.store.record_run(&plan.id, UPDATE_KIND, now, &report)?;
        Ok(report)
    }
}

/// Real apt backend. Only invoked from a [`Worker`] for installs.
pub struct Apt;

impl Apt {
    fn command(program: &str) -> Command {
        let mut cmd = Command::new(program);
        cmd.env("LC_ALL", "C").env("DEBIAN_FRONTEND", "noninteractive").env("APT_LISTCHANGES_FRONTEND", "none");
        cmd
    }

    fn target(name: &str, arch: &str) -> String {
        if arch == "all" { name.to_owned() } else { format!("{name}:{arch}") }
    }
}

impl PackageBackend for Apt {
    fn name(&self) -> &str {
        "apt"
    }

    fn simulate_upgrade(&self) -> Result<String> {
        let out = Self::command("apt-get").args(["--simulate", "--quiet", "upgrade"]).output()?;
        ensure!(out.status.success(), "apt-get --simulate failed: {}", String::from_utf8_lossy(&out.stderr).trim());
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    fn install_exact(&self, actions: &[PkgAction]) -> Result<CmdOutput> {
        let mut cmd = Self::command("apt-get");
        cmd.args([
            "install",
            "--yes",
            "--quiet",
            "--only-upgrade",
            "--no-remove",
            "--no-install-recommends",
            "-o",
            "Dpkg::Options::=--force-confdef",
            "-o",
            "Dpkg::Options::=--force-confold",
        ]);
        for a in actions {
            ensure!(valid_pkg_name(&a.name) && valid_pkg_name(&a.arch) && valid_version(&a.to), "invalid action {a:?}");
            cmd.arg(format!("{}={}", Self::target(&a.name, &a.arch), a.to));
        }
        let out = cmd.output()?;
        let log = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        Ok(CmdOutput { success: out.status.success(), log })
    }

    fn installed_version(&self, name: &str, arch: &str) -> Result<Option<String>> {
        let target = Self::target(name, arch);
        let out = Self::command("dpkg-query").args(["-W", "-f=${Version}", target.as_str()]).output()?;
        let version = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        Ok((out.status.success() && !version.is_empty()).then_some(version))
    }

    fn health(&self) -> Result<Vec<String>> {
        let mut problems = Vec::new();
        let audit = Self::command("dpkg").arg("--audit").output()?;
        let audit_text = String::from_utf8_lossy(&audit.stdout).trim().to_owned();
        if !audit_text.is_empty() {
            problems.push(format!("dpkg --audit: {audit_text}"));
        }
        let check = Self::command("apt-get").args(["check", "--quiet"]).output()?;
        if !check.status.success() {
            problems.push(format!("apt-get check: {}", String::from_utf8_lossy(&check.stderr).trim()));
        }
        Ok(problems)
    }
}

// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::os::unix::fs::{PermissionsExt, symlink};

    const DAY: u64 = 86_400;

    struct Fixture {
        dir: PathBuf,
    }

    impl Fixture {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("superlab-maint-{}-{tag}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            for sub in ["cache/a", "outside", "quarantine", "state"] {
                fs::create_dir_all(dir.join(sub)).unwrap();
            }
            fs::set_permissions(dir.join("quarantine"), fs::Permissions::from_mode(0o700)).unwrap();
            Self { dir: fs::canonicalize(&dir).unwrap() }
        }

        fn path(&self, rel: &str) -> PathBuf {
            self.dir.join(rel)
        }

        fn file(&self, rel: &str, bytes: usize, age_secs: u64) {
            let path = self.path(rel);
            fs::write(&path, vec![7u8; bytes]).unwrap();
            let time = SystemTime::now() - Duration::from_secs(age_secs);
            fs::File::options().write(true).open(&path).unwrap().set_modified(time).unwrap();
        }

        fn policy(&self) -> CleanPolicy {
            CleanPolicy {
                roots: vec![CacheRoot { path: self.path("cache"), max_age_secs: DAY }],
                quarantine_dir: self.path("quarantine"),
                ttl_secs: 600,
                auto: None,
            }
        }

        fn worker(&self) -> Worker {
            Worker::acquire(&self.path("state")).unwrap()
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    fn rels(plan: &CleanPreview) -> Vec<String> {
        plan.body.candidates.iter().map(|c| c.rel_path.to_str().unwrap().to_owned()).collect()
    }

    #[test]
    fn preview_lists_only_stale_regular_files() {
        let fx = Fixture::new("preview");
        fx.file("cache/a/old.bin", 100, 2 * DAY);
        fx.file("cache/a/new.bin", 50, 0);
        fx.file("outside/secret", 10, 2 * DAY);
        symlink(fx.path("outside/secret"), fx.path("cache/link")).unwrap();
        symlink(fx.path("outside"), fx.path("cache/dirlink")).unwrap();

        let plan = preview_clean(&fx.policy(), unix_now()).unwrap();
        assert_eq!(rels(&plan), ["a/old.bin"]);
        assert_eq!(plan.body.total_bytes, 100);
    }

    #[test]
    fn apply_quarantines_restores_and_rejects_replay() {
        let fx = Fixture::new("apply");
        fx.file("cache/a/old.bin", 100, 2 * DAY);
        let policy = fx.policy();
        let mut worker = fx.worker();
        let now = unix_now();
        let plan = preview_clean(&policy, now).unwrap();

        assert!(worker.apply_clean(&plan, &policy, now).unwrap_err().to_string().contains("not approved"));
        worker.store().approve(&plan, "tester", now).unwrap();
        let report = worker.apply_clean(&plan, &policy, now).unwrap();
        assert_eq!((report.moved_bytes, report.failed()), (100, 0));
        assert!(!fx.path("cache/a/old.bin").exists());

        let err = worker.apply_clean(&plan, &policy, now).unwrap_err();
        assert!(err.to_string().contains("replay"), "{err:#}");

        let entry = worker.store().quarantine_entries().unwrap().remove(0);
        worker.restore(&policy, entry.id).unwrap();
        assert_eq!(fs::read(fx.path("cache/a/old.bin")).unwrap().len(), 100);
        assert!(worker.restore(&policy, entry.id).is_err());
    }

    #[test]
    fn drift_tamper_and_expiry_are_rejected() {
        let fx = Fixture::new("drift");
        fx.file("cache/a/old.bin", 100, 2 * DAY);
        let policy = fx.policy();
        let mut worker = fx.worker();
        let now = unix_now();
        let plan = preview_clean(&policy, now).unwrap();
        worker.store().approve(&plan, "tester", now).unwrap();

        let mut tampered = plan.clone();
        tampered.body.candidates[0].rel_path = PathBuf::from("../outside/secret");
        assert!(worker.apply_clean(&tampered, &policy, now).is_err());
        assert!(worker.apply_clean(&plan, &policy, plan.expires_at).is_err());

        let mut other = policy.clone();
        other.ttl_secs = 601;
        assert!(worker.apply_clean(&plan, &other, now).is_err());

        fx.file("cache/a/old.bin", 101, 2 * DAY);
        let err = worker.apply_clean(&plan, &policy, now).unwrap_err();
        assert!(format!("{err:#}").contains("drift"), "{err:#}");
        assert!(fx.path("cache/a/old.bin").exists());
    }

    #[test]
    fn recreated_file_with_same_inode_size_and_mtime_is_drift() {
        let fx = Fixture::new("recreate");
        fx.file("cache/a/old.bin", 100, 2 * DAY);
        let policy = fx.policy();
        let mut worker = fx.worker();
        let now = unix_now();
        let plan = preview_clean(&policy, now).unwrap();
        worker.store().approve(&plan, "tester", now).unwrap();

        // Rewrite in place (same dev and inode), same size, mtime restored to the nanosecond.
        let path = fx.path("cache/a/old.bin");
        let mtime = fs::metadata(&path).unwrap().modified().unwrap();
        std::thread::sleep(Duration::from_millis(20));
        fs::write(&path, vec![9u8; 100]).unwrap();
        fs::File::options().write(true).open(&path).unwrap().set_modified(mtime).unwrap();
        let c = &plan.body.candidates[0];
        let meta = fs::metadata(&path).unwrap();
        assert_eq!((meta.ino(), meta.size(), meta.mtime(), meta.mtime_nsec()), (c.ino, c.size, c.mtime, c.mtime_nsec));

        let err = worker.apply_clean(&plan, &policy, now).unwrap_err();
        assert!(format!("{err:#}").contains("drift"), "{err:#}");
        assert_eq!(fs::read(&path).unwrap(), vec![9u8; 100]);
    }

    #[test]
    fn swapped_quarantine_or_file_blocks_apply_restore_and_purge() {
        let fx = Fixture::new("qswap");
        fx.file("cache/a/old.bin", 100, 2 * DAY);
        fx.file("cache/a/two.bin", 10, 2 * DAY);
        let policy = fx.policy();
        let mut worker = fx.worker();
        let now = unix_now();
        let swap = |dir: &str| {
            fs::rename(fx.path("quarantine"), fx.path(dir)).unwrap();
            fs::create_dir(fx.path("quarantine")).unwrap();
            fs::set_permissions(fx.path("quarantine"), fs::Permissions::from_mode(0o700)).unwrap();
        };

        let stale = preview_clean(&policy, now).unwrap();
        worker.store().approve(&stale, "tester", now).unwrap();
        swap("q-before");
        let err = worker.apply_clean(&stale, &policy, now).unwrap_err();
        assert!(err.to_string().contains("quarantine changed"), "{err:#}");
        assert!(fx.path("cache/a/old.bin").exists());

        let plan = preview_clean(&policy, now + 1).unwrap();
        worker.store().approve(&plan, "tester", now + 1).unwrap();
        assert_eq!(worker.apply_clean(&plan, &policy, now + 1).unwrap().failed(), 0);
        let entries = worker.store().quarantine_entries().unwrap();
        assert!(entries.iter().all(|e| e.state == QUARANTINED));

        // A different file under the recorded name is neither restored nor purged.
        let q0 = fx.path("quarantine").join(&entries[0].qname);
        fs::remove_file(&q0).unwrap();
        fs::write(&q0, vec![1u8; 100]).unwrap();
        assert!(worker.restore(&policy, entries[0].id).is_err());
        assert!(!fx.path("cache/a/old.bin").exists());

        // A replacement quarantine holding look-alike files is refused.
        swap("q-after");
        for e in &entries {
            fs::write(fx.path("quarantine").join(&e.qname), vec![2u8; e.size as usize]).unwrap();
        }
        assert!(worker.restore(&policy, entries[1].id).is_err());
        assert!(worker.purge_quarantine(&policy, 0, now + 2).is_err());
        assert!(entries.iter().all(|e| fx.path("quarantine").join(&e.qname).exists()));
        assert!(fx.path("q-after").join(&entries[1].qname).exists());
        assert!(worker.store().quarantine_entries().unwrap().iter().all(|e| e.state == QUARANTINED));
    }

    #[test]
    fn swapped_directory_symlink_cannot_escape_root() {
        let fx = Fixture::new("escape");
        fs::create_dir_all(fx.path("cache/sub")).unwrap();
        fx.file("cache/sub/old.bin", 10, 2 * DAY);
        let policy = fx.policy();
        let mut worker = fx.worker();
        let now = unix_now();
        let plan = preview_clean(&policy, now).unwrap();
        worker.store().approve(&plan, "tester", now).unwrap();

        fs::rename(fx.path("cache/sub"), fx.path("outside/sub")).unwrap();
        symlink(fx.path("outside/sub"), fx.path("cache/sub")).unwrap();
        assert!(worker.apply_clean(&plan, &policy, now).is_err());
        assert!(fx.path("outside/sub/old.bin").exists());
    }

    #[test]
    fn policy_and_lock_guards() {
        let fx = Fixture::new("guards");
        let _worker = fx.worker();
        assert!(Worker::acquire(&fx.path("state")).is_err());

        let mut policy = fx.policy();
        symlink(fx.path("cache"), fx.path("cache-link")).unwrap();
        for bad in [fx.path("cache-link"), PathBuf::from("/"), PathBuf::from("/tmp"), fx.path("quarantine/x")] {
            policy.roots[0].path = bad;
            assert!(preview_clean(&policy, unix_now()).is_err());
        }
        policy = fx.policy();
        policy.quarantine_dir = fx.path("cache/a");
        assert!(preview_clean(&policy, unix_now()).is_err());
        policy = fx.policy();
        fs::set_permissions(fx.path("quarantine"), fs::Permissions::from_mode(0o777)).unwrap();
        assert!(preview_clean(&policy, unix_now()).is_err());
    }

    #[test]
    fn auto_clean_is_opt_in_and_thresholded() {
        let fx = Fixture::new("auto");
        fx.file("cache/a/old.bin", 100, 2 * DAY);
        let mut policy = fx.policy();
        let mut worker = fx.worker();
        let now = unix_now();
        assert_eq!(worker.auto_clean(&policy, now).unwrap(), None);

        policy.auto = Some(AutoClean { min_reclaim_bytes: 1_000, purge_after_secs: DAY });
        assert_eq!(worker.auto_clean(&policy, now).unwrap().unwrap().applied, None);
        assert!(fx.path("cache/a/old.bin").exists());

        policy.auto = Some(AutoClean { min_reclaim_bytes: 100, purge_after_secs: DAY });
        let report = worker.auto_clean(&policy, now).unwrap().unwrap();
        assert_eq!(report.applied.unwrap().moved_bytes, 100);

        assert_eq!(worker.purge_quarantine(&policy, DAY, now + DAY).unwrap(), 100);
        assert_eq!(fs::read_dir(fx.path("quarantine")).unwrap().count(), 0);
    }

    const SIM: &str = "NOTE: This is only a simulation!
Inst curl [7.88.1-10] (7.88.1-10+deb12u5 Debian-Security:12/stable-security [amd64])
Inst tzdata [2024a-0+deb12u1] (2025b-0+deb12u1 Debian:12.11/stable [all])
Conf curl (7.88.1-10+deb12u5 Debian-Security:12/stable-security [amd64])
";

    #[test]
    fn apt_simulation_parsing() {
        let actions = parse_apt_simulation(SIM).unwrap();
        assert_eq!(
            actions[0],
            PkgAction {
                name: "curl".into(),
                arch: "amd64".into(),
                from: "7.88.1-10".into(),
                to: "7.88.1-10+deb12u5".into()
            }
        );
        assert_eq!(actions[1].arch, "all");
        assert!(parse_apt_simulation("Remv foo [1.0]").is_err());
        assert!(parse_apt_simulation("Inst newpkg (1.0 Debian:12 [amd64])").is_err());
        assert!(parse_apt_simulation("Inst x;rm [1] (2 o [amd64])").is_err());
    }

    struct FakeApt {
        sim: RefCell<String>,
        installed: RefCell<HashMap<String, String>>,
        broken: Vec<&'static str>,
    }

    impl FakeApt {
        fn new(broken: Vec<&'static str>) -> Self {
            let installed = [("curl", "7.88.1-10"), ("tzdata", "2024a-0+deb12u1")]
                .into_iter()
                .map(|(n, v)| (n.to_owned(), v.to_owned()))
                .collect();
            Self { sim: RefCell::new(SIM.into()), installed: RefCell::new(installed), broken }
        }
    }

    impl PackageBackend for FakeApt {
        fn name(&self) -> &str {
            "apt"
        }
        fn simulate_upgrade(&self) -> Result<String> {
            Ok(self.sim.borrow().clone())
        }
        fn install_exact(&self, actions: &[PkgAction]) -> Result<CmdOutput> {
            for a in actions.iter().filter(|a| !self.broken.contains(&a.name.as_str())) {
                self.installed.borrow_mut().insert(a.name.clone(), a.to.clone());
            }
            Ok(CmdOutput { success: self.broken.is_empty(), log: String::new() })
        }
        fn installed_version(&self, name: &str, _arch: &str) -> Result<Option<String>> {
            Ok(self.installed.borrow().get(name).cloned())
        }
        fn health(&self) -> Result<Vec<String>> {
            Ok(Vec::new())
        }
    }

    struct Guard(Option<RollbackPoint>);

    impl HostGuard for Guard {
        fn rollback_point(&self, _host: &str) -> Result<Option<RollbackPoint>> {
            Ok(self.0.clone())
        }
    }

    fn update_policy() -> UpdatePolicy {
        UpdatePolicy { protected_hosts: vec!["Router".into()], max_rollback_age_secs: 3_600, ttl_secs: 600 }
    }

    fn point(now: u64, age: u64, verified: bool) -> Guard {
        Guard(Some(RollbackPoint { id: "snap-1".into(), created_at: now - age, verified }))
    }

    #[test]
    fn updates_apply_exact_plan_with_safeguards() {
        let fx = Fixture::new("update");
        let mut worker = fx.worker();
        let policy = update_policy();
        let apt = FakeApt::new(vec![]);
        let now = unix_now();

        assert!(preview_updates(&apt, "router.lan", &policy, now).is_err());
        let plan = preview_updates(&apt, "app1", &policy, now).unwrap();
        assert_eq!(plan.body.actions.len(), 2);
        worker.store().approve(&plan, "tester", now).unwrap();

        for guard in [Guard(None), point(now, 60, false), point(now, 7_200, true)] {
            assert!(worker.apply_updates(&plan, &policy, &apt, &guard, "app1", now).is_err());
        }
        assert!(worker.apply_updates(&plan, &policy, &apt, &point(now, 60, true), "app2", now).is_err());

        let report = worker.apply_updates(&plan, &policy, &apt, &point(now, 60, true), "app1", now).unwrap();
        assert_eq!(report.outcome, Outcome::Complete);
        assert_eq!(apt.installed.borrow()["curl"], "7.88.1-10+deb12u5");
        assert!(worker.apply_updates(&plan, &policy, &apt, &point(now, 60, true), "app1", now).is_err());
    }

    #[test]
    fn update_drift_and_partial_failure() {
        let fx = Fixture::new("update-partial");
        let mut worker = fx.worker();
        let policy = update_policy();
        let now = unix_now();
        let guard = point(now, 60, true);

        let apt = FakeApt::new(vec![]);
        let plan = preview_updates(&apt, "app1", &policy, now).unwrap();
        worker.store().approve(&plan, "tester", now).unwrap();
        *apt.sim.borrow_mut() = SIM.replace("2025b", "2025c");
        let err = worker.apply_updates(&plan, &policy, &apt, &guard, "app1", now).unwrap_err();
        assert!(err.to_string().contains("drift"), "{err:#}");

        let apt = FakeApt::new(vec!["tzdata"]);
        let plan = preview_updates(&apt, "app1", &policy, now + 1).unwrap();
        worker.store().approve(&plan, "tester", now + 1).unwrap();
        let report = worker.apply_updates(&plan, &policy, &apt, &guard, "app1", now + 1).unwrap();
        assert_eq!(report.outcome, Outcome::Partial);
        assert!(!report.install_ok);
        let tz = report.packages.iter().find(|p| p.action.name == "tzdata").unwrap();
        assert_eq!(tz.state, PkgState::Unchanged);
    }
}
