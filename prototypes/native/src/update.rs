//! One background check per configured launch. Older builds are selected only by
//! the owner's explicit action or recovery of a failed first launch.
mod install;
mod release;
pub use install::restart;
pub mod startup;

use crate::shell::{Event, Notify};
use install::{Install, Slot};
pub use release::version;

const EXE: &str = "superlab-native";
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn require(ok: bool) -> Result<()> {
    ok.then_some(()).ok_or_else(|| "unexpected update or installation".into())
}

#[derive(Default)]
pub struct Status {
    pub pending: Option<String>,
    pub failed: bool,
    action: Option<Slot>,
}

impl Status {
    fn changed((slot, next): (Slot, String)) -> Self {
        Self { pending: (next != version()).then_some(next), action: Some(slot), failed: false }
    }

    pub fn undone(&self) -> bool {
        self.pending.is_none()
            && (self.action.as_ref().is_some_and(|s| s.forward) || std::env::var_os("SUPERLAB_RESTORE_SLOT").is_some())
    }

    pub fn label(&self) -> Option<&'static str> {
        self.action.as_ref().map(|slot| if slot.forward { "Roll forward" } else { "Roll back" })
    }

    pub fn exchange(&mut self, notify: Notify) {
        let Some(slot) = self.action.take() else { return };
        let retry = slot.clone();
        let slot_for_retry = slot.clone();
        let pending = self.pending.clone();
        if std::thread::Builder::new()
            .name("rollback".into())
            .spawn(move || {
                let status = match Install::open().and_then(|install| install.exchange(slot)) {
                    Ok(pair) => Self::changed(pair),
                    Err(_) => {
                        trace!("update action failed");
                        Self { pending, failed: true, action: Some(retry) }
                    }
                };
                notify(Event::Update(status));
            })
            .is_err()
        {
            self.failed = true;
            self.action = Some(slot_for_retry);
        }
    }

    pub fn load_offline(&mut self) {
        if url().is_none()
            && self.action.is_none()
            && let Ok(action) = Install::open().and_then(|i| i.offline_action())
        {
            self.action = action;
        }
    }
}

pub fn configured() -> bool {
    url().is_some()
}

fn url() -> Option<String> {
    std::env::var("SUPERLAB_UPDATE_URL").ok().filter(|s| !s.is_empty())
}

fn check(notify: &Notify, url: &str) -> Result<()> {
    let (sha, action, floor) = Install::open()?.current()?;
    if action.is_some() {
        notify(Event::Update(Status { action, ..Status::default() }));
    }
    // A legacy launcher cannot recover a loader failure. It must never arm a trial.
    require(std::env::var("SUPERLAB_LAUNCH_GUARD").as_deref() == Ok("1"))?;
    let (data, revision) = release::download(url, &floor)?;
    let pair = Install::open()?.apply(sha, &data, revision)?;
    trace!("update installed");
    notify(Event::Update(Status::changed(pair)));
    Ok(())
}

pub fn recover() {
    if let Ok(name) = std::env::var("SUPERLAB_RESTORE_SLOT") {
        // Already running the verified previous inode. A read-only or busy
        // installation leaves the trial armed so the next launch can retry.
        let restored = Install::open().and_then(|install| install.recover(&name)).is_ok();
        trace!("update restored durable={restored}");
    }
}

pub fn start(notify: Notify, enabled: bool) {
    let Some(url) = url() else {
        trace!("update checked");
        return;
    };
    if !cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        return;
    }
    let _ = std::thread::Builder::new().name("update".into()).spawn(move || {
        if startup::trusted() {
            if enabled {
                let _ = check(&notify, &url);
            } else if let Ok(Some(action)) = Install::open().and_then(|i| i.offline_action()) {
                notify(Event::Update(Status { action: Some(action), ..Status::default() }));
            }
        }
        trace!("update checked");
    });
}
