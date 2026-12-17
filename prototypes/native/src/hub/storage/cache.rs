//! Share the session store's directory lock, never its contents. Replacing a
//! session invalidates every old window's right to read or publish a snapshot.
use super::{File, MetadataExt, OpenOptions, OpenOptionsExt, Read, Store, Write, fs, io};
use crate::hub::{Hub, valid_cookie};
use aws_lc_rs::digest::{Context, SHA256};
use serde::{Serialize, de::DeserializeOwned};
use std::path::Path;

const FILE: &str = "instant-open";
const TEMP: &str = "instant-open.new";
const MAX: usize = 4 * 1024 * 1024;
const VERSION: &[u8] = b"SL02";
const PREVIOUS: &[u8] = b"SL01";

#[derive(Clone, Copy, PartialEq)]
pub struct Binding {
    device: u64,
    inode: u64,
    changed: i64,
    nanos: i64,
}

impl Store {
    fn binding(&self) -> io::Result<Binding> {
        Binding::of(&self.path)
    }

    pub(super) fn discard(&self) {
        for name in [FILE, TEMP] {
            let _ = fs::remove_file(self.path.with_file_name(name));
        }
    }

    // An older client must delete an orphan but leave the new owner's
    // file alone. Only the current session's generation can own a snapshot.
    pub(super) fn prune(&self) {
        if self.saved().ok().and_then(|(base, _)| self.read_snapshot::<serde::de::IgnoredAny>(&base)).is_none() {
            self.discard();
            let _ = self.dir.sync_all();
        }
    }

    fn read_snapshot<T: DeserializeOwned>(&self, base: &str) -> Option<(Binding, T)> {
        if !valid_cookie(base, &self.read(base).ok()?) {
            return None;
        }
        let binding = self.binding().ok()?;
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(self.path.with_file_name(FILE))
            .ok()?;
        let meta = file.metadata().ok()?;
        if !meta.is_file()
            || meta.uid() != self.dir.metadata().ok()?.uid()
            || meta.mode() & 0o7777 != 0o600
            || meta.nlink() != 1
            || meta.len() > MAX as u64
        {
            return None;
        }
        let mut bytes = Vec::with_capacity(meta.len() as usize);
        file.take(MAX as u64 + 1).read_to_end(&mut bytes).ok()?;
        let payload = binding.decode(base, &bytes)?;
        Some((binding, serde_json::from_slice(payload).ok()?))
    }
}

impl Hub {
    pub fn binding(&self) -> Option<Binding> {
        let current = self.session.lock().ok()?;
        let store = Store::open().ok()?;
        (store.read(&self.base).ok()? == current.as_ref()?.cookie).then(|| store.binding().ok())?
    }
}

impl Binding {
    fn of(path: &Path) -> io::Result<Self> {
        let m = fs::symlink_metadata(path)?;
        Ok(Self { device: m.dev(), inode: m.ino(), changed: m.ctime(), nanos: m.ctime_nsec() })
    }

    pub fn current(self, root: &Path) -> bool {
        Self::of(&root.join("session")).ok() == Some(self)
    }

    // Bind the checksum to the origin and file generation. No cookie, credential
    // hash, session identifier or user input from the login form goes on disk.
    fn checksum(self, base: &str, payload: &[u8]) -> aws_lc_rs::digest::Digest {
        let mut ctx = Context::new(&SHA256);
        ctx.update(base.as_bytes());
        ctx.update(&self.device.to_le_bytes());
        ctx.update(&self.inode.to_le_bytes());
        ctx.update(&self.changed.to_le_bytes());
        ctx.update(&self.nanos.to_le_bytes());
        ctx.update(payload);
        ctx.finish()
    }

    fn decode<'a>(self, base: &str, bytes: &'a [u8]) -> Option<&'a [u8]> {
        if bytes.len() > MAX {
            return None;
        }
        let body = bytes.strip_prefix(VERSION).or_else(|| bytes.strip_prefix(PREVIOUS))?;
        let (digest, payload) = body.split_at_checked(32)?;
        (self.checksum(base, payload).as_ref() == digest).then_some(payload)
    }

    pub fn load<T: DeserializeOwned>(root: &Path, base: &str, login: bool) -> Option<(Self, T)> {
        if !root.join(FILE).exists() && root.join(TEMP).symlink_metadata().is_err() {
            return None;
        }
        let store = Store::open().ok()?;
        // Store::open holds the same exclusive lock as every publisher.
        if fs::remove_file(store.path.with_file_name(TEMP)).is_ok() {
            let _ = store.dir.sync_all();
        }
        let snapshot = if login { None } else { store.read_snapshot(base) };
        if snapshot.is_none() {
            store.discard();
        }
        snapshot
    }

    // A restart is a one-shot handoff, independent of the persistent instant-open
    // preference. Check the same origin, session generation and size in both images.
    fn restart_binding(store: &Store, base: &str) -> Option<Self> {
        valid_cookie(base, &store.read(base).ok()?).then(|| store.binding().ok())?
    }

    pub fn write_restart<T: Serialize + DeserializeOwned>(
        self,
        base: &str,
        snapshot: &T,
        mut file: &File,
    ) -> Option<()> {
        let data = serde_json::to_vec(snapshot).ok()?;
        if data.len() > MAX - VERSION.len() - 32 {
            return None;
        }
        // Fail while the old window is still usable if the snapshot violates
        // any of the page-specific restore invariants.
        serde_json::from_slice::<T>(&data).ok()?;
        let store = Store::open().ok()?;
        if Self::restart_binding(&store, base)? != self {
            return None;
        }
        file.write_all(VERSION).ok()?;
        file.write_all(self.checksum(base, &data).as_ref()).ok()?;
        file.write_all(&data).ok()
    }

    pub fn read_restart<T: DeserializeOwned>(base: &str, file: File) -> Option<(Self, T)> {
        let mut bytes = Vec::new();
        file.take(MAX as u64 + 1).read_to_end(&mut bytes).ok()?;
        let store = Store::open().ok()?;
        let binding = Self::restart_binding(&store, base)?;
        let payload = binding.decode(base, &bytes)?;
        Some((binding, serde_json::from_slice(payload).ok()?))
    }

    pub fn clear_snapshot() -> io::Result<()> {
        let store = Store::open()?;
        for name in [FILE, TEMP] {
            match fs::remove_file(store.path.with_file_name(name)) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
        store.dir.sync_all()
    }

    pub fn sign_out(self, base: &str) {
        let Ok(store) = Store::open() else { return };
        if store.binding().ok() == Some(self)
            && let Ok(cookie) = store.read(base)
        {
            store.clear(base, &cookie);
        } else {
            store.prune();
        }
    }

    pub fn save(self, base: &str, snapshot: &impl Serialize) -> io::Result<()> {
        let data = serde_json::to_vec(snapshot)?;
        let store = Store::open()?;
        if store.binding().ok() != Some(self) || !store.read(base).is_ok_and(|s| valid_cookie(base, &s)) {
            store.prune();
            return Ok(());
        }
        // Another window may have disabled snapshots since this one opened.
        if !crate::settings::config::Config::load().prefs.instant_open {
            store.discard();
            return Ok(());
        }
        self.write(&store, base, &data)
    }

    fn write(self, store: &Store, base: &str, data: &[u8]) -> io::Result<()> {
        if data.len() > MAX - VERSION.len() - 32 {
            store.discard();
            return Ok(());
        }
        let tmp = store.path.with_file_name(TEMP);
        let _ = fs::remove_file(&tmp);
        let mut file: File = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
        let result = (|| {
            file.write_all(VERSION)?;
            file.write_all(self.checksum(base, data).as_ref())?;
            file.write_all(data)?;
            file.sync_all()?;
            fs::rename(&tmp, store.path.with_file_name(FILE))?;
            store.dir.sync_all()
        })();
        if result.is_err() {
            let _ = fs::remove_file(tmp);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    #[test]
    fn snapshot_is_private_bounded_and_bound_to_the_current_origin_and_generation() {
        let temp = std::env::temp_dir().join(format!("restore-{}", std::process::id()));
        let store = Store::at(&temp).unwrap();
        let base = "https://example.invalid";
        let path = temp.join(FILE);
        let cookie = format!("superlab_session={}", "a".repeat(64));
        store.save(base, &cookie).unwrap();
        let generation = store.binding().unwrap();
        let read = || store.read_snapshot::<Vec<u8>>(base).map(|(_, v)| v);
        generation.write(&store, base, b"[1,2]").unwrap();
        assert_eq!(read(), Some(vec![1, 2]));
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
        assert!(store.read_snapshot::<Vec<u8>>("https://other.invalid").is_none());
        let good = fs::read(&path).unwrap();
        assert!(good.starts_with(b"SL02"));
        let mut earlier = good.clone();
        earlier[..4].copy_from_slice(b"SL01");
        fs::write(&path, &earlier).unwrap();
        assert_eq!(read(), Some(vec![1, 2]));
        earlier[..4].copy_from_slice(b"SL00");
        fs::write(&path, &earlier).unwrap();
        assert!(read().is_none());
        assert!(!good.windows(cookie.len()).any(|v| v == cookie.as_bytes()));
        for bad in [&good[..3], &good[..good.len() - 1], b"SL00invalid", b"", b"[1,2]"] {
            fs::write(&path, bad).unwrap();
            assert!(read().is_none());
        }
        let mut altered = good.clone();
        altered[37] = b'2';
        fs::write(&path, altered).unwrap();
        assert!(read().is_none());
        fs::write(&path, &good).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(read().is_none());
        fs::remove_file(&path).unwrap();
        symlink("session", &path).unwrap();
        assert!(read().is_none());
        generation.write(&store, base, b"[1,2]").unwrap();
        store.save(base, &format!("superlab_session={}", "b".repeat(64))).unwrap();
        assert!(!path.exists());
        generation.write(&store, base, b"[1,2]").unwrap();
        assert!(read().is_none());
        let current = store.binding().unwrap();
        current.write(&store, base, &vec![0; MAX]).unwrap();
        assert!(!path.exists());
        current.write(&store, base, b"[2]").unwrap();
        store.clear(base, &cookie);
        assert_eq!(read(), Some(vec![2]));
        store.clear(base, &store.read(base).unwrap());
        assert!(!path.exists());
        drop(store);
        fs::remove_dir(temp).unwrap();
    }
}

#[cfg(test)]
mod fuzz;
