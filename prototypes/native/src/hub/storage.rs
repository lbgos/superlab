//! Session storage owns the directory lock and invalidates the separate view cache.
//! The hub supplies the CSRF token again when it accepts the cookie.
pub(crate) mod cache;
use std::{
    env,
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

pub struct Store {
    dir: File,
    path: PathBuf,
}

impl Store {
    pub fn open() -> io::Result<Self> {
        let root = env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| env::var_os("HOME").map(PathBuf::from).filter(|p| p.is_absolute()).map(|p| p.join(".config")))
            .ok_or(io::ErrorKind::NotFound)?;
        Self::at(&root.join("superlab-native"))
    }

    fn at(dir: &Path) -> io::Result<Self> {
        DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
        let lock = OpenOptions::new().read(true).custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW).open(dir)?;
        let meta = lock.metadata()?;
        if meta.uid() != unsafe { libc::geteuid() } {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        if meta.mode() & 0o7077 != 0 {
            lock.set_permissions(fs::Permissions::from_mode(meta.mode() & 0o700))?;
        }
        // Serialize replacement with conditional deletion by other running clients.
        lock.lock()?;
        #[cfg(target_os = "linux")]
        let dir = PathBuf::from(format!("/proc/self/fd/{}", std::os::fd::AsRawFd::as_raw_fd(&lock)));
        Ok(Self { dir: lock, path: dir.join("session") })
    }

    fn saved(&self) -> io::Result<(String, String)> {
        let file = OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(&self.path)?;
        let meta = file.metadata()?;
        if !meta.is_file()
            || meta.uid() != unsafe { libc::geteuid() }
            || meta.mode() & 0o7777 != 0o600
            || meta.nlink() != 1
            || meta.len() > 1024
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let mut data = String::new();
        file.take(1025).read_to_string(&mut data)?;
        let (saved, cookie) = data.split_once('\n').ok_or(io::ErrorKind::InvalidData)?;
        Ok((saved.to_owned(), cookie.to_owned()))
    }

    pub fn read(&self, origin: &str) -> io::Result<String> {
        let (saved, cookie) = self.saved()?;
        if saved != origin {
            return Err(io::ErrorKind::NotFound.into());
        }
        Ok(cookie)
    }

    pub fn save(&self, origin: &str, cookie: &str) -> io::Result<()> {
        let tmp = self.path.with_extension("new");
        let _ = fs::remove_file(&tmp);
        let mut file = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
        let result = (|| {
            write!(file, "{origin}\n{cookie}")?;
            file.sync_all()?;
            self.discard();
            fs::rename(&tmp, &self.path)?;
            self.dir.sync_all()
        })();
        if result.is_err() {
            let _ = fs::remove_file(tmp);
        }
        result
    }

    pub fn clear(&self, origin: &str, cookie: &str) {
        if self.read(origin).as_deref().is_ok_and(|saved| saved == cookie) {
            self.discard();
            let _ = fs::remove_file(&self.path);
            let _ = self.dir.sync_all();
        } else {
            self.prune();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_atomic_store_is_bound_to_origin_and_current_session() {
        use std::os::unix::fs::symlink;
        let dir = PathBuf::from("target").join(format!("session-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let store = Store::at(&dir).unwrap();
        let base = "https://example.org";
        symlink("other", dir.join("session")).unwrap();
        assert!(store.read(base).is_err());
        store.save(base, "first").unwrap();
        assert!(!dir.join("other").exists());
        assert_eq!(fs::metadata(&dir).unwrap().mode() & 0o777, 0o700);
        assert_eq!(fs::metadata(&store.path).unwrap().mode() & 0o777, 0o600);
        assert!(store.read("https://elsewhere.org").is_err());
        store.save(base, "second").unwrap();
        store.clear(base, "first");
        assert!(store.read(base).is_ok_and(|s| s == "second"));
        store.clear(base, "second");
        assert!(!dir.join("session").exists());
        drop(store);
        fs::remove_dir(dir).unwrap();
    }
}
