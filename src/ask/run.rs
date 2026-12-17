//! The HTTP request owns the session slot and the running helper. Dropping
//! the handler cancels even a blocking task which Tokio cannot abort.
use std::{
    io::{Read, Write},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex, mpsc},
    time::{Duration, Instant},
};

use super::Service;
use anyhow::{Context, Result, ensure};

#[derive(Default)]
struct State {
    cancelled: bool,
    child: Option<Child>,
}

pub(super) struct Run {
    pub deadline: Instant,
    state: Mutex<State>,
}

pub(super) struct Slot {
    service: Arc<Service>,
    key: Vec<u8>,
    pub run: Arc<Run>,
}

impl Slot {
    pub fn acquire(service: &Arc<Service>, key: &[u8]) -> Option<Self> {
        let mut active = service.active.lock().unwrap_or_else(|e| e.into_inner());
        if active.len() >= 4 || !active.insert(key.to_vec()) {
            return None;
        }
        let deadline = Instant::now() + Duration::from_secs(if service.config.reading { 19 } else { 9 });
        Some(Self {
            service: service.clone(),
            key: key.to_vec(),
            run: Arc::new(Run { deadline, state: Mutex::default() }),
        })
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.run.cancel();
        self.service.active.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.key);
    }
}

impl Run {
    fn cancel(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.cancelled = true;
        if let Some(mut child) = state.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    pub fn execute(&self, mut cmd: Command, input: &[u8], seconds: u64) -> Result<Vec<u8>> {
        let deadline = self.deadline.min(Instant::now() + Duration::from_secs(seconds + 1));
        let (mut stdin, mut stdout) = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            ensure!(!state.cancelled && Instant::now() < deadline, "question cancelled");
            let child =
                state.child.insert(cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?);
            (child.stdin.take().context("stdin")?, child.stdout.take().context("stdout")?)
        };
        let (tx, rx) = mpsc::channel();
        let input = input.to_vec();
        std::thread::spawn(move || {
            let result = stdin.write_all(&input).and_then(|()| {
                drop(stdin);
                let mut out = Vec::new();
                (&mut stdout).take(16385).read_to_end(&mut out).map(|_| out)
            });
            let _ = tx.send(result);
        });
        let out = rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))??;
        ensure!(out.len() <= 16384, "oversized reply");
        loop {
            {
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                let child = state.child.as_mut().context("cancelled")?;
                if let Some(status) = child.try_wait()? {
                    state.child.take();
                    ensure!(status.success(), "provider unavailable");
                    return Ok(out);
                }
            }
            ensure!(Instant::now() < deadline, "provider timed out");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn service() -> Arc<Service> {
        Arc::new(Service {
            active: Mutex::default(),
            config: super::super::Config {
                curl: PathBuf::default(),
                header_file: PathBuf::default(),
                reading: true,
                local_only: vec![],
                endpoint: "https://model.invalid".into(),
            },
        })
    }

    #[test]
    fn unwinding_releases_the_slot() {
        let s = service();
        let _ = std::panic::catch_unwind(|| {
            let _slot = Slot::acquire(&s, b"same").unwrap();
            panic!("worker failed");
        });
        assert!(Slot::acquire(&s, b"same").is_some());
    }

    #[test]
    fn second_helper_inherits_remaining_budget_and_is_reaped() {
        let s = service();
        let mut slot = Slot::acquire(&s, b"same").unwrap();
        Arc::get_mut(&mut slot.run).unwrap().deadline = Instant::now() + Duration::from_millis(350);
        slot.run.execute(Command::new("/usr/bin/true"), b"", 7).unwrap();
        let run = slot.run.clone();
        let mut cmd = Command::new("/usr/bin/sleep");
        cmd.arg("10");
        assert!(run.execute(cmd, b"", 9).is_err());
        let id = run.state.lock().unwrap().child.as_ref().unwrap().id();
        drop(slot);
        assert!(!PathBuf::from(format!("/proc/{id}")).exists());
        assert!(Slot::acquire(&s, b"same").is_some());
    }
}
