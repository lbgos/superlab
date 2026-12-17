use super::{Action, Area, Button, Canvas, Target, control};
use crate::paint::{PANEL, SUB, WARN, mix};
use crate::shell::Scope;
use std::collections::HashMap;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verb {
    Start,
    Shutdown,
    Restart,
    ForceStop,
}

impl Verb {
    pub fn initial(self) -> &'static str {
        if self == Self::Start { "stopped" } else { "running" }
    }

    pub fn progress(self) -> &'static str {
        match self {
            Self::Start => "Starting",
            Self::Restart => "Restarting",
            Self::Shutdown | Self::ForceStop => "Stopping",
        }
    }
}

pub struct Flight {
    pub target: Target,
    pub verb: Verb,
    pub scope: Scope,
    pub operation: Option<u64>,
    pub deadline_us: Option<u64>,
    pub wake: Option<Instant>,
}

pub enum Until {
    Reading(u64),
    Refused { verb: Verb, locked: bool, at: u64 },
    Slot,
}

#[derive(Default)]
pub struct Row {
    pub armed: Option<(Target, Instant)>,
    pub pending: HashMap<String, Flight>,
    pub messages: HashMap<String, (Target, String, Until)>,
}

impl Row {
    pub fn press(&mut self, target: &Target, verb: Verb, at: Instant) -> bool {
        let armed = self.armed.take();
        if self.pending.contains_key(&target.id) || self.pending.len() >= 4 {
            return false;
        }
        self.messages.remove(&target.id);
        if verb == Verb::ForceStop && !armed.is_some_and(|(t, until)| t == *target && until > at) {
            self.armed = Some((target.clone(), at + Duration::from_secs(2)));
            return false;
        }
        self.pending.insert(
            target.id.clone(),
            Flight {
                target: target.clone(),
                verb,
                scope: Scope::default(),
                operation: None,
                deadline_us: None,
                wake: None,
            },
        );
        true
    }

    pub fn restore_active(&mut self, fleet: &crate::hub::Fleet) {
        self.messages.retain(|_, (target, _, until)| {
            let Some(host) = fleet.status.hosts.iter().find(|h| h.id == target.host) else { return false };
            let Some(report) = host.fresh() else { return true };
            let Some(guest) = fleet.status.guests_on(host).find(|g| g.vmid == target.vmid) else { return false };
            if fleet.power.target(host, Some(guest)) != Some(target) {
                return false;
            }
            let state = guest.state(host);
            let newer = |at| report.collected_us.is_some_and(|us| us > at);
            match until {
                Until::Reading(at) => !(newer(*at) && matches!(state, "running" | "stopped" | "paused" | "missing")),
                Until::Refused { verb, locked, at } => {
                    state == verb.initial() && !(*locked && newer(*at) && !guest.locked)
                }
                Until::Slot => !fleet.power.guest_available(target),
            }
        });
        for op in &fleet.power.active {
            if op.id == 0 || self.pending.contains_key(&op.target) {
                continue;
            }
            let target = fleet.status.hosts.iter().find_map(|h| {
                fleet
                    .status
                    .guests_on(h)
                    .filter_map(|g| fleet.power.target(h, Some(g)))
                    .find(|t| t.id == op.target && t.kind == op.kind)
            });
            if let Some(target) = target {
                self.messages.remove(&target.id);
                self.pending.insert(
                    target.id.clone(),
                    Flight {
                        target: target.clone(),
                        verb: op.action,
                        scope: Scope::default(),
                        operation: Some(op.id),
                        deadline_us: op.deadline_us,
                        wake: Some(Instant::now()),
                    },
                );
            }
        }
    }

    // A filtered Workloads drawer must retain the row while Fleet reports an
    // in-progress state as unknown, including on a reload.
    pub(super) fn in_filter(
        &self,
        fleet: &crate::hub::Fleet,
        host: &crate::hub::Host,
        guest: &crate::hub::Guest,
        filter: super::Filter,
    ) -> bool {
        if filter.matches(guest.state(host)) {
            return true;
        }
        fleet
            .power
            .target(host, Some(guest))
            .and_then(|target| self.pending.get(&target.id))
            .is_some_and(|flight| filter.matches(flight.verb.initial()))
    }

    pub fn note(&self, target: &Target) -> Option<&str> {
        self.messages.get(&target.id).filter(|(t, _, _)| t == target).map(|(_, text, _)| text.as_str())
    }

    pub fn progress(&self, target: &Target) -> Option<&'static str> {
        let flight = self.pending.get(&target.id).filter(|f| f.target == *target)?;
        Some(if flight.operation.is_none() { "Waiting" } else { flight.verb.progress() })
    }

    pub(super) fn draw(
        &self,
        c: &mut Canvas,
        buttons: &mut Vec<Button>,
        area: Area,
        target: &Target,
        state: &str,
        enabled: bool,
    ) {
        let Area { x, y, w, .. } = area;
        if let Some(flight) = self.pending.get(&target.id) {
            if let Some(end) = flight.deadline_us {
                let remaining = end.div_ceil(1_000_000).saturating_sub(crate::maintenance::layout::now());
                c.text(x, y + 17, 13, SUB, &format!("Deadline in {remaining}s"), w);
            }
            return;
        }
        let armed = self.armed.as_ref().is_some_and(|(t, until)| t == target && *until > Instant::now());
        let choices: &[(&str, Verb)] = match state {
            "running" => &[
                ("Shut down", Verb::Shutdown),
                ("Restart", Verb::Restart),
                (if armed { "Press again" } else { "Force stop" }, Verb::ForceStop),
            ],
            "stopped" => &[("Start", Verb::Start)],
            _ => &[],
        };
        let width = (w / choices.len().max(1) as i32).min(100);
        for (i, &(label, verb)) in choices.iter().enumerate() {
            let a = Area { x: x + i as i32 * width, y, w: width - 4, h: 24 };
            let active = enabled && self.pending.len() < 4;
            let ink = if !active {
                mix(PANEL, SUB, 0.6)
            } else if verb == Verb::ForceStop {
                WARN
            } else {
                SUB
            };
            c.rounded(a.x, y, a.w, a.h, 6, mix(PANEL, ink, 0.09));
            c.text(a.x + (a.w - c.measure(13, label)) / 2, y + 17, 13, ink, label, a.w);
            if active {
                let action = if verb == Verb::Shutdown {
                    Action::Shutdown(target.clone())
                } else {
                    Action::Guest(target.clone(), verb)
                };
                control(c, buttons, a, action);
            }
        }
        if let Some(message) = self.note(target) {
            let tone = if message == "Restarted" { crate::paint::MINT } else { WARN };
            super::fit(c, x, y + 42, 13, tone, message, w);
        }
    }
}
