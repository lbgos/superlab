use super::{Duration, Input, Instant, Job, Proof, Scope, Shell};
use crate::{
    hub::power::Target,
    maintenance::layout::{Controls, area, now, reauth},
    paint::*,
    ui::Area,
};
use serde_json::Value;

mod api;
mod draw;
mod guest;
use api::{History, Operation, Preview};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Action {
    Cancel,
    Confirm,
}

enum Phase {
    Checking,
    Review(Box<Preview>),
    Sending(Box<Preview>),
    Running(u64),
    Unconfirmed(History),
    Finished(&'static str, String, u32),
}

enum FollowUp {
    None,
    Reauthenticate,
    ReadHistory,
}

pub(super) struct Shutdown {
    pub scope: Scope,
    target: Target,
    phase: Phase,
    typed: String,
    verified: bool,
    controls: Controls<Action>,
    cancel: Area,
    wake: Option<Instant>,
    deadline_us: Option<u64>,
}

impl Shell {
    pub(super) fn start_shutdown(&mut self, (target, verb): (Target, crate::view::guest_power::Verb)) {
        if target.vmid.is_some() {
            let data = serde_json::json!({"target":target.id,"action":verb});
            if let Some(flight) = self.screens.fleet.power_row.pending.get(&target.id) {
                self.worker.send(&flight.scope, Job::Request("POST", api::PREVIEW.into(), data));
            }
            self.redraw = true;
            return;
        }
        let review = Shutdown::new(target);
        self.worker.send(&review.scope, api::preview(&review.target));
        self.shutdown = Some(review);
    }

    pub(super) fn shutdown_action(&mut self, action: Action) {
        let Some(review) = &mut self.shutdown else { return };
        match action {
            Action::Cancel if !matches!(review.phase, Phase::Sending(_)) => {
                let refresh = matches!(review.phase, Phase::Running(_) | Phase::Unconfirmed(_) | Phase::Finished(..));
                self.shutdown = None;
                self.focus(false);
                if refresh {
                    self.refresh();
                }
            }
            Action::Confirm => {
                if let Some(job) = review.confirm() {
                    self.worker.send(&review.scope, job);
                    self.focus(false);
                }
            }
            _ => {}
        }
    }

    pub(super) fn shutdown_reply(&mut self, path: String, status: u16, body: Value) {
        let Some(review) = &mut self.shutdown else { return };
        match review.reply(&path, status, body) {
            FollowUp::Reauthenticate => {
                // Never hand shutdown payloads to the automatic retry path.
                self.proof = Some(Proof::new(&self.base, path, Value::Null, Value::Null));
                self.focus(true);
            }
            FollowUp::ReadHistory => {
                self.worker.send(&review.scope, Job::Request("GET", api::HISTORY.into(), Value::Null));
            }
            FollowUp::None => {
                if self.slow_polls && matches!(review.phase, Phase::Running(_)) {
                    review.wake = Some(Instant::now() + super::BACKGROUND_POWER);
                }
                let ready = review.ready();
                self.focus(ready);
            }
        }
    }

    pub(super) fn operation_wakes(&mut self) -> impl Iterator<Item = &mut Instant> {
        let machine = self.shutdown.as_mut().filter(|r| matches!(r.phase, Phase::Running(_)));
        self.screens
            .fleet
            .power_row
            .pending
            .values_mut()
            .filter_map(|flight| flight.wake.as_mut())
            .chain(machine.and_then(|r| r.wake.as_mut()))
    }

    pub(super) fn shutdown_deadline(&mut self, at: Instant) -> Option<Instant> {
        let review = self.shutdown.as_mut()?;
        if review.wake.is_some_and(|t| t <= at) {
            review.wake = None;
            if let Phase::Running(id) = review.phase {
                self.worker.send(&review.scope, Job::Request("GET", api::operation(id), Value::Null));
            } else if review.expire() {
                self.focus(false);
                self.redraw = true;
                return None;
            }
        }
        review.wake
    }
}

impl Shutdown {
    fn new(target: Target) -> Self {
        Self {
            scope: Scope::default(),
            target,
            phase: Phase::Checking,
            typed: String::new(),
            verified: false,
            controls: Controls::default(),
            cancel: area(0, 0, 0, 0),
            wake: None,
            deadline_us: None,
        }
    }

    pub(super) fn verified(&mut self) -> bool {
        self.verified = true;
        self.ready()
    }

    fn ready(&self) -> bool {
        matches!(&self.phase, Phase::Review(preview) if preview.blockers.is_empty() && preview.expires_at > now())
    }

    fn expire(&mut self) -> bool {
        if let Phase::Review(preview) = &self.phase
            && preview.blockers.is_empty()
        {
            let remaining = preview.expires_at.saturating_sub(now());
            if remaining == 0 {
                self.finish("Preview expired", "Check the target again to get a fresh check.", WARN);
                return true;
            }
            self.wake = Instant::now().checked_add(Duration::from_secs(remaining));
        }
        false
    }

    fn confirm(&mut self) -> Option<Job> {
        let Phase::Review(preview) = &self.phase else { return None };
        let job = preview.execute(&self.typed)?;
        let Phase::Review(preview) = std::mem::replace(&mut self.phase, Phase::Checking) else { unreachable!() };
        self.phase = Phase::Sending(preview);
        self.verified = false;
        self.typed.clear();
        self.controls = Controls::default();
        self.wake = None;
        Some(job)
    }

    fn finish(&mut self, title: &'static str, message: impl Into<String>, ink: u32) {
        self.phase = Phase::Finished(title, message.into(), ink);
        self.controls = Controls::default();
        self.wake = None;
    }

    fn operation(&mut self, body: Value, id: Option<u64>) -> FollowUp {
        if let Some(op) = Operation::parse(body, &self.target, id) {
            match op.state.as_str() {
                "running" => {
                    self.deadline_us = op.deadline_us;
                    self.phase = Phase::Running(op.id);
                    self.wake = Some(Instant::now() + Duration::from_secs(3));
                }
                "accepted" => self.finish("Shutdown accepted", op.detail, MINT),
                "failed" => self.finish("Shutdown failed", op.detail, WARN),
                _ => self.finish("Outcome unknown", op.detail, WARN),
            }
        } else if id.is_none() {
            // Without an operation ID, history is context only. Never poll a guessed ID.
            self.phase = Phase::Unconfirmed(History::Loading);
            return FollowUp::ReadHistory;
        } else {
            self.finish("Outcome unknown", "Status unavailable", WARN);
        }
        FollowUp::None
    }

    // Only an explicit authentication challenge can restore a submitted preview.
    fn reply(&mut self, path: &str, status: u16, body: Value) -> FollowUp {
        match (&self.phase, path) {
            (Phase::Checking, api::PREVIEW) => {
                if status != 200 {
                    self.finish(
                        "Preview unavailable",
                        body["error"].as_str().unwrap_or("The hub could not check this target."),
                        WARN,
                    );
                } else if let Some(preview) = Preview::parse(body, &self.target) {
                    self.phase = Phase::Review(Box::new(preview));
                    self.expire();
                } else {
                    self.finish(
                        "Preview unavailable",
                        "Could not verify the target and its impact. Nothing was sent.",
                        WARN,
                    );
                }
            }
            (Phase::Sending(_), api::EXECUTE) if reauth(status, &body) => {
                let Phase::Sending(preview) = std::mem::replace(&mut self.phase, Phase::Checking) else {
                    unreachable!()
                };
                self.phase = Phase::Review(preview);
                self.expire();
                return FollowUp::Reauthenticate;
            }
            (Phase::Sending(_), api::EXECUTE)
                if matches!(status, 400 | 403 | 404 | 409) && body.get("operation").is_none() =>
            {
                self.finish("Shutdown refused", body["error"].as_str().unwrap_or("Check the target again."), WARN);
            }
            (Phase::Sending(_), api::EXECUTE) => {
                return self.operation(if matches!(status, 202 | 409) { body } else { Value::Null }, None);
            }
            (Phase::Running(id), _) if path == api::operation(*id) => {
                return self.operation(if status == 200 { body } else { Value::Null }, Some(*id));
            }
            (Phase::Unconfirmed(History::Loading), api::HISTORY) => {
                self.phase = Phase::Unconfirmed(History::parse(status, body, &self.target));
            }
            _ => {}
        }
        FollowUp::None
    }

    pub(super) fn hit(&self, (x, y): (i32, i32)) -> Option<Action> {
        if self.cancel.contains(x, y) && !matches!(self.phase, Phase::Sending(_)) {
            Some(Action::Cancel)
        } else {
            self.controls.hit(x, y)
        }
    }

    pub(super) fn input(&mut self, event: Input) -> Option<Action> {
        match event {
            Input::Escape => return Some(Action::Cancel),
            Input::Enter => {}
            Input::Text(text) if self.ready() => {
                if text.bytes().all(|c| c.is_ascii_graphic()) && self.typed.len() + text.len() <= 256 {
                    self.typed.push_str(&text);
                }
            }
            Input::Backspace => {
                self.typed.pop();
            }
            Input::Delete => self.typed.clear(),
            _ => {
                self.controls.input(event);
            }
        }
        None
    }
}

#[cfg(test)]
mod tests;
