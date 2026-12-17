use super::{Duration, Instant, Job, Operation, Preview, Proof, Shell, Value, api, reauth};
use crate::{
    local_models::server,
    shell::mods::Page,
    view::guest_power::{Until, Verb},
};

impl Shell {
    pub(crate) fn start_model_server(&mut self, target: super::Target) {
        let view = &mut self.screens.fleet;
        if server::Server::read(view, self.settings.model_server()).start.as_ref() == Some(&target)
            && view.power_row.press(&target, Verb::Start, Instant::now())
        {
            self.start_shutdown((target, Verb::Start));
        }
    }

    pub(crate) fn power_deadline(&mut self, at: Instant) -> Option<Instant> {
        let models = self.route.page == Page::LocalModels && self.login.is_none();
        if !self.fleet() && !models {
            return None;
        }
        let row = &mut self.screens.fleet.power_row;
        if row.armed.as_ref().is_some_and(|(_, end)| *end <= at) {
            row.armed = None;
            self.redraw = true;
        }
        let mut next = row.armed.as_ref().map(|(_, end)| *end);
        for flight in row.pending.values_mut() {
            if models && !self.settings.model_server().is_some_and(|g| g.matches(&flight.target)) {
                continue;
            }
            if let (Some(id), Some(wake)) = (flight.operation, flight.wake) {
                if wake <= at {
                    flight.wake = None;
                    self.worker.send(&flight.scope, Job::Request("GET", api::operation(id), Value::Null));
                } else {
                    next = Some(next.map_or(wake, |t| t.min(wake)));
                }
            }
        }
        next
    }

    pub(crate) fn guest_reply(&mut self, id: &str, path: &str, code: u16, body: Value) {
        let offline = self.model_outage();
        let view = &mut self.screens.fleet;
        let row = &mut view.power_row;
        let Some(flight) = row.pending.get_mut(id) else { return };
        let target = flight.target.clone();
        let verb = flight.verb;
        let mut finished_us = None;
        let mut observed = None;
        let mut refused = path == api::PREVIEW;
        let note = if path == api::PREVIEW {
            let selected = if self.route.page == Page::LocalModels {
                offline && verb == Verb::Start && self.settings.model_server().is_some_and(|g| g.matches(&target))
            } else {
                view.detail.is_some()
            };
            let current = matches!(&view.data, Some(Ok(f)) if !view.cached && selected && f.power.current(&target,&f.status,verb.initial()));
            if code == 200
                && current
                && let Some(plan) = Preview::guest(body.clone(), &target, verb)
            {
                if let Some(reason) = plan.blockers.first() {
                    Some(reason.message.clone())
                } else if let Some(Job::Request(method, path, mut data)) = plan.execute(&target.id) {
                    data["action"] = serde_json::json!(verb);
                    self.worker.send(&flight.scope, Job::Request(method, path, data));
                    return;
                } else {
                    Some("Preview expired".into())
                }
            } else {
                Some(body["error"].as_str().unwrap_or("Guest unavailable").into())
            }
        } else if path == api::EXECUTE && reauth(code, &body) {
            row.pending.remove(id);
            if self.proof.is_none() {
                self.proof = Some(Proof::new(&self.base, path.into(), Value::Null, body));
                self.focus(true);
            }
            return;
        } else if let Some(op) = guest_operation(path, code, body.clone(), &target, verb) {
            if op.state == "running" {
                flight.operation = Some(op.id);
                flight.deadline_us = op.deadline_us;
                let interval = if self.slow_polls { crate::shell::BACKGROUND_POWER } else { Duration::from_secs(1) };
                flight.wake = Some(Instant::now() + interval);
                return;
            }
            finished_us = op.finished_us;
            observed = op.guest_status.filter(|s| matches!(s.as_str(), "running" | "stopped" | "paused" | "missing"));
            match op.state.as_str() {
                "accepted"
                    if verb == Verb::Restart && observed.as_deref() == Some("running") && op.detail == "Restarted" =>
                {
                    Some(op.detail)
                }
                "accepted" if observed.is_some() => None,
                _ => Some(op.detail),
            }
        } else if matches!(code, 400 | 403 | 404 | 409 | 429) && path == api::EXECUTE {
            refused = true;
            Some(body["error"].as_str().unwrap_or("Refused").into())
        } else {
            Some("Outcome unknown".into())
        };
        row.pending.remove(id);
        if !refused && let Some(Ok(f)) = &mut view.data {
            target.apply_outcome(&mut f.status, finished_us, observed);
        }
        if let Some(reason) = note {
            let last = view
                .data
                .as_ref()
                .and_then(|data| data.as_ref().ok())
                .and_then(|fleet| fleet.status.hosts.iter().find(|h| h.id == target.host))
                .and_then(|h| h.fresh())
                .and_then(|r| r.collected_us);
            let until = if !refused {
                Until::Reading(finished_us.or(last).unwrap_or_default())
            } else if reason == "Busy · another power operation" {
                Until::Slot
            } else {
                let locked = body["blockers"][0]["code"] == "locked" || reason.starts_with("Locked ·");
                Until::Refused { verb, locked, at: last.unwrap_or_default() }
            };
            row.messages.insert(id.to_owned(), (target, reason, until));
        }
        if self.slow_polls {
            if self.fleet() || offline {
                self.refresh_at.get_or_insert_with(|| Instant::now() + crate::shell::BACKGROUND_FLEET);
            }
        } else {
            if offline {
                self.refresh_at = Some(Instant::now());
            }
            self.refresh();
        }
    }
}

fn guest_operation(path: &str, code: u16, body: Value, target: &super::Target, verb: Verb) -> Option<Operation> {
    let id = match (path, code) {
        (api::EXECUTE, 202 | 409) => None,
        (_, 200) => Some(path.strip_prefix("/api/power/operations/")?.parse().ok()?),
        _ => return None,
    };
    Operation::parse(body, target, id).filter(|op| op.action == Some(verb))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        hub::Fleet,
        shell::{Config, route::Page},
    };
    use serde_json::json;
    use std::sync::Arc;

    fn test_shell() -> Shell {
        let config = Config {
            root: std::env::temp_dir().join("guest-power-test"),
            hub: String::new(),
            code: None,
            bots: None,
            stdin: false,
        };
        let mut shell = Shell::new(config, Arc::new(|_| true));
        shell.login = None;
        shell
    }

    #[test]
    fn workloads_toggle_preserves_fleet_power_and_visibility_paces_both_timers() {
        use crate::shell::mods;
        let mut shell = test_shell();
        mods::activate(Some(&["jobs".into()]));
        let target = serde_json::from_value(json!({
            "id":"node/100","host":"node","kind":"container","vmid":100,"name":"lab","command":"shutdown"
        }))
        .unwrap();
        let now = Instant::now();
        assert!(shell.screens.fleet.power_row.press(&target, Verb::Restart, now));
        let op =
            json!({"target":"node/100","kind":"container","id":17,"action":"restart","state":"running","detail":""});
        shell.guest_reply("node/100", api::EXECUTE, 202, json!({"operation":op}));
        shell.window_focused = true;
        let original = shell.power_deadline(now).unwrap();
        for enabled in [Some(&[][..]), None] {
            mods::activate(enabled);
            shell.settings.changed_mod = Some(Page::Workloads);
            shell.effects(vec![], false);
            assert_eq!(shell.power_deadline(now), Some(original));
            assert_eq!(shell.screens.fleet.power_row.pending.len(), 1);
        }
        shell.schedule_fleet();
        shell.window_focused = false;
        shell.pace_polls(now);
        assert_eq!(shell.refresh_at, Some(now + Duration::from_secs(60)));
        assert_eq!(shell.power_deadline(now), Some(now + Duration::from_secs(10)));
        shell.pace_polls(now + Duration::from_secs(5));
        assert_eq!(shell.power_deadline(now), Some(now + Duration::from_secs(10)));
        let resume = now + Duration::from_secs(7);
        shell.window_focused = true;
        shell.pace_polls(resume);
        assert_eq!(shell.refresh_at, Some(resume));
        assert_eq!(shell.power_deadline(now), Some(resume));
        // Once dispatched, focus transitions must not create a duplicate.
        assert!(shell.power_deadline(resume).is_none());
        shell.occlude(true);
        shell.pace_polls(resume);
        assert!(shell.power_deadline(resume).is_none());
        shell.guest_reply("node/100", &api::operation(17), 200, op);
        assert!(shell.power_deadline(now).unwrap() >= now + Duration::from_secs(10));
        shell.occlude(false);
        shell.pace_polls(resume);
        assert_eq!(shell.power_deadline(now), Some(resume));
    }

    #[test]
    fn settings_refresh_obeys_visibility_and_leaves_unscheduled_refresh_alone() {
        let mut shell = test_shell();
        shell.route = Page::Settings.into();
        let now = Instant::now();
        shell.pace_polls(now);
        assert_eq!(shell.refresh_at, None);
        shell.schedule_fleet();
        assert!(shell.refresh_at.unwrap() >= now + Duration::from_secs(60));
        shell.window_focused = true;
        shell.pace_polls(now);
        assert_eq!(shell.refresh_at, Some(now));
    }

    #[test]
    fn failures_stay_on_the_requested_row_and_only_newer_samples_supersede_readback() {
        let mut shell = test_shell();
        let target =
            json!({"id":"node/100","host":"node","kind":"container","vmid":100,"name":"lab","command":"shutdown"});
        let guest = json!({"host":"node","kind":"container","vmid":100,"name":"lab","template":false,"stale":false,"status":"stopped"});
        for (state, detail, reported, collected, expected) in [
            ("blocked", "Locked · backup", None, 100_000_001, "running"),
            ("refused", "Power busy", None, 100_000_001, "running"),
            ("blocked", "missing id", None, 100_000_001, "running"),
            ("blocked", "host offline", None, 100_000_001, "running"),
            ("unknown", "legacy restart", None, 100_500_000, "unknown"),
            ("unknown", "legacy restart", None, 101_000_000, "stopped"),
            ("unknown", "Restart unconfirmed", Some("running"), 100_000_001, "running"),
            ("accepted", "Restarted", Some("running"), 100_000_001, "running"),
            ("unknown", "SSH drop", None, 100_000_001, "unknown"),
            ("unknown", "SSH hang", Some("stopped"), 100_000_001, "stopped"),
            ("failed", "does not exist", Some("missing"), 100_000_001, "missing"),
            ("failed", "non-zero exit", Some("stopped"), 100_000_001, "stopped"),
            ("failed", "Guest still stopped", Some("stopped"), 100_000_001, "stopped"),
            ("accepted", "running", Some("running"), 100_000_001, "running"),
            ("accepted", "running", Some("running"), 100_000_003, "stopped"),
        ] {
            let refused = matches!(state, "blocked" | "refused");
            let mut guest = guest.clone();
            if refused {
                guest["status"] = json!("running");
                guest["locked"] = json!(detail.starts_with("Locked"));
            }
            let status=serde_json::from_value(json!({"generated_at":100,"alerts":[],"storage":[],
                "hosts":[{"id":"node","kind":"proxmox","stale":false,"report":{"collected_us":collected}}],
                "guests":[guest,{"host":"node","kind":"vm","vmid":101,"name":"other","template":false,"stale":false,"status":"running"}]
            })).unwrap();
            let power = serde_json::from_value(json!({"busy":false,"targets":[target]})).unwrap();
            let view = &mut shell.screens.fleet;
            view.enter(Page::Hosts, "host=node");
            view.data = Some(Ok(Fleet { status, power, history: None }));
            let selected = serde_json::from_value(target.clone()).unwrap();
            let verb = if refused {
                Verb::Shutdown
            } else if detail.starts_with("Restart") {
                Verb::Restart
            } else {
                Verb::Start
            };
            assert!(view.power_row.press(&selected, verb, Instant::now()));
            if state == "refused" {
                shell.guest_reply("node/100", api::EXECUTE, 409, json!({"error":detail}));
            } else if state == "blocked" {
                shell.guest_reply(
                    "node/100",
                    api::PREVIEW,
                    200,
                    json!({
                        "target":target,"action":verb,"identity":{},"guests":[],"active_jobs":[],"warnings":[],
                        "blockers":[{"code":if detail.starts_with("Locked") {"locked"} else {"inventory_unavailable"},"message":detail}],"confirm_text":"node/100","expires_at":1
                    }),
                );
            } else {
                let mut op =
                    json!({"target":"node/100","kind":"container","id":17,"action":verb,"state":"running","detail":""});
                shell.guest_reply("node/100", api::EXECUTE, 202, json!({"operation":op}));
                assert_eq!(shell.screens.fleet.power_row.progress(&selected), Some(verb.progress()));
                op["state"] = json!(state);
                op["detail"] = json!(detail);
                op["guest_status"] = json!(reported);
                if detail == "legacy restart" {
                    op["finished_at"] = json!(100);
                } else {
                    op["finished_us"] = json!(100_000_002);
                }
                shell.guest_reply("node/100", &api::operation(17), 200, op);
            }
            let view = &shell.screens.fleet;
            let Some(Ok(fleet)) = &view.data else { panic!("missing snapshot") };
            assert_eq!(fleet.status.guests[0].status, expected, "{detail}");
            assert_eq!(fleet.status.guests[1].status, "running");
            assert!(view.power_row.pending.is_empty());
            assert_eq!(
                view.power_row.note(&selected).is_some_and(|s| s.contains(detail)),
                state != "accepted" || detail == "Restarted"
            );
            let view = &mut shell.screens.fleet;
            let Some(Ok(fleet)) = &mut view.data else { unreachable!() };
            fleet.status.guests[0].status = "running".into();
            fleet.status.hosts[0] = serde_json::from_value(
                json!({"id":"node","kind":"proxmox","stale":false,"report":{"collected_us":102_000_000}}),
            )
            .unwrap();
            if refused {
                view.power_row.restore_active(fleet);
                assert_eq!(view.power_row.note(&selected), Some(detail));
                guest["locked"] = json!(false);
                if !detail.starts_with("Locked") {
                    guest["status"] = json!("stopped");
                }
                fleet.status.guests[0] = serde_json::from_value(guest).unwrap();
            }
            view.power_row.restore_active(fleet);
            assert!(view.power_row.note(&selected).is_none(), "{detail} did not clear on a fresh reading");
        }
    }
}
