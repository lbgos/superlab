//! Follow the installation, not /proc/self/exe: an exchange moves the running
//! inode to a backup. Neither the updater nor a filesystem event requests exit.
use super::*;
use crate::shell::{Event, Notify};
use std::{
    io,
    os::{fd::FromRawFd, unix::process::CommandExt},
    process::Command,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

const STABLE: Duration = Duration::from_secs(30);
// The laptop installer exchanges 9be6344 into place between rollback and apply.
// It can remain there indefinitely if the second step is interrupted.
const INSTALLER_BASE: &str = "1e5747ce178514864d7f9f98d62e5a4b8aa1d647851ada207205f14667e367e0";

fn watch(path: &Path) -> io::Result<File> {
    // SAFETY: on success the fresh descriptor is owned by this File alone.
    let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let events = unsafe { File::from_raw_fd(fd) };
    let names = libc::IN_MOVED_FROM | libc::IN_MOVED_TO | libc::IN_DELETE | libc::IN_CREATE;
    for (dir, mask) in
        [(path.to_owned(), names), (path.join("app"), names | libc::IN_MODIFY | libc::IN_CLOSE_WRITE | libc::IN_ATTRIB)]
    {
        let dir = CString::new(dir.as_os_str().as_encoded_bytes())?;
        // SAFETY: the descriptor and the nul-terminated path are live for the call.
        if unsafe { libc::inotify_add_watch(fd, dir.as_ptr(), mask | libc::IN_ONLYDIR | libc::IN_DONT_FOLLOW) } < 0 {
            let error = io::Error::last_os_error();
            // The package installer can move app/ aside before publishing its replacement.
            if mask == names || error.kind() != io::ErrorKind::NotFound {
                return Err(error);
            }
        }
    }
    Ok(events)
}

pub struct Candidate {
    meta: Metadata,
}

fn candidate(running: &Metadata, original: &mut Option<String>) -> Result<Candidate> {
    // A signed update may still hold the exchange lock when inotify wakes us.
    // Observing reads only. Taking the lock again is mandatory before launching.
    let install = Install::load(false)?;
    let live = install.live();
    require(!same(running, &fs::symlink_metadata(&live)?))?;
    let next = image(&live)?;
    require(next.sha != INSTALLER_BASE)?;
    if original.is_none() {
        *original = Some(hash(&fs::read("/proc/self/exe")?));
    }
    require(original.as_ref() != Some(&next.sha))?;
    Ok(Candidate { meta: next.meta })
}

#[derive(Default)]
struct Stability {
    observed: Option<Metadata>,
    deadline: Option<Instant>,
}

impl Stability {
    // Some metadata without a deadline is an offer already sent to the window.
    fn observe(&mut self, next: Option<Candidate>, now: Instant, notify: &Notify) -> bool {
        let changed = match (&self.observed, &next) {
            (Some(a), Some(b)) => !unchanged(a, &b.meta),
            (None, None) => false,
            _ => true,
        };
        if changed {
            let revoke = self.observed.is_some() && self.deadline.is_none();
            self.observed = next.map(|c| c.meta);
            self.deadline = self.observed.as_ref().map(|_| now + STABLE);
            if revoke {
                trace!("update ready=false");
                return notify(Event::Installed(None));
            }
        } else if self.deadline.is_some_and(|at| now >= at) {
            self.deadline = None;
            trace!("update ready=true");
            return notify(Event::Installed(next.map(Arc::new)));
        }
        true
    }

    fn wait(&self, events: File) -> io::Result<()> {
        // Sleep indefinitely when idle. During staging, a replacement interrupts
        // the one-shot timeout and the new file gets its own full interval.
        let timeout =
            self.deadline.map_or(-1, |at| at.saturating_duration_since(Instant::now()).as_millis() as i32 + 1);
        let mut fd = libc::pollfd { fd: events.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: one initialized pollfd with its File alive until poll returns.
        if unsafe { libc::poll(&mut fd, 1, timeout) } < 0 {
            let err = io::Error::last_os_error();
            if err.kind() != io::ErrorKind::Interrupted {
                return Err(err);
            }
        }
        Ok(())
    }
}

fn monitor(notify: &Notify) -> Result<()> {
    let path = Install::install_path()?;
    if !env::current_exe()?.starts_with(&path) {
        return Ok(());
    }
    let running = fs::metadata("/proc/self/exe")?;
    let mut original = None;
    let mut stability = Stability::default();
    loop {
        // Arm both directory watches before reading the name, including after a
        // whole-package swap. Coalescing events or overflow still samples the final inode.
        let events = watch(&path)?;
        let next = candidate(&running, &mut original).ok();
        if !stability.observe(next, Instant::now(), notify) {
            break;
        }
        stability.wait(events)?;
    }
    Ok(())
}

pub fn start(notify: Notify) {
    let _ = thread::Builder::new().name("installed-build".into()).spawn(move || {
        if monitor(&notify).is_err() {
            notify(Event::Installed(None));
        }
    });
}

pub struct Launch {
    install: Install,
    file: File,
    guarded: bool,
}

impl Candidate {
    fn prepare(&self) -> Result<Launch> {
        let install = Install::open()?;
        let file = File::options().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(install.live())?;
        require(unchanged(&self.meta, &file.metadata()?))?;
        let guarded = startup::guarded(&file)?;
        if guarded {
            // A signed trial still needs the packaged first-frame supervisor.
            let (_, meta) = read(&pinned(&install.app).join("launch"), 256 * 1024)?;
            require(meta.mode() & 0o777 == 0o755)?;
        }
        startup::probe(&file)?;
        Ok(Launch { install, file, guarded })
    }

    pub fn check(self: &Arc<Self>, notify: Notify) -> io::Result<()> {
        let candidate = self.clone();
        thread::Builder::new().name("restart-check".into()).spawn(move || {
            let launch = candidate.prepare().ok();
            notify(Event::RestartChecked(candidate, launch.map(Box::new)));
        })?;
        Ok(())
    }
}

fn relaunch(path: &Path) -> io::Error {
    let mut cmd = Command::new(path);
    cmd.args(env::args_os().skip(1).filter(|arg| arg != "--token-stdin")).env("SUPERLAB_RESTART", "1");
    for key in ["SUPERLAB_RESTORE_SLOT", "SUPERLAB_TRIAL", "SUPERLAB_TRIAL_ACK", "SUPERLAB_TRUST_FD"] {
        cmd.env_remove(key);
    }
    crate::shell::restore::prepare_restart(&mut cmd);
    cmd.exec()
}

impl Launch {
    pub fn current(&self, expected: &Candidate) -> bool {
        self.install.validate().is_ok()
            && fs::symlink_metadata(self.install.live()).is_ok_and(|m| unchanged(&m, &expected.meta))
    }

    pub fn exec(self) -> io::Error {
        let path = if self.guarded { self.install.path.join("app/launch") } else { pinned(&self.file) };
        let error = relaunch(&path);
        eprintln!("Could not start the update ({error}). Reopening the previous build.");
        relaunch(Path::new("/proc/self/exe"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replacement_waits_a_full_interval_and_withdraws_any_previous_offer_immediately() {
        let (tx, rx) = std::sync::mpsc::channel();
        let notify: Notify = Arc::new(move |event| {
            let Event::Installed(candidate) = event else { panic!() };
            tx.send(candidate.is_some()).is_ok()
        });
        let first = fs::metadata("/proc/self/exe").unwrap();
        let second = fs::metadata("/dev/null").unwrap();
        let start = Instant::now();
        let mut stability = Stability::default();
        let mut observe = |sec, meta: Option<&Metadata>| {
            let next = meta.map(|m| Candidate { meta: m.clone() });
            assert!(stability.observe(next, start + Duration::from_secs(sec), &notify));
            rx.try_recv().ok()
        };
        assert_eq!(observe(0, Some(&first)), None);
        assert_eq!(observe(29, Some(&second)), None);
        assert_eq!(observe(30, Some(&second)), None);
        assert_eq!(observe(58, Some(&second)), None);
        assert_eq!(observe(59, Some(&second)), Some(true));
        assert_eq!(observe(60, Some(&first)), Some(false));
        assert_eq!(observe(89, Some(&first)), None);
        assert_eq!(observe(90, Some(&first)), Some(true));
        assert_eq!(observe(91, None), Some(false));
        assert_eq!(observe(150, None), None);
        assert!(stability.deadline.is_none());
    }

    #[test]
    fn directory_watch_survives_executable_replacement_and_detects_reinstallation() {
        let root = env::temp_dir().join(format!("update-watch-{}", std::process::id()));
        let app = root.join("app");
        fs::create_dir(&root).unwrap();
        fs::create_dir(&app).unwrap();
        let path = app.join(EXE);
        fs::write(&path, b"old").unwrap();
        let mut events = watch(&root).unwrap();
        let received = |events: &mut File| {
            let mut poll = libc::pollfd { fd: events.as_raw_fd(), events: libc::POLLIN, revents: 0 };
            // SAFETY: one live descriptor and one initialized pollfd.
            assert_eq!(unsafe { libc::poll(&mut poll, 1, 1000) }, 1);
            assert!(events.read(&mut [0; 4096]).unwrap() > 0);
        };
        for text in [b"new", b"old"] {
            fs::write(app.join(".staging"), text).unwrap();
            fs::rename(app.join(".staging"), &path).unwrap();
            received(&mut events);
        }
        fs::rename(&app, root.join("removed")).unwrap();
        received(&mut events);
        let mut events = watch(&root).unwrap();
        fs::create_dir(&app).unwrap();
        received(&mut events);
        fs::remove_dir_all(root).unwrap();
    }
}
