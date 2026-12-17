use crate::{
    hub::{Guest, power::Target},
    view::View,
};

#[derive(Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) struct GuestRef {
    pub host: String,
    vmid: u32,
    kind: String,
    name: Option<String>,
}

impl GuestRef {
    pub fn from_guest(g: &Guest) -> Option<Self> {
        let kind = g.kind.as_deref()?;
        if g.template || !matches!(kind, "vm" | "container") {
            return None;
        }
        Some(Self { host: g.host.clone(), vmid: g.vmid?, kind: kind.into(), name: g.name.clone() })
    }

    pub(super) fn ram(&self, status: &crate::hub::Status) -> Option<super::MemoryCard> {
        let mut hosts = status.hosts.iter().filter(|h| h.id == self.host && h.kind == "proxmox");
        let host = hosts.next()?;
        let mut guests = status.guests.iter().filter(|g| g.host == self.host && g.vmid == Some(self.vmid));
        let guest = guests.next()?;
        if hosts.next().is_some()
            || guests.next().is_some()
            || Self::from_guest(guest).as_ref() != Some(self)
            || guest.state(host) != "running"
        {
            return None;
        }
        let total = guest.mem_total_bytes?;
        let used = guest.mem_used_bytes?;
        let free = total.checked_sub(used)?;
        (total >= 1 << 20).then(|| super::MemoryCard {
            name: guest.label(),
            used: used >> 20,
            free: free >> 20,
            ..Default::default()
        })
    }

    pub fn matches(&self, target: &Target) -> bool {
        target.host == self.host
            && target.vmid == Some(self.vmid)
            && target.kind == self.kind
            && self.name.as_ref() == Some(&target.name)
    }
}

pub(crate) struct Server {
    pub label: String,
    pub start: Option<Target>,
    pub choose: bool,
}

impl Server {
    pub fn read(view: &View, selected: Option<&GuestRef>) -> Self {
        let Some(selected) = selected else {
            return Self { label: "Server not answering".into(), start: None, choose: true };
        };
        let name = selected
            .name
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("{}/{}", selected.host, selected.vmid));
        let message = |state: &str, choose| Self { label: format!("{name} · {state}"), start: None, choose };
        let missing = || message("Guest no longer in Fleet", true);
        let Some(Ok(fleet)) = &view.data else { return message("State unavailable", false) };
        if view.cached {
            return message("State unavailable", false);
        }
        let mut hosts = fleet.status.hosts.iter().filter(|h| h.id == selected.host && h.kind == "proxmox");
        let Some(host) = hosts.next() else { return missing() };
        if hosts.next().is_some() {
            return message("State unavailable", false);
        }
        if host.error.is_some() {
            return message("Host unreachable", false);
        }
        if host.fresh().is_none() {
            return message("State unavailable", false);
        }
        let mut guests = fleet.status.guests.iter().filter(|g| g.host == host.id && g.vmid == Some(selected.vmid));
        let Some(g) = guests.next() else { return missing() };
        if guests.next().is_some() || GuestRef::from_guest(g).as_ref() != Some(selected) {
            return message("Guest identity changed", true);
        }
        let target = fleet.power.target(host, Some(g));
        if let Some(progress) = target.and_then(|t| view.power_row.progress(t)) {
            return message(progress, false);
        }
        let state = match g.state(host) {
            "running" => "Running · server not answering",
            "stopped" => "Stopped",
            "paused" => "Paused",
            "starting" => "Starting",
            "stopping" => "Stopping",
            _ => "State unavailable",
        };
        let mut server = message(state, false);
        if let Some(t) = target {
            if let Some(note) = view.power_row.note(t) {
                server.label.push_str(" · ");
                server.label.push_str(note);
            }
            if !view.busy && fleet.power.current(t, &fleet.status, "stopped") {
                server.start = Some(t.clone());
            }
        }
        server
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{hub::Fleet, view::guest_power::Verb};
    use serde_json::json;

    fn selected() -> GuestRef {
        GuestRef { host: "birch".into(), vmid: 802, kind: "vm".into(), name: Some("Oak".into()) }
    }

    #[test]
    fn missing_or_reused_guest_needs_a_new_selection() {
        let mut view = fixture("stopped", true, false);
        assert!(Server::read(&view, None).choose);
        let Some(Ok(f)) = &mut view.data else { unreachable!() };
        f.status.guests.clear();
        let server = Server::read(&view, Some(&selected()));
        assert!(server.choose && server.start.is_none());
        assert_eq!(server.label, "Oak · Guest no longer in Fleet");
    }

    fn fixture(state: &str, allowed: bool, down: bool) -> View {
        let mut view = View::default();
        let target = json!({"host":"birch","id":"birch/802","kind":"vm","name":"Oak","vmid":802,"command":"shutdown"});
        let status = serde_json::from_value(json!({
            "generated_at":1, "alerts":[], "storage":[],
            "hosts":[{"id":"birch","kind":"proxmox","stale":down,"error":down.then_some("offline"),"report":{}}],
            "guests":[{"host":"birch","kind":"vm","name":"Oak","vmid":802,"status":state,"template":false,"stale":false}]
        }))
        .unwrap();
        let power = serde_json::from_value(
            json!({"busy":false,"targets":allowed.then_some(target).into_iter().collect::<Vec<_>>()}),
        )
        .unwrap();
        view.data = Some(Ok(Fleet { status, power, history: None }));
        view
    }

    #[test]
    fn ram_requires_a_fresh_running_guest_with_the_selected_identity() {
        let mut view = fixture("running", true, false);
        let Some(Ok(f)) = &mut view.data else { unreachable!() };
        f.status.guests[0].mem_used_bytes = Some(4 << 30);
        f.status.guests[0].mem_total_bytes = Some(16 << 30);
        let card = selected().ram(&f.status).unwrap();
        assert_eq!((card.used, card.free), (4096, 12288));
        f.status.guests[0].stale = true;
        assert!(selected().ram(&f.status).is_none());
        f.status.guests[0].stale = false;
        f.status.guests[0].name = Some("Different".into());
        assert!(selected().ram(&f.status).is_none());
    }

    #[test]
    fn only_a_fresh_stopped_allowed_server_can_start() {
        for (state, allowed, down, label, start) in [
            ("stopped", true, false, "Oak · Stopped", true),
            ("stopped", false, false, "Oak · Stopped", false),
            ("stopped", true, true, "Oak · Host unreachable", false),
            ("running", true, false, "Oak · Running · server not answering", false),
            ("unknown", true, false, "Oak · State unavailable", false),
        ] {
            let server = Server::read(&fixture(state, allowed, down), Some(&selected()));
            assert_eq!(server.label, label);
            assert_eq!(server.start.is_some(), start);
        }
        let mut view = fixture("stopped", true, false);
        let target = Server::read(&view, Some(&selected())).start.unwrap();
        assert!(view.power_row.press(&target, Verb::Start, std::time::Instant::now()));
        view.power_row.pending.get_mut(&target.id).unwrap().operation = Some(7);
        assert_eq!(Server::read(&view, Some(&selected())).label, "Oak · Starting");
        assert!(Server::read(&view, Some(&selected())).start.is_none());
        view.power_row.pending.clear();
        view.cached = true;
        assert!(Server::read(&view, Some(&selected())).start.is_none());
        view.cached = false;
        let Some(Ok(f)) = &mut view.data else { unreachable!() };
        f.status.guests[0].name = Some("Replaced".into());
        assert!(Server::read(&view, Some(&selected())).start.is_none());
    }
}
