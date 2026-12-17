//! Transfer a private snapshot through exec. Until the final exec hook the
//! descriptor is close-on-exec, including for any Chromium or helper launches.
use super::*;
use std::{
    fs::File,
    io::{self, Seek},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::process::CommandExt,
    },
    process::Command,
    sync::{Arc, Mutex},
};

static HANDOFF: Mutex<Option<Arc<File>>> = Mutex::new(None);
const SEALS: i32 = libc::F_SEAL_WRITE | libc::F_SEAL_GROW | libc::F_SEAL_SHRINK | libc::F_SEAL_SEAL;

fn create() -> Option<File> {
    // SAFETY: memfd_create returns a fresh, owned descriptor on success.
    let fd = unsafe { libc::memfd_create(c"superlab-restart".as_ptr(), libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING) };
    if fd < 0 {
        return None;
    }
    // SAFETY: ownership has not been transferred elsewhere.
    let file = unsafe { File::from_raw_fd(fd) };
    (fd > 2).then_some(file)
}

fn seal(mut file: File) -> Option<File> {
    file.rewind().ok()?;
    // SAFETY: the file is live, and F_ADD_SEALS takes an integer mask.
    (unsafe { libc::fcntl(file.as_raw_fd(), libc::F_ADD_SEALS, SEALS) } == 0).then_some(file)
}

pub(crate) fn prepare_restart(command: &mut Command) {
    let Some(file) = HANDOFF.lock().unwrap().clone() else { return };
    command.env("SUPERLAB_RESTART_FD", file.as_raw_fd().to_string());
    // SAFETY: the closure owns the file and uses only async-signal-safe fcntl.
    unsafe {
        command.pre_exec(move || {
            if libc::fcntl(file.as_raw_fd(), libc::F_SETFD, 0) < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

fn inherited(fd: i32) -> Option<File> {
    if fd <= 2
        || std::fs::read_link(format!("/proc/self/fd/{fd}")).ok()?.as_os_str() != "/memfd:superlab-restart (deleted)"
    {
        return None;
    }
    // SAFETY: inspect the descriptor before accepting ownership. A stale
    // environment variable must never take a descriptor opened by this image.
    if unsafe { libc::fcntl(fd, libc::F_GETFD) } != 0 || unsafe { libc::fcntl(fd, libc::F_GET_SEALS) } != SEALS {
        return None;
    }
    // SAFETY: this is the dedicated inheritable, sealed handoff from prepare_restart.
    Some(unsafe { File::from_raw_fd(fd) })
}

#[derive(Serialize, Deserialize)]
pub(in crate::shell) struct Restart {
    session: Session,
    code: Option<String>,
    browser: guest::ScrollPositions,
    home: Option<crate::home::Position>,
    models: Option<crate::local_models::Position>,
    activity: Option<i32>,
}

impl Restart {
    pub(in crate::shell) fn load(base: &str) -> Option<(hub::Binding, Self)> {
        let fd = std::env::var("SUPERLAB_RESTART_FD").ok()?.parse().ok()?;
        hub::Binding::read_restart(base, inherited(fd)?)
    }
}

impl Shell {
    fn restart_snapshot(&mut self) -> Restart {
        let visible = |page| self.route.page == page || self.other_page() == Some(page);
        let home = visible(Page::Home).then(|| self.screens.home.position());
        let models = visible(Page::LocalModels).then(|| self.screens.local_models.position());
        let activity = visible(Page::Activity).then(|| self.screens.activity.position());
        Restart {
            session: self.session(true),
            code: self.host.code_route(),
            browser: self.host.browser_positions(),
            home,
            models,
            activity,
        }
    }

    pub fn save_for_restart(&mut self) -> bool {
        let Some(binding) = self.binding else { return false };
        if self.login.is_some() || self.resuming || self.worker.expired() || !binding.current(&self.root) {
            return false;
        }
        let Some(file) = create() else { return false };
        if !self.host.browser.flush() {
            return false;
        }
        let snapshot = self.restart_snapshot();
        let result = binding.write_restart(&self.base, &snapshot, &file).and_then(|()| seal(file));
        if let Some(file) = result {
            *HANDOFF.lock().unwrap() = Some(Arc::new(file));
            true
        } else {
            self.cancel_snapshot(snapshot.session);
            false
        }
    }

    // The normal quit path moves reports out of the screens. Put exactly
    // those fields back on failure, without resetting live requests or edits.
    fn cancel_snapshot(&mut self, session: Session) {
        fn cancel(s: &mut Shell, last: Last) {
            match last {
                Last::Fleet(saved) => s.screens.fleet.cancel_save(*saved),
                Last::Ai(saved) => s.screens.ai.cancel_save(*saved),
                Last::Storage(saved) => s.screens.storage.cancel_save(saved),
                Last::Backups(saved) => s.screens.backups.cancel_save(saved),
                Last::Maintenance(saved) => s.screens.maintenance.cancel_save(saved),
                Last::Forge(saved) => s.screens.forge.cancel_save(saved),
                _ => {}
            }
        }
        match session {
            Session::Single(page) => cancel(self, *page),
            Session::Split { panes, .. } => {
                let [active, other] = *panes;
                cancel(self, active);
                self.with_other(|s| cancel(s, other));
            }
        }
    }

    pub(in crate::shell) fn restore_restart(&mut self, binding: hub::Binding, restart: Restart) {
        self.restore(binding, restart.session);
        if let Some(home) = restart.home {
            self.screens.home.restore_position(home);
        }
        if let Some(models) = restart.models {
            self.screens.local_models.selected = self.settings.model_server().cloned();
            self.screens.local_models.restore_position(models);
        }
        if let Some(scroll) = restart.activity {
            self.screens.activity.restore_position(scroll);
        }
        if Page::Code.enabled()
            && let Some(code) = restart.code
        {
            self.host.restore_code_route(self.settings.code_origin(), &code);
        }
        self.host.restart_scroll = restart.browser;
        self.with_other(Self::sync_visibility);
        self.sync_visibility();
        self.refresh_restored(true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    #[test]
    fn sealed_restart_handoff_crosses_exec_once() {
        if std::env::var_os("SUPERLAB_TEST_HANDOFF").is_some() {
            let fd = std::env::var("SUPERLAB_RESTART_FD").unwrap().parse().unwrap();
            let mut file = inherited(fd).unwrap();
            let mut text = String::new();
            file.read_to_string(&mut text).unwrap();
            assert_eq!(text, "handoff");
            assert!(file.write_all(b"changed").is_err());
            drop(file);
            assert!(inherited(fd).is_none());
            return;
        }

        let mut file = create().unwrap();
        file.write_all(b"handoff").unwrap();
        let file = seal(file).unwrap();
        assert!(inherited(file.as_raw_fd()).is_none());
        *HANDOFF.lock().unwrap() = Some(Arc::new(file));
        let mut command = Command::new(std::env::current_exe().unwrap());
        command.arg("sealed_restart_handoff_crosses_exec_once").env("SUPERLAB_TEST_HANDOFF", "1");
        prepare_restart(&mut command);
        let result = command.output().unwrap();
        HANDOFF.lock().unwrap().take();
        assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stdout));
        assert!(String::from_utf8_lossy(&result.stdout).contains("1 passed"));
    }

    #[test]
    fn restart_keeps_local_models_and_home_without_changing_normal_quit() {
        let config = Config { root: std::env::temp_dir(), hub: String::new(), code: None, bots: None, stdin: false };
        let mut shell = Shell::new(config, Arc::new(|_| true));
        mods::activate(None);
        shell.route = Page::LocalModels.into();
        shell.screens.local_models.enter("model=sample");
        let single = shell.restart_snapshot();
        assert!(
            matches!(single.session, Session::Single(last) if matches!(*last, Last::Page(ref id) if id == "local-models"))
        );
        assert!(matches!(shell.session(false), Session::Single(last) if matches!(*last, Last::Ai(_))));
        shell.panes.other = Some(panes::Pane::new(Page::Home));
        shell.panes.ratio = Some(603);
        shell.panes.right = true;
        shell.screens.home.enter("tab=pinned");
        let bytes = serde_json::to_vec(&shell.restart_snapshot()).unwrap();
        let restart: Restart = serde_json::from_slice(&bytes).unwrap();
        shell.panes = Default::default();
        shell.screens = Default::default();
        shell.restore_session(restart.session);
        shell.screens.home.restore_position(restart.home.unwrap());
        shell.screens.local_models.restore_position(restart.models.unwrap());
        assert_eq!(shell.route.page, Page::LocalModels);
        assert_eq!(shell.other_page(), Some(Page::Home));
        assert!(shell.panes.right && shell.screens.home.pinned);
        assert_eq!(shell.panes.ratio, Some(603));
        assert_eq!(serde_json::to_value(shell.screens.local_models.position()).unwrap()["filter"], "sample");
    }

    #[test]
    fn failed_restart_returns_both_live_fleet_reports() {
        let config = Config { root: std::env::temp_dir(), hub: String::new(), code: None, bots: None, stdin: false };
        let mut shell = Shell::new(config, Arc::new(|_| true));
        shell.panes.other = Some(panes::Pane::new(Page::Workloads));
        shell.sync_fleet_views();
        let fleet = |at| {
            serde_json::from_value(serde_json::json!({
                "status":{"generated_at":at,"hosts":[],"guests":[],"storage":[],"alerts":[]}
            }))
            .unwrap()
        };
        shell.screens.fleet.data = Some(Ok(fleet(1)));
        shell.panes.fleet.as_mut().unwrap().data = Some(Ok(fleet(2)));
        let snapshot = shell.restart_snapshot();
        assert!(shell.screens.fleet.data.is_none());
        shell.cancel_snapshot(snapshot.session);
        let generation = |v: &crate::view::View| v.data.as_ref().unwrap().as_ref().ok().unwrap().status.generated_at;
        assert_eq!(generation(&shell.screens.fleet), 1);
        assert_eq!(generation(shell.panes.fleet.as_deref().unwrap()), 2);
        assert!(!shell.screens.fleet.cached);
    }
}
