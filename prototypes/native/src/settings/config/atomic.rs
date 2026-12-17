use super::*;
use std::{
    ffi::CString,
    os::fd::AsRawFd,
    time::{Duration, Instant},
};

// Serialize cooperating writers, but never wait indefinitely on a busy profile.
pub(super) fn lock(dir: &Path) -> io::Result<fs::File> {
    let folder = fs::File::open(dir)?;
    let start = Instant::now();
    loop {
        match folder.try_lock() {
            Ok(()) => return Ok(folder),
            Err(fs::TryLockError::WouldBlock) if start.elapsed() < Duration::from_millis(40) => {
                std::thread::sleep(Duration::from_millis(2))
            }
            Err(e) => return Err(e.into()),
        }
    }
}

// Also collect interrupted writes left by previous releases. Do not remove
// another running instance's file, even if that instance predates the lock.
pub(super) fn cleanup(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(pid) = name
            .to_str()
            .and_then(|s| s.strip_prefix("settings."))
            .and_then(|s| s.strip_suffix(".tmp"))
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue;
        };
        if pid > 0 && !Path::new("/proc").join(pid.to_string()).exists() && entry.file_type().is_ok_and(|t| t.is_file())
        {
            let _ = fs::remove_file(entry.path());
        }
    }
}

pub(super) fn replace(
    dir: &Path,
    folder: &fs::File,
    data: &[u8],
    check: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    let name = format!("settings.{}.tmp", std::process::id());
    let tmp = dir.join(&name);
    let target = CString::new(name).unwrap();
    let fd = folder.as_raw_fd();
    // On Linux a killed writer leaves no file while writing or syncing.
    let (mut file, anonymous) =
        match fs::OpenOptions::new().write(true).custom_flags(libc::O_TMPFILE).mode(0o600).open(dir) {
            Ok(file) => (file, true),
            Err(_) => (fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?, false),
        };
    let mut linked = !anonymous;
    let result = (|| {
        file.write_all(data)?;
        file.sync_all()?;
        check()?;
        if anonymous {
            let path = CString::new(format!("/proc/self/fd/{}", file.as_raw_fd())).unwrap();
            // SAFETY: both descriptors stay open, both names are terminated.
            if unsafe { libc::linkat(libc::AT_FDCWD, path.as_ptr(), fd, target.as_ptr(), libc::AT_SYMLINK_FOLLOW) } != 0
            {
                return Err(io::Error::last_os_error());
            }
            linked = true;
        }
        // SAFETY: both names refer to the same locked, open directory.
        if unsafe { libc::renameat(fd, target.as_ptr(), fd, c"settings.json".as_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let _ = folder.sync_all();
        Ok(())
    })();
    if result.is_err() && linked {
        let _ = fs::remove_file(tmp);
    }
    result
}
