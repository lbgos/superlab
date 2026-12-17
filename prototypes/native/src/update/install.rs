pub mod restart;
use super::{
    EXE, Result,
    release::{self, LIMIT, elf, hash},
    require, startup,
};
use std::{
    env,
    ffi::CString,
    fs::{self, File, Metadata, OpenOptions, Permissions},
    io::{Read, Write},
    os::{
        fd::AsRawFd,
        unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    },
    path::{Path, PathBuf},
};

fn directory(path: &Path) -> Result<File> {
    let file = OpenOptions::new().read(true).custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW).open(path)?;
    let m = file.metadata()?;
    require(m.uid() == unsafe { libc::geteuid() } && m.mode() & 0o7022 == 0 && m.mode() & 0o700 == 0o700)?;
    Ok(file)
}

fn same(a: &Metadata, b: &Metadata) -> bool {
    a.dev() == b.dev() && a.ino() == b.ino()
}

fn pinned(dir: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd()))
}

fn unchanged(a: &Metadata, b: &Metadata) -> bool {
    same(a, b)
        && a.ctime() == b.ctime()
        && a.ctime_nsec() == b.ctime_nsec()
        && a.len() == b.len()
        && a.mode() == b.mode()
        && a.nlink() == b.nlink()
}

fn read(path: &Path, limit: u64) -> Result<(Vec<u8>, Metadata)> {
    let file = OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path)?;
    let m = file.metadata()?;
    require(
        m.is_file()
            && m.nlink() == 1
            && m.len() <= limit
            && m.mode() & 0o7022 == 0
            && m.uid() == unsafe { libc::geteuid() },
    )?;
    let mut bytes = Vec::with_capacity(m.len() as usize);
    (&file).take(limit + 1).read_to_end(&mut bytes)?;
    require(
        bytes.len() as u64 == m.len()
            && unchanged(&m, &file.metadata()?)
            && unchanged(&m, &fs::symlink_metadata(path)?),
    )?;
    Ok((bytes, m))
}

struct Image {
    sha: String,
    version: String,
    meta: Metadata,
}

fn image(path: &Path) -> Result<Image> {
    let (data, meta) = read(path, LIMIT)?;
    require(meta.mode() & 0o777 == 0o755)?;
    Ok(Image { sha: hash(&data), version: elf(&data)?.to_owned(), meta })
}

// Both digests travel in the slot name. No separate state file can lag an exchange.
// A rollback marks the slot before swapping so the next launch won't undo the user's choice.
#[derive(Clone)]
pub(super) struct Slot {
    name: String,
    live: String,
    other: String,
    pub forward: bool,
}

impl Slot {
    fn hashes(name: &str) -> Option<(&str, &str)> {
        let pair = name.strip_prefix(".update-").or_else(|| name.strip_prefix(".rollback-"))?;
        let (old, rest) = pair.split_once('-')?;
        let new = if let Some((new, collision)) = rest.split_once('.') {
            collision.parse::<u32>().ok()?;
            new
        } else {
            rest
        };
        for digest in [old, new] {
            if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
        }
        Some((old, new))
    }

    fn parse(name: &str, live: &str) -> Option<Self> {
        let (old, new) = Self::hashes(name)?;
        let forward = old == live && name.starts_with(".rollback-");
        if !forward && new != live {
            return None;
        }
        let other = if forward { new } else { old };
        Some(Self { name: name.into(), live: live.into(), other: other.into(), forward })
    }

    fn reverse(&mut self) {
        std::mem::swap(&mut self.live, &mut self.other);
        self.forward = !self.forward;
    }
}

pub(super) struct Install {
    path: PathBuf,
    root: File,
    app: File,
}

fn success(rc: i32) -> Result<()> {
    if rc == 0 { Ok(()) } else { Err(std::io::Error::last_os_error().into()) }
}

impl Install {
    pub fn open() -> Result<Self> {
        Self::load(true)
    }

    fn install_path() -> Result<PathBuf> {
        let data = env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|d| d.is_absolute())
            .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")))
            .ok_or("missing home")?;
        let path = data.join(EXE);
        require(path.is_absolute() && path.canonicalize()? == path)?;
        Ok(path)
    }

    fn load(lock: bool) -> Result<Self> {
        let path = Self::install_path()?;
        let root = directory(&path)?;
        if lock {
            root.try_lock()?;
        }
        let app = directory(&pinned(&root).join("app"))?;
        require(root.metadata()?.dev() == app.metadata()?.dev())?;
        let this = Self { path, root, app };
        this.validate()?;
        Ok(this)
    }

    fn validate(&self) -> Result<()> {
        require(
            same(&self.root.metadata()?, &fs::symlink_metadata(&self.path)?)
                && same(&self.app.metadata()?, &fs::symlink_metadata(self.path.join("app"))?)
                && read(&pinned(&self.app).join(".superlab-native-install"), 64)?.0
                    == b"X-Superlab-Native-Installer=1\n",
        )
    }

    fn live(&self) -> PathBuf {
        pinned(&self.app).join(EXE)
    }

    pub fn offline_action(&self) -> Result<Option<Slot>> {
        if fs::read_dir(pinned(&self.root))?.flatten().any(|e| Slot::hashes(&e.file_name().to_string_lossy()).is_some())
        {
            return Ok(self.current()?.1);
        }
        Ok(None)
    }

    pub fn current(&self) -> Result<(String, Option<Slot>, release::Floor)> {
        let live = image(&self.live())?;
        require(same(&live.meta, &fs::metadata("/proc/self/exe")?) && live.version == release::version())?;
        let mut floor = release::Floor { version: live.version, retry: None };
        let mut action = None;
        for entry in fs::read_dir(pinned(&self.root))? {
            let entry = entry?;
            let Some(slot) = Slot::parse(&entry.file_name().to_string_lossy(), &live.sha) else { continue };
            // A backup is optional. Never let an unreadable or untrusted one veto a signed update.
            let Ok(other) = image(&entry.path()) else { continue };
            if other.sha != slot.other {
                continue;
            }
            if slot.forward {
                if release::number(&other.version)? > release::number(&floor.version)? {
                    floor.version = other.version;
                    floor.retry = startup::interrupted(&entry.path()).map(|revision| (other.sha, revision));
                    action = Some(slot);
                }
            } else if action.is_none() {
                action = Some(slot);
            }
        }
        // Resume pruning if the last exchange was interrupted after the atomic rename.
        if let Some(active) = &action
            && self.confirm(active).is_ok()
        {
            self.prune(active);
        }
        Ok((live.sha, action, floor))
    }

    // Only remove complete updater-owned images matching one of their two pinned
    // digests. Keep the active pair and, after rollback, the preceding backup.
    fn prune(&self, active: &Slot) {
        let Ok(entries) = fs::read_dir(pinned(&self.root)) else { return };
        let mut removed = false;
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let Some((old, new)) = Slot::hashes(name) else { continue };
            if name == active.name || (active.forward && new == active.live) {
                continue;
            }
            let path = entry.path();
            if let Ok(saved) = image(&path)
                && (saved.sha == old || saved.sha == new)
                && fs::symlink_metadata(&path).is_ok_and(|m| unchanged(&m, &saved.meta))
                && fs::remove_file(&path).is_ok()
            {
                removed = true;
            }
        }
        if removed {
            let _ = self.root.sync_all();
        }
    }

    // No partially written name, even after SIGKILL. Publish the synced inode without overwriting a slot.
    fn stage(&self, name: &str, bytes: &[u8], revision: u64) -> Result<()> {
        let mut f = OpenOptions::new()
            .read(true)
            .write(true)
            .mode(0o600)
            .custom_flags(libc::O_TMPFILE)
            .open(pinned(&self.root))?;
        let pair = name.strip_prefix(".update-").ok_or("invalid slot")?;
        let name = CString::new(name)?;
        let source = CString::new(pinned(&f).as_os_str().as_encoded_bytes())?;
        // SAFETY: both descriptors remain open and the bounded payload fits off_t.
        success(unsafe { libc::fallocate(f.as_raw_fd(), 0, 0, bytes.len() as i64) })?;
        f.write_all(bytes)?;
        f.set_permissions(Permissions::from_mode(0o755))?;
        startup::mark(&f, pair, revision)?;
        f.sync_all()?;
        self.validate()?;
        // SAFETY: NUL-terminated paths live for the call. Follow only our own anonymous fd.
        success(unsafe {
            libc::linkat(libc::AT_FDCWD, source.as_ptr(), self.root.as_raw_fd(), name.as_ptr(), libc::AT_SYMLINK_FOLLOW)
        })?;
        self.root.sync_all()?;
        Ok(())
    }

    pub fn apply(&self, expected: String, bytes: &[u8], revision: u64) -> Result<(Slot, String)> {
        let (sha, _, floor) = self.current()?;
        let other = hash(bytes);
        require(sha == expected && floor.allows(elf(bytes)?, &other, revision)?)?;
        // Never follow, overwrite or execute a leftover, even if it occupies this exact name.
        let base = format!(".update-{sha}-{other}");
        let mut name = base.clone();
        let mut suffix = 0u32;
        while fs::symlink_metadata(pinned(&self.root).join(&name)).is_ok()
            || fs::symlink_metadata(pinned(&self.root).join(name.replacen(".update-", ".rollback-", 1))).is_ok()
        {
            suffix = suffix.checked_add(1).ok_or("slot exhausted")?;
            name = format!("{base}.{suffix}");
        }
        self.stage(&name, bytes, revision)?;
        let path = pinned(&self.root).join(&name);
        let file = OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(&path)?;
        let candidate = image(&path)?;
        require(candidate.sha == other && unchanged(&candidate.meta, &file.metadata()?))?;
        if let Err(e) = startup::probe(&file) {
            if unchanged(&candidate.meta, &fs::symlink_metadata(&path)?) {
                fs::remove_file(&path)?;
                self.root.sync_all()?;
            }
            return Err(e);
        }
        let result = self.exchange(Slot { name, live: sha, other, forward: true })?;
        self.prune(&result.0);
        Ok(result)
    }

    // The launcher has exec'd the verified previous inode. Recheck both paths and
    // restore it before loading settings, then continue into the ordinary desktop.
    pub fn recover(&self, name: &str) -> Result<()> {
        let live = image(&self.live())?;
        let slot = Slot::parse(name, &live.sha).ok_or("invalid trial")?;
        require(
            !slot.forward
                && same(&fs::metadata("/proc/self/exe")?, &fs::symlink_metadata(pinned(&self.root).join(name))?),
        )?;
        self.exchange(slot)?;
        Ok(())
    }

    fn verify(&self, slot: &Slot) -> Result<(Metadata, Metadata, String)> {
        let a = image(&self.live())?;
        let b = image(&pinned(&self.root).join(&slot.name))?;
        let running = fs::metadata("/proc/self/exe")?;
        require(a.sha == slot.live && b.sha == slot.other && (same(&a.meta, &running) || same(&b.meta, &running)))?;
        Ok((a.meta, b.meta, b.version))
    }

    fn swap(&self, slot: &Slot) -> Result<String> {
        let name = CString::new(slot.name.as_str())?;
        let (a, b, version) = self.verify(slot)?;
        self.validate()?;
        require(
            unchanged(&a, &fs::symlink_metadata(self.live())?)
                && unchanged(&b, &fs::symlink_metadata(pinned(&self.root).join(&slot.name))?),
        )?;
        // SAFETY: both paths are single components in the two pinned, locked install directories.
        success(unsafe {
            libc::renameat2(
                self.app.as_raw_fd(),
                c"superlab-native".as_ptr(),
                self.root.as_raw_fd(),
                name.as_ptr(),
                libc::RENAME_EXCHANGE,
            )
        })?;
        Ok(version)
    }

    fn confirm(&self, slot: &Slot) -> Result<()> {
        self.app.sync_all()?;
        self.root.sync_all()?;
        self.validate()?;
        self.verify(slot)?;
        Ok(())
    }

    fn rename_slot(&self, from: &str, to: &str) -> Result<()> {
        let from = CString::new(from)?;
        let to = CString::new(to)?;
        let fd = self.root.as_raw_fd();
        // SAFETY: same directory and two validated, NUL-terminated slot names.
        success(unsafe { libc::renameat2(fd, from.as_ptr(), fd, to.as_ptr(), libc::RENAME_NOREPLACE) })
    }

    pub fn exchange(&self, mut slot: Slot) -> Result<(Slot, String)> {
        let original = slot.name.clone();
        let retry = if slot.forward
            && let Some(pair) = original.strip_prefix(".rollback-")
        {
            let (_, meta, _) = self.verify(&slot)?;
            let file = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(pinned(&self.root).join(&original))?;
            require(unchanged(&meta, &file.metadata()?))?;
            Some(startup::Retry::prepare(file, pair)?)
        } else {
            None
        };
        if !slot.forward && original.starts_with(".update-") {
            self.verify(&slot)?;
            slot.name = original.replacen(".update-", ".rollback-", 1);
            self.rename_slot(&original, &slot.name)?;
        }
        let result = (|| -> Result<String> {
            if original != slot.name {
                self.root.sync_all()?;
            }
            let version = self.swap(&slot)?;
            slot.reverse();
            if let Err(e) = self.confirm(&slot) {
                // Reverse only if both displaced files still match the expected pair.
                self.swap(&slot)?;
                slot.reverse();
                self.confirm(&slot)?;
                return Err(e);
            }
            Ok(version)
        })();
        if result.is_err()
            && slot.forward
            && let Some(retry) = retry
        {
            retry.restore()?;
        }
        if result.is_err() && original != slot.name && !slot.forward {
            self.verify(&slot)?;
            self.rename_slot(&slot.name, &original)?;
            self.root.sync_all()?;
        }
        Ok((slot, result?))
    }
}
