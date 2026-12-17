// Chromium consumes WAYLAND_SOCKET on first connect. Its optional Qt theme
// module then opens a second connection in the *browser process*. Keep that
// connection private too. It needs a registry, not a seat or a window role.
use super::*;
use std::{
    ffi::{CString, OsStr},
    os::unix::{ffi::OsStrExt, net::UnixListener},
    path::PathBuf,
    sync::atomic::{AtomicU32, Ordering},
};

pub(super) struct Theme;
impl wayland_backend::server::ClientData for Theme {}

pub(super) struct Socket {
    pub(super) path: PathBuf,
    listener: UnixListener,
    pid: AtomicU32,
}
impl Socket {
    pub(super) fn new() -> io::Result<Self> {
        let template = env::temp_dir().join("sl-code-XXXXXX");
        let mut bytes = CString::new(template.as_os_str().as_bytes())?.into_bytes_with_nul();
        // SAFETY: mkdtemp replaces the six trailing Xs in this owned,
        // nul-terminated buffer, and creates a directory with mode 0700.
        if unsafe { libc::mkdtemp(bytes.as_mut_ptr().cast()) }.is_null() {
            return Err(io::Error::last_os_error());
        }
        let dir = PathBuf::from(OsStr::from_bytes(&bytes[..bytes.len() - 1]));
        let path = dir.join("wl");
        let listener = UnixListener::bind(&path).inspect_err(|_| {
            let _ = std::fs::remove_dir(&dir);
        })?;
        let socket = Self { path, listener, pid: AtomicU32::new(0) };
        socket.listener.set_nonblocking(true)?;
        Ok(socket)
    }
    pub(super) fn authorize(&self, pid: u32) {
        self.pid.store(pid, Ordering::Release);
    }
    pub(super) fn fd(&self) -> i32 {
        if self.pid.load(Ordering::Acquire) == 0 { -1 } else { self.listener.as_raw_fd() }
    }
    pub(super) fn accept(&self, server: &mut Display<Bridge>) -> io::Result<()> {
        let (peer, _) = self.listener.accept()?;
        let mut cred = libc::ucred { pid: 0, uid: 0, gid: 0 };
        let mut len = std::mem::size_of_val(&cred) as libc::socklen_t;
        // SAFETY: peer is live and len describes the writable ucred.
        let rc = unsafe {
            libc::getsockopt(
                peer.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                std::ptr::addr_of_mut!(cred).cast(),
                &mut len,
            )
        };
        if rc == 0 && cred.pid > 0 && cred.pid as u32 == self.pid.load(Ordering::Acquire) {
            server.handle().insert_client(peer, Arc::new(Theme))?;
            trace!("Code toolkit connected");
        } else {
            trace!("Code toolkit rejected unrelated client");
        }
        Ok(())
    }
}
impl Drop for Socket {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
        if let Some(dir) = self.path.parent() {
            let _ = std::fs::remove_dir(dir);
        }
    }
}
