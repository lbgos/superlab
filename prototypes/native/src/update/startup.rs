//! A candidate has to present a real frame without opening a user session. Its first
//! normal launch is separately guarded by the packaged launcher, including loader failures.
use super::{Result, require};
use std::{
    env,
    fs::File,
    os::{fd::AsRawFd, unix::process::CommandExt},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

const PRESENTED: i32 = 71;
const TRIAL: &std::ffi::CStr = c"user.superlab.trial";

pub fn control() -> bool {
    env::args_os().nth(1).is_some_and(|arg| arg == "--update-control")
}

pub fn probing() -> bool {
    control() || env::args_os().nth(1).is_some_and(|arg| arg == "--update-probe")
}

pub(super) fn probe(file: &File) -> Result<()> {
    // Exec the verified inode, never a second lookup of a server-provided path.
    let mut cmd = Command::new(format!("/proc/self/fd/{}", file.as_raw_fd()));
    cmd.arg("--update-probe").env_clear().stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    for key in ["DISPLAY", "WAYLAND_DISPLAY", "XDG_RUNTIME_DIR", "XAUTHORITY", "LANG", "XDG_SESSION_TYPE"] {
        if let Some(value) = env::var_os(key) {
            cmd.env(key, value);
        }
    }
    let parent = std::process::id();
    // SAFETY: the child only uses async-signal-safe syscalls between fork and exec.
    unsafe {
        cmd.pre_exec(move || {
            let limit = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
            if libc::setrlimit(libc::RLIMIT_CORE, &limit) != 0
                || libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0
                || libc::getppid() as u32 != parent
            {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = cmd.spawn()?;
    let until = Instant::now() + Duration::from_secs(12);
    loop {
        if let Some(status) = child.try_wait()? {
            use std::io::Read;
            let mut signal = [0; 6];
            require(status.code() == Some(PRESENTED))?;
            child.stdout.take().ok_or("missing probe output")?.read_exact(&mut signal)?;
            return require(&signal == b"frame\n");
        }
        if Instant::now() >= until {
            let _ = child.kill();
            child.wait()?;
            return Err("no first frame".into());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

// The trial description follows the inode through RENAME_EXCHANGE, including a kill
// before either directory can be synced. Never publish a trial without its fallback.
pub(super) fn mark(file: &File, pair: &str, revision: u64) -> Result<()> {
    let bytes = revision.to_le_bytes();
    // SAFETY: the revision has fixed width and file is the private staging inode.
    if unsafe {
        libc::fsetxattr(file.as_raw_fd(), c"user.superlab.revision".as_ptr(), bytes.as_ptr().cast(), bytes.len(), 0)
    } != 0
    {
        return Err(std::io::Error::last_os_error().into());
    }
    // SAFETY: pair is a bounded byte slice and file stays open throughout.
    let rc = unsafe { libc::fsetxattr(file.as_raw_fd(), TRIAL.as_ptr(), pair.as_ptr().cast(), pair.len(), 0) };
    if rc != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}

pub(super) fn interrupted(path: &std::path::Path) -> Option<u64> {
    use std::os::unix::fs::OpenOptionsExt;
    let file = File::options().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path).ok()?;
    let mut reason = [0u8; 11];
    let mut revision = [0u8; 8];
    // SAFETY: both buffers match their supplied lengths and the fd stays open.
    unsafe {
        if libc::fgetxattr(file.as_raw_fd(), c"user.superlab.undo".as_ptr(), reason.as_mut_ptr().cast(), reason.len())
            != 11
            || &reason != b"interrupted"
            || libc::fgetxattr(
                file.as_raw_fd(),
                c"user.superlab.revision".as_ptr(),
                revision.as_mut_ptr().cast(),
                revision.len(),
            ) != 8
        {
            return None;
        }
    }
    Some(u64::from_le_bytes(revision))
}

const WATCH: &std::ffi::CStr = c"user.superlab.probation";
const STOPS: &std::ffi::CStr = c"user.superlab.stops";
const UNDO: &std::ffi::CStr = c"user.superlab.undo";

fn get(file: &File, key: &std::ffi::CStr) -> std::io::Result<Option<Vec<u8>>> {
    let mut bytes = vec![0; 144];
    // SAFETY: the buffer has the supplied size and file and key remain live.
    let n = unsafe { libc::fgetxattr(file.as_raw_fd(), key.as_ptr(), bytes.as_mut_ptr().cast(), bytes.len()) };
    if n < 0 {
        let err = std::io::Error::last_os_error();
        return if err.raw_os_error() == Some(libc::ENODATA) { Ok(None) } else { Err(err) };
    }
    bytes.truncate(n as usize);
    Ok(Some(bytes))
}

pub(super) fn guarded(file: &File) -> std::io::Result<bool> {
    Ok(get(file, TRIAL)?.is_some() || get(file, WATCH)?.is_some())
}

fn set(file: &File, key: &std::ffi::CStr, bytes: Option<&[u8]>) -> std::io::Result<()> {
    // SAFETY: file, name and optional byte slice stay live throughout the call.
    let rc = unsafe {
        match bytes {
            Some(b) => libc::fsetxattr(file.as_raw_fd(), key.as_ptr(), b.as_ptr().cast(), b.len(), 0),
            None => libc::fremovexattr(file.as_raw_fd(), key.as_ptr()),
        }
    };
    if rc == 0 {
        return Ok(());
    }
    let err = std::io::Error::last_os_error();
    if bytes.is_none() && err.raw_os_error() == Some(libc::ENODATA) { Ok(()) } else { Err(err) }
}

// An explicit roll-forward retries the held inode. Preserve its revision and
// be able to put the exact prior marks back if the exchange fails.
pub(super) struct Retry {
    file: File,
    saved: Vec<(&'static std::ffi::CStr, Option<Vec<u8>>)>,
}

impl Retry {
    pub fn prepare(file: File, pair: &str) -> Result<Self> {
        let mut saved = Vec::new();
        for key in [TRIAL, WATCH, STOPS, UNDO] {
            saved.push((key, get(&file, key)?));
        }
        let retry = Self { file, saved };
        let result = (|| {
            set(&retry.file, TRIAL, Some(pair.as_bytes()))?;
            for key in [WATCH, STOPS, UNDO] {
                set(&retry.file, key, None)?;
            }
            retry.file.sync_all()
        })();
        if let Err(e) = result {
            retry.restore()?;
            return Err(e.into());
        }
        Ok(retry)
    }

    pub fn restore(self) -> Result<()> {
        for (key, value) in self.saved {
            set(&self.file, key, value.as_deref())?;
        }
        Ok(self.file.sync_all()?)
    }
}

// Hashing while the guard clears probation races the inode change check.
// Only the guard owns the timer. EOF without confirmation leaves the backup intact.
pub(super) fn trusted() -> bool {
    let Ok(channel) = env::var("SUPERLAB_TRUST_FD") else { return true };
    let Ok(fd) = channel.parse::<i32>() else { return false };
    if fd <= 2
        || !std::fs::read_link(format!("/proc/self/fd/{fd}"))
            .is_ok_and(|p| p.as_os_str().as_encoded_bytes().starts_with(b"pipe:["))
    {
        return false;
    }
    let mut byte = 0u8;
    // SAFETY: the launcher passes a dedicated pipe, consumed once by this worker.
    unsafe {
        let n = libc::read(fd, (&raw mut byte).cast(), 1);
        libc::close(fd);
        n == 1 && byte == b'1'
    }
}

pub fn presented() {
    if probing() {
        println!("frame");
        std::process::exit(PRESENTED);
    }
    if env::var_os("SUPERLAB_TRIAL").is_some()
        && let Ok(file) = File::open("/proc/self/exe")
    {
        // A guard killed just after presentation must leave this release
        // eligible for another watched launch, never trusted by accident.
        if let Ok(Some(pair)) = get(&file, TRIAL)
            && set(&file, WATCH, Some(&pair)).is_ok()
            && set(&file, TRIAL, None).is_ok()
        {
            let _ = set(&file, STOPS, None);
            let _ = file.sync_all();
        }
    }
    // A read-only filesystem may prevent clearing the trial marker. The
    // launcher can still observe this frame without a successful disk write.
    if let Ok(raw) = env::var("SUPERLAB_TRIAL_ACK")
        && let Ok(fd) = raw.parse::<i32>()
        && fd > 2
        && std::fs::read_link(format!("/proc/self/fd/{fd}")).is_ok_and(|p| p.as_os_str() == "anon_inode:[eventfd]")
    {
        // SAFETY: write exactly one u64 to the dedicated launcher eventfd.
        unsafe {
            libc::eventfd_write(fd, 1);
            libc::close(fd);
        }
    }
}
