//! Coherent backups of a notes vault (git bundle plus uncommitted overlay) and SQLite state
//! (`VACUUM INTO`), with checksum verification and restore into a fresh directory.
//! Sources are only read. Hold `notes::Vault::write_lock` around `create` for a coherent snapshot.

use anyhow::{Context, Result, anyhow, bail, ensure};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

pub struct Spec {
    pub notes: PathBuf,
    pub sqlite: Vec<PathBuf>,
    /// Parent directory; each backup becomes a new subdirectory.
    pub dest: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub version: u32,
    pub created: u64,
    pub head: Option<String>,
    /// Notes tree at backup time: path → sha256.
    pub notes: BTreeMap<String, String>,
    /// Changed paths that are not regular files in the working tree; restore removes them.
    pub deleted: Vec<String>,
    pub sqlite: Vec<String>,
    /// Every backup file except the manifest: path → sha256.
    pub files: BTreeMap<String, String>,
}

const BUNDLE: &str = "notes.bundle";
const OVERLAY: &str = "overlay";
const DB_DIR: &str = "sqlite";
const MANIFEST: &str = "manifest.json";
const MAX_MANIFEST: u64 = 64 << 20;

/// Opens a regular file without following a final symlink.
fn open_file(p: &Path) -> Result<fs::File> {
    let f = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(p)
        .with_context(|| format!("open {}", p.display()))?;
    ensure!(f.metadata()?.is_file(), "{} is not a regular file", p.display());
    Ok(f)
}

/// Streams `src` through sha256 and `sink` in fixed-size chunks.
fn stream(src: &Path, mut sink: impl FnMut(&[u8]) -> std::io::Result<()>) -> Result<String> {
    let mut f = open_file(src)?;
    let mut h = Sha256::new();
    let mut buf = vec![0; 64 << 10];
    loop {
        let n = f.read(&mut buf).with_context(|| format!("read {}", src.display()))?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
        sink(&buf[..n])?;
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

fn sha_file(p: &Path) -> Result<String> {
    stream(p, |_| Ok(()))
}

/// Copies `src` to `dst` as a private file, creating private parents, and returns its sha256.
fn copy_file(src: &Path, dst: &Path) -> Result<String> {
    if let Some(p) = dst.parent() {
        fs::DirBuilder::new().recursive(true).mode(0o700).create(p)?;
    }
    let mut out = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(dst)
        .with_context(|| format!("write {}", dst.display()))?;
    stream(src, |b| out.write_all(b))
}

fn git(dir: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let o = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "core.hooksPath=/dev/null"])
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .output()
        .context("run git")?;
    ensure!(o.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&o.stderr).trim());
    Ok(o.stdout)
}

fn is_git_root(dir: &Path) -> bool {
    git(dir, &["rev-parse", "--show-toplevel"])
        .ok()
        .and_then(|o| fs::canonicalize(String::from_utf8_lossy(&o).trim()).ok())
        .is_some_and(|top| fs::canonicalize(dir).is_ok_and(|d| d == top))
}

fn nul_paths(out: &[u8]) -> Result<Vec<String>> {
    out.split(|b| *b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8(s.to_vec()).map_err(|_| anyhow!("non-UTF-8 path {:?}", String::from_utf8_lossy(s))))
        .collect()
}

/// Collects regular files under `root/rel`. `skip_git` skips `.git` directories;
/// `strict` fails on links and special files instead of skipping them.
fn walk(root: &Path, rel: &str, skip_git: bool, strict: bool, out: &mut Vec<String>) -> Result<()> {
    for e in fs::read_dir(root.join(rel)).with_context(|| format!("read {}", root.join(rel).display()))? {
        let e = e?;
        let name = e.file_name().into_string().map_err(|n| anyhow!("non-UTF-8 path {n:?}"))?;
        let p = if rel.is_empty() { name.clone() } else { format!("{rel}/{name}") };
        let ft = e.file_type()?;
        if ft.is_dir() {
            if !(skip_git && name == ".git") {
                walk(root, &p, skip_git, strict, out)?;
            }
        } else if ft.is_file() {
            out.push(p);
        } else if strict {
            bail!("{p} is not a regular file or directory");
        }
    }
    Ok(())
}

/// Regular files that make up the notes tree (tracked + untracked, minus ignored).
fn tree_files(root: &Path, git_mode: bool) -> Result<Vec<String>> {
    let mut files = if git_mode {
        nul_paths(&git(root, &["ls-files", "-z", "--cached", "--others", "--exclude-standard"])?)?
    } else {
        let mut v = Vec::new();
        walk(root, "", true, false, &mut v)?;
        v
    };
    files.retain(|p| fs::symlink_metadata(root.join(p)).is_ok_and(|m| m.is_file()));
    files.sort();
    files.dedup();
    Ok(files)
}

fn hash_tree(root: &Path, files: &[String]) -> Result<BTreeMap<String, String>> {
    files.iter().map(|p| Ok((p.clone(), sha_file(&root.join(p))?))).collect()
}

fn sqlite_check(p: &Path) -> Result<()> {
    let path = p.to_str().context("non-UTF-8 path")?.replace('%', "%25").replace('?', "%3f").replace('#', "%23");
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let c = Connection::open_with_flags(format!("file:{path}?immutable=1"), flags)?;
    let r: String = c.query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
    ensure!(r == "ok", "sqlite integrity check failed for {}: {r}", p.display());
    Ok(())
}

/// Returns `res`, removing `dir` first when it failed.
fn cleanup_on_err<T>(res: Result<T>, dir: &Path) -> Result<T> {
    res.map_err(|e| match fs::remove_dir_all(dir) {
        Ok(()) => e,
        Err(r) => e.context(format!("cleanup of {} failed: {r}", dir.display())),
    })
}

/// Writes a new backup under `spec.dest` and returns its directory.
pub fn create(spec: &Spec) -> Result<PathBuf> {
    let notes = fs::canonicalize(&spec.notes).context("notes root")?;
    let mut probe = spec.dest.as_path();
    while !probe.exists() {
        probe = probe.parent().context("backup destination")?;
    }
    ensure!(!fs::canonicalize(probe)?.starts_with(&notes), "backup destination must be outside the notes root");
    fs::create_dir_all(&spec.dest)?;
    let dest = fs::canonicalize(&spec.dest)?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?;
    let name = format!("backup-{}-{:09}", now.as_secs(), now.subsec_nanos());
    let work = dest.join(format!(".{name}.partial"));
    fs::DirBuilder::new().mode(0o700).create(&work)?;
    cleanup_on_err(build(&notes, spec, &work, now.as_secs()), &work)?;
    let out = dest.join(&name);
    fs::rename(&work, &out)?;
    Ok(out)
}

fn build(notes: &Path, spec: &Spec, work: &Path, created: u64) -> Result<()> {
    let git_mode = is_git_root(notes);
    let head = if git_mode {
        git(notes, &["rev-parse", "-q", "--verify", "HEAD"])
            .ok()
            .map(|o| String::from_utf8_lossy(&o).trim().to_string())
    } else {
        None
    };
    let files = tree_files(notes, git_mode)?;
    let (overlay, deleted) = if head.is_some() {
        check_head_tree(notes)?;
        git(notes, &["bundle", "create", "-q", work.join(BUNDLE).to_str().context("path")?, "--all"])?;
        let status = git(notes, &["status", "--porcelain=v1", "-z", "--untracked-files=all", "--no-renames"])?;
        let changed: Vec<String> =
            nul_paths(&status)?.into_iter().filter_map(|e| e.get(3..).map(str::to_string)).collect();
        let deleted = changed.iter().filter(|p| files.binary_search(p).is_err()).cloned().collect();
        (changed.into_iter().filter(|p| files.binary_search(p).is_ok()).collect(), deleted)
    } else {
        (files.clone(), Vec::new())
    };
    // Hash overlay copies, not the live files, so the manifest matches what was captured.
    let mut tree = hash_tree(notes, &files)?;
    for p in overlay {
        let h = copy_file(&notes.join(&p), &work.join(OVERLAY).join(&p))?;
        tree.insert(p, h);
    }

    let mut dbs = Vec::new();
    for src in &spec.sqlite {
        let name = src.file_name().context("sqlite path")?.to_str().context("non-UTF-8 sqlite name")?.to_string();
        ensure!(!dbs.contains(&name), "duplicate sqlite file name {name}");
        let out = work.join(DB_DIR).join(&name);
        fs::DirBuilder::new().recursive(true).mode(0o700).create(work.join(DB_DIR))?;
        let c = Connection::open_with_flags(src, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)
            .with_context(|| format!("open {}", src.display()))?;
        c.busy_timeout(std::time::Duration::from_secs(10))?;
        c.execute("VACUUM INTO ?1", [out.to_str().context("path")?])?;
        drop(c);
        sqlite_check(&out)?;
        dbs.push(name);
    }

    let mut all = Vec::new();
    walk(work, "", false, true, &mut all)?;
    for p in &all {
        fs::set_permissions(work.join(p), fs::Permissions::from_mode(0o600))?;
    }
    let manifest =
        Manifest { version: 1, created, head, notes: tree, deleted, sqlite: dbs, files: hash_tree(work, &all)? };
    check_manifest(&manifest)?;
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(work.join(MANIFEST))?
        .write_all(&serde_json::to_vec_pretty(&manifest)?)?;
    Ok(())
}

/// Restore checks out HEAD and refuses links, so a HEAD holding a symlink or submodule
/// cannot restore. Fail here rather than write a backup that only fails later.
fn check_head_tree(notes: &Path) -> Result<()> {
    let out = git(notes, &["ls-tree", "-r", "-z", "--full-tree", "HEAD"])?;
    for entry in out.split(|b| *b == 0).filter(|e| !e.is_empty()) {
        let mode = entry.split(|b| *b == b' ').next().unwrap_or_default();
        if mode != b"100644" && mode != b"100755" {
            let path = entry.splitn(2, |b| *b == b'\t').nth(1).unwrap_or_default();
            bail!(
                "HEAD holds {:?}, which is not a regular file; restore cannot recreate it",
                String::from_utf8_lossy(path)
            );
        }
    }
    Ok(())
}

fn is_hex(s: &str, lens: &[usize]) -> bool {
    lens.contains(&s.len()) && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// One unambiguous path component.
fn component_ok(c: &str) -> bool {
    !c.is_empty() && c != "." && c != ".." && !c.chars().any(|ch| ch.is_control() || matches!(ch, '\\' | '\u{FFFD}'))
}

/// A relative notes path that cannot leave the tree or touch git metadata.
fn note_path_ok(p: &str) -> bool {
    p.split('/').all(|c| component_ok(c) && !c.eq_ignore_ascii_case(".git"))
}

/// Rejects any manifest whose paths, checksums or file set could steer a restore elsewhere.
fn check_manifest(m: &Manifest) -> Result<()> {
    ensure!(m.version == 1, "unsupported manifest version {}", m.version);
    ensure!(m.head.as_deref().is_none_or(|h| is_hex(h, &[40, 64])), "invalid head");
    for (p, h) in m.notes.iter().chain(&m.files) {
        ensure!(is_hex(h, &[64]), "invalid checksum for {p:?}");
    }
    for p in m.notes.keys().chain(&m.deleted) {
        ensure!(note_path_ok(p), "unsafe notes path {p:?}");
    }
    ensure!(m.head.is_some() || m.deleted.is_empty(), "deletions without a git bundle");
    ensure!(!m.deleted.iter().any(|p| m.notes.contains_key(p)), "path both present and deleted");
    for (i, db) in m.sqlite.iter().enumerate() {
        ensure!(component_ok(db) && !m.sqlite[..i].contains(db), "invalid sqlite name {db:?}");
        ensure!(m.files.contains_key(&format!("{DB_DIR}/{db}")), "sqlite file {db:?} missing");
    }
    ensure!(m.head.is_some() == m.files.contains_key(BUNDLE), "bundle presence differs from head");
    for (p, h) in &m.files {
        if let Some(n) = p.strip_prefix(&format!("{OVERLAY}/")) {
            ensure!(m.notes.get(n) == Some(h), "overlay file {n:?} differs from notes tree");
        } else if let Some(db) = p.strip_prefix(&format!("{DB_DIR}/")) {
            ensure!(m.sqlite.iter().any(|d| d == db), "unexpected sqlite file {db:?}");
        } else {
            ensure!(p == BUNDLE, "unexpected backup file {p:?}");
        }
    }
    Ok(())
}

/// Checks the manifest, every file against it and SQLite integrity. Read-only.
pub fn verify(backup: &Path) -> Result<Manifest> {
    let mut all = Vec::new();
    walk(backup, "", false, true, &mut all)?;
    let mut raw = Vec::new();
    open_file(&backup.join(MANIFEST))?.take(MAX_MANIFEST + 1).read_to_end(&mut raw)?;
    ensure!(raw.len() as u64 <= MAX_MANIFEST, "manifest too large");
    let m: Manifest = serde_json::from_slice(&raw).context("manifest")?;
    check_manifest(&m)?;
    all.retain(|p| p != MANIFEST);
    all.sort();
    ensure!(all.iter().eq(m.files.keys()), "backup file set differs from manifest");
    for (p, h) in &m.files {
        ensure!(&sha_file(&backup.join(p))? == h, "checksum mismatch: {p}");
    }
    for db in &m.sqlite {
        sqlite_check(&backup.join(DB_DIR).join(db))?;
    }
    Ok(m)
}

/// Restores into `target` (must not exist) as `target/notes` and `target/sqlite/*`,
/// then verifies the restored tree against the manifest. A failed restore removes `target`.
pub fn restore(backup: &Path, target: &Path) -> Result<Manifest> {
    let m = verify(backup)?;
    if let Some(parent) = target.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    fs::DirBuilder::new().mode(0o700).create(target).map_err(|e| match e.kind() {
        ErrorKind::AlreadyExists => anyhow!("restore target {} already exists", target.display()),
        _ => anyhow!(e).context(format!("create {}", target.display())),
    })?;
    cleanup_on_err(restore_into(backup, target, &m), target)?;
    Ok(m)
}

fn restore_into(backup: &Path, target: &Path, m: &Manifest) -> Result<()> {
    let notes = target.join("notes");
    if m.head.is_some() {
        let bundle = fs::canonicalize(backup.join(BUNDLE))?;
        git(target, &["clone", "-q", "--no-hardlinks", bundle.to_str().context("path")?, "notes"])?;
        git(&notes, &["remote", "remove", "origin"])?;
        let head = String::from_utf8_lossy(&git(&notes, &["rev-parse", "HEAD"])?).trim().to_string();
        ensure!(Some(&head) == m.head.as_ref(), "restored HEAD {head} differs from backup");
        // Every later write joins manifest paths onto this tree, so it must hold no links.
        walk(&notes, "", true, true, &mut Vec::new()).context("restored git tree")?;
    } else {
        fs::DirBuilder::new().mode(0o700).create(&notes)?;
    }
    for p in &m.deleted {
        let path = notes.join(p);
        match fs::symlink_metadata(&path) {
            Ok(md) if md.is_dir() => fs::remove_dir(&path),
            Ok(_) => fs::remove_file(&path),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
        .with_context(|| format!("remove deleted path {p}"))?;
    }
    for (k, h) in &m.files {
        if let Some(p) = k.strip_prefix(&format!("{OVERLAY}/")) {
            ensure!(&copy_file(&backup.join(k), &notes.join(p))? == h, "checksum mismatch: {k}");
        }
    }
    let restored = hash_tree(&notes, &tree_files(&notes, m.head.is_some())?)?;
    if restored != m.notes {
        let diff: Vec<_> =
            restored.keys().chain(m.notes.keys()).filter(|k| restored.get(*k) != m.notes.get(*k)).take(5).collect();
        bail!("restored notes differ from backup: {diff:?}");
    }
    for db in &m.sqlite {
        let rel = format!("{DB_DIR}/{db}");
        ensure!(copy_file(&backup.join(&rel), &target.join(&rel))? == m.files[&rel], "checksum mismatch: {rel}");
        sqlite_check(&target.join(&rel))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("backup-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }
    fn g(dir: &Path, args: &[&str]) -> String {
        String::from_utf8(git(dir, &[&["-c", "user.name=t", "-c", "user.email=t@t"], args].concat()).unwrap()).unwrap()
    }
    fn snapshot(dir: &Path) -> BTreeMap<String, String> {
        let mut v = Vec::new();
        walk(dir, "", false, false, &mut v).unwrap();
        hash_tree(dir, &v).unwrap()
    }

    #[test]
    fn backup_restore_roundtrip_with_dirty_tree_and_wal() {
        let base = tmp("rt");
        let vault = base.join("vault");
        fs::create_dir_all(vault.join("Projects")).unwrap();
        g(&vault, &["init", "-q"]);
        fs::write(vault.join("Projects/a.md"), "# A\nКиїв").unwrap();
        fs::write(vault.join("gone.md"), "old").unwrap();
        fs::write(vault.join(".gitignore"), "ignored.md\n").unwrap();
        g(&vault, &["add", "."]);
        g(&vault, &["commit", "-qm", "init"]);
        fs::write(vault.join("Projects/a.md"), "# A\nedited").unwrap();
        fs::write(vault.join("new.md"), "untracked").unwrap();
        fs::write(vault.join("ignored.md"), "skip").unwrap();
        fs::remove_file(vault.join("gone.md")).unwrap();

        let db = base.join("state.db");
        let live = Connection::open(&db).unwrap();
        live.execute_batch("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0; CREATE TABLE t(v TEXT); INSERT INTO t VALUES ('in-wal');").unwrap();
        assert!(base.join("state.db-wal").metadata().unwrap().len() > 0);

        let before_vault = snapshot(&vault);
        let status = g(&vault, &["status", "--porcelain"]);
        let t = std::time::Instant::now();
        let out = create(&Spec { notes: vault.clone(), sqlite: vec![db.clone()], dest: base.join("backups") }).unwrap();
        let created = t.elapsed();
        assert_eq!(snapshot(&vault), before_vault);
        assert_eq!(g(&vault, &["status", "--porcelain"]), status);

        let before_backup = snapshot(&out);
        let t = std::time::Instant::now();
        let m = restore(&out, &base.join("restored")).unwrap();
        eprintln!("backup {created:?}, verify+restore {:?}", t.elapsed());
        assert_eq!(snapshot(&out), before_backup);
        assert!(m.notes.contains_key("new.md") && !m.notes.contains_key("ignored.md") && m.deleted == ["gone.md"]);
        let r = base.join("restored/notes");
        assert_eq!(fs::read_to_string(r.join("Projects/a.md")).unwrap(), "# A\nedited");
        assert!(!r.join("gone.md").exists());
        let c = Connection::open(base.join("restored/sqlite/state.db")).unwrap();
        let v: String = c.query_row("SELECT v FROM t", [], |r| r.get(0)).unwrap();
        assert_eq!(v, "in-wal");
        drop(live);

        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(&out), mode(&out.join(MANIFEST)), mode(&out.join("sqlite/state.db"))), (0o700, 0o600, 0o600));
        assert_eq!(mode(&base.join("restored")), 0o700);

        assert!(restore(&out, &base.join("restored")).is_err());
        fs::write(out.join("overlay/new.md"), "tampered").unwrap();
        assert!(verify(&out).unwrap_err().to_string().contains("checksum"));
        assert!(!base.join("restored2").exists() && restore(&out, &base.join("restored2")).is_err());
    }

    #[test]
    fn plain_directory_backup() {
        let base = tmp("plain");
        let vault = base.join("vault");
        fs::create_dir_all(vault.join("Дир")).unwrap();
        fs::write(vault.join("Дир/нотатка.md"), "текст").unwrap();
        let out = create(&Spec { notes: vault.clone(), sqlite: vec![], dest: base.join("b") }).unwrap();
        let m = restore(&out, &base.join("r")).unwrap();
        assert!(m.head.is_none());
        assert_eq!(fs::read_to_string(base.join("r/notes/Дир/нотатка.md")).unwrap(), "текст");
        assert!(create(&Spec { notes: vault.clone(), sqlite: vec![], dest: vault.join("inside") }).is_err());
        assert!(!vault.join("inside").exists());
    }

    /// A dirty git vault plus a sentinel file next to the restore target.
    fn fixture(name: &str) -> (PathBuf, PathBuf, PathBuf) {
        let base = tmp(name);
        let vault = base.join("vault");
        fs::create_dir_all(&vault).unwrap();
        g(&vault, &["init", "-q"]);
        fs::write(vault.join("a.md"), "a").unwrap();
        fs::write(vault.join("gone.md"), "g").unwrap();
        g(&vault, &["add", "."]);
        g(&vault, &["commit", "-qm", "init"]);
        fs::write(vault.join("a.md"), "edited").unwrap();
        fs::remove_file(vault.join("gone.md")).unwrap();
        let sentinel = base.join("sentinel.md");
        fs::write(&sentinel, "keep").unwrap();
        let out = create(&Spec { notes: vault, sqlite: vec![], dest: base.join("b") }).unwrap();
        (base, out, sentinel)
    }

    #[test]
    fn tampered_manifest_paths_are_rejected_before_writes() {
        let (base, out, sentinel) = fixture("unsafe");
        let good = fs::read(out.join(MANIFEST)).unwrap();
        let tamper: [fn(&mut serde_json::Value); 7] = [
            |m| m["deleted"] = serde_json::json!(["../../sentinel.md"]),
            |m| m["deleted"] = serde_json::json!(["/etc/passwd"]),
            |m| m["deleted"] = serde_json::json!([".git/config"]),
            |m| m["deleted"] = serde_json::json!(["a\\b.md"]),
            |m| m["deleted"] = serde_json::json!(["a.md"]),
            |m| m["sqlite"] = serde_json::json!(["../sentinel.md"]),
            |m| m["extra"] = serde_json::json!(1),
        ];
        for (i, f) in tamper.iter().enumerate() {
            let mut m: serde_json::Value = serde_json::from_slice(&good).unwrap();
            f(&mut m);
            fs::write(out.join(MANIFEST), serde_json::to_vec(&m).unwrap()).unwrap();
            let target = base.join("t/r");
            assert!(restore(&out, &target).is_err(), "case {i}");
            assert!(!target.exists(), "case {i}");
            assert_eq!(fs::read_to_string(&sentinel).unwrap(), "keep");
        }
        fs::write(out.join(MANIFEST), good).unwrap();
        restore(&out, &base.join("ok")).unwrap();
        assert_eq!(fs::read_to_string(base.join("ok/notes/a.md")).unwrap(), "edited");
    }

    #[test]
    fn links_in_backup_or_restored_tree_are_rejected() {
        let (base, out, sentinel) = fixture("links");
        let overlay = out.join("overlay/a.md");
        let saved = fs::read(&overlay).unwrap();
        fs::remove_file(&overlay).unwrap();
        std::os::unix::fs::symlink(&sentinel, &overlay).unwrap();
        assert!(verify(&out).is_err() && restore(&out, &base.join("r1")).is_err());
        assert!(!base.join("r1").exists());
        fs::remove_file(&overlay).unwrap();
        fs::write(&overlay, saved).unwrap();
        verify(&out).unwrap();

        // A committed symlink cannot restore, so no backup is written.
        let vault = base.join("vault");
        std::os::unix::fs::symlink(&base, vault.join("up")).unwrap();
        g(&vault, &["add", "up"]);
        g(&vault, &["commit", "-qm", "link"]);
        let before = fs::read_dir(base.join("b")).unwrap().count();
        let err = create(&Spec { notes: vault.clone(), sqlite: vec![], dest: base.join("b") }).unwrap_err();
        assert!(format!("{err:#}").contains("not a regular file"), "{err:#}");
        assert_eq!(fs::read_dir(base.join("b")).unwrap().count(), before);

        // A tracked file swapped for a symlink in the working tree restores as absent.
        g(&vault, &["rm", "-q", "--cached", "up"]);
        g(&vault, &["commit", "-qm", "unlink"]);
        fs::remove_file(vault.join("up")).unwrap();
        fs::write(vault.join("b.md"), "b").unwrap();
        g(&vault, &["add", "b.md"]);
        g(&vault, &["commit", "-qm", "b"]);
        fs::remove_file(vault.join("b.md")).unwrap();
        std::os::unix::fs::symlink(&sentinel, vault.join("b.md")).unwrap();
        let out = create(&Spec { notes: vault, sqlite: vec![], dest: base.join("b") }).unwrap();
        let m = restore(&out, &base.join("r2")).unwrap();
        assert!(m.deleted.contains(&"b.md".to_string()) && !base.join("r2/notes/b.md").exists());
        assert_eq!(fs::read_to_string(&sentinel).unwrap(), "keep");
    }
}
