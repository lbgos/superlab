//! A speculative Code page has pixels but no input, shell entry or sign-in.
use super::{Bounds, CODE, Command, Event, Host, Viewport};
use crate::ui::Area;
use std::{
    sync::mpsc,
    time::{Duration, Instant},
};

pub(super) enum Warm {
    New,
    Checking { ready: mpsc::Receiver<()>, _cancel: mpsc::Sender<()>, bounds: Bounds },
    Loading(Bounds),
    Done,
}

impl Bounds {
    pub(super) fn viewport(self) -> Viewport {
        Viewport { width: self.width, height: self.height, scale: self.scale }
    }
}

fn secure_redirect(origin: &str, location: &str) -> bool {
    let Some(base) = super::apps::web_url(origin) else { return false };
    base.join(location).is_ok_and(|url| {
        url.scheme() == "https" && url.host() == base.host() && url.username().is_empty() && url.password().is_none()
    })
}

// A cookieless GET keeps absent servers from starting Chromium. A secure
// redirect signals reachability without following it or forwarding credentials.
fn reachable(origin: &str) -> Option<()> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(3)))
        .build()
        .into();
    let mut response = agent.get(format!("{origin}/.well-known/t3/environment")).call().ok()?;
    if response.status().is_redirection() {
        let location = response.headers().get("location")?.to_str().ok()?;
        return secure_redirect(origin, location).then_some(());
    }
    if !response.status().is_success() {
        return None;
    }
    let bytes = response.body_mut().with_config().limit(65536).read_to_vec().ok()?;
    let env: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    (!env["environmentId"].as_str()?.is_empty()).then_some(())
}

impl Host {
    pub fn prepare_code(&mut self, origin: &str, area: Area, scale: f32) {
        let Some(bounds) = Bounds::new(area, scale) else { return };
        self.code_viewport = Some(bounds.viewport());
        if origin != self.apps.code {
            self.set_origins(origin);
        }
        match &mut self.warm {
            Warm::Done => {}
            Warm::New => {
                let wake = self.wake.clone();
                self.warm = Warm::Done;
                if self.apps.code.is_empty() {
                    return;
                }
                let origin = self.apps.code.clone();
                let (tx, rx) = mpsc::channel();
                let (cancel, cancelled) = mpsc::channel();
                self.warm = Warm::Checking { ready: rx, _cancel: cancel, bounds };
                let _ = std::thread::Builder::new().spawn(move || {
                    for delay in [0, 250, 750] {
                        // Entry, logout and address changes drop the sender.
                        if cancelled.recv_timeout(Duration::from_millis(delay)) != Err(mpsc::RecvTimeoutError::Timeout)
                        {
                            return;
                        }
                        if reachable(&origin).is_some() {
                            if tx.send(()).is_ok() {
                                wake();
                            }
                            return;
                        }
                    }
                    trace!("Code warm probe exhausted");
                });
            }
            Warm::Checking { bounds: size, .. } => *size = bounds,
            Warm::Loading(size) if *size != bounds => {
                *size = bounds;
                self.send(CODE, Command::Resize(bounds.viewport()));
            }
            Warm::Loading(_) => {}
        }
    }

    pub(super) fn poll_warm(&mut self) {
        if let Warm::Checking { ready, bounds, .. } = &self.warm {
            match ready.try_recv() {
                Ok(()) => {
                    self.warm = Warm::Loading(*bounds);
                    self.open_app(CODE);
                    self.next_id += 1;
                    self.engine.verifier(self.next_id, &self.apps.code);
                    self.verifier = Some(Verifier::new(self.next_id));
                }
                Err(mpsc::TryRecvError::Disconnected) => self.warm = Warm::Done,
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
    }
}

// Compare two cookie-backed reads in the same partition. The verifier never
// owns pixels or input and never participates in local pairing.
pub(super) struct Verifier {
    pub id: u64,
    phase: Phase,
}

impl Verifier {
    pub(super) fn new(id: u64) -> Self {
        Self { id, phase: Phase::Loading }
    }
}

enum Phase {
    Loading,
    Pinning,
    Ready,
    Checking(Instant),
}

// Coalesce a fast identity check into the first frame. Leave time to draw
// the rail and a native placeholder if the server has not answered by then.
const FIRST_FRAME: Duration = Duration::from_millis(11);
const FALLBACK: Duration = Duration::from_millis(72);

impl Host {
    pub(super) fn close_verifier(&mut self) {
        if let Some(check) = self.verifier.take() {
            self.engine.send(check.id, Command::Close);
        }
    }

    fn verification_started(&self) -> Option<Instant> {
        match self.verifier.as_ref()?.phase {
            Phase::Checking(at) => Some(at),
            _ => None,
        }
    }

    pub fn verifying_code(&self) -> bool {
        self.verification_started().is_some()
    }

    pub fn code_frame_due(&self) -> Option<Instant> {
        Some(self.verification_started()? + FIRST_FRAME)
    }

    pub fn code_fallback_due(&self) -> Option<Instant> {
        Some(self.verification_started()? + FALLBACK)
    }

    pub(super) fn activate_code(&mut self) {
        if let Some(check) = &mut self.verifier
            && matches!(check.phase, Phase::Ready)
            && self.guests[&CODE].frame.is_some()
        {
            check.phase = Phase::Checking(Instant::now());
            self.engine.send(check.id, Command::CheckSession);
        } else {
            self.reload_code();
        }
    }

    fn reload_code(&mut self) {
        // Keep the profile alive while replacing the speculative target.
        // The new guest gets a fresh id, no old frames and no preload script.
        let verifier = self.verifier.take();
        self.open_app(CODE);
        if let Some(check) = verifier {
            self.engine.send(check.id, Command::Close);
        }
    }

    pub(super) fn expire_verifier(&mut self) -> bool {
        if self.code_fallback_due().is_some_and(|at| at <= Instant::now()) {
            self.reload_code();
            return true;
        }
        false
    }

    pub(super) fn verify_event(&mut self, event: Event) -> bool {
        let check = self.verifier.as_mut().unwrap();
        match event {
            Event::State { loading: false, .. } if matches!(check.phase, Phase::Loading) => {
                check.phase = Phase::Pinning;
                self.engine.send(check.id, Command::CheckSession);
            }
            Event::Session { .. } if matches!(check.phase, Phase::Pinning) => check.phase = Phase::Ready,
            Event::Session { .. } if matches!(check.phase, Phase::Checking(_)) => {
                self.close_verifier();
                self.send(CODE, Command::Visible(true));
                self.check_session(CODE);
                return true;
            }
            Event::SessionError | Event::SignedOut | Event::Error(_) => {
                if matches!(check.phase, Phase::Checking(_)) {
                    self.reload_code();
                    return true;
                }
                self.close(CODE);
                self.warm = Warm::Done;
            }
            _ => {}
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::secure_redirect;

    #[test]
    fn only_secure_redirects_to_the_same_host_signal_reachability() {
        let origin = "http://code.example:8080";
        assert!(secure_redirect(origin, "https://code.example/metadata"));
        assert!(!secure_redirect(origin, "http://code.example/"));
        assert!(!secure_redirect(origin, "https://code.example.invalid/"));
        assert!(!secure_redirect(origin, "https://name@code.example/"));
    }
}
