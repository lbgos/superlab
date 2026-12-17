//! Local hints only add exclusions. A stale or ambiguous placement can never grant permission.
use super::{Assessment, HostKind, Kind, PowerTarget, Protected, Settings, Target};
use crate::status::Monitor;
use std::{collections::HashSet, fs};

pub(super) struct Local {
    ids: HashSet<u32>,
    name: Option<String>,
}

impl Local {
    pub(super) fn detect(settings: &Settings) -> Self {
        let mount = fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
        let hostname = fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
        let labels = settings.hosts.iter().filter(|h| matches!(h.target, Target::Local)).map(|h| h.id.as_str());
        Self::from_hints(labels, &mount, &hostname)
    }

    pub(super) fn from_hints<'a>(labels: impl Iterator<Item = &'a str>, mount: &str, hostname: &str) -> Self {
        let mut ids = HashSet::new();
        let mut add = |s: &str| {
            if let Ok(id @ 100..=999_999_999) = s.parse::<u32>() {
                ids.insert(id);
            }
        };
        for label in labels {
            if let Some(id) = label.strip_prefix("ct").or_else(|| label.strip_prefix("vm")) {
                add(id);
            }
        }
        // Root only, never a bind-mounted guest volume. LVM escapes '-' as '--'.
        for line in mount.lines().filter(|line| line.split_whitespace().nth(4) == Some("/")) {
            if let Some((_, fs)) = line.split_once(" - ")
                && let Some(source) = fs.split_whitespace().nth(1)
                && let Some((_, tail)) = source.rsplit_once("-vm--")
                && let Some((id, _)) = tail.split_once("--disk--")
            {
                add(id);
            }
        }
        let name = hostname.trim().split('.').next().filter(|n| super::host_id(n)).map(str::to_owned);
        Self { ids, name }
    }

    fn matches(&self, vmid: u32, name: Option<&str>) -> bool {
        self.ids.contains(&vmid)
            || self.name.as_deref().is_some_and(|local| name.is_some_and(|n| n.eq_ignore_ascii_case(local)))
    }

    pub(super) fn exclusions(&self, monitor: &Monitor, configured: &Protected, targets: &[PowerTarget]) -> Protected {
        let mut protected = configured.clone();
        let mut located = HashSet::new();
        let mut name_matches = 0;
        let cache = monitor.cache.read().unwrap_or_else(|p| p.into_inner());
        for (host, entry) in &cache.hosts {
            let Some(report) = &entry.data else { continue };
            if report.kind != HostKind::Proxmox {
                continue;
            }
            for g in &report.guests {
                if self.matches(g.vmid, g.name.as_deref()) {
                    if report.reachable
                        && !entry.stale(crate::now(), monitor.settings.max_age())
                        && g.status == super::GuestStatus::Running
                        && !report.errors.iter().any(|e| matches!(e.section.as_str(), "pve_node" | "pve_resources"))
                    {
                        located.insert(g.vmid);
                        name_matches += 1;
                    }
                    if !protected.hosts.contains(host) {
                        protected.hosts.push(host.clone());
                    }
                    if !protected.guests.contains(&g.id) {
                        protected.guests.push(g.id.clone());
                    }
                }
            }
        }
        // If local data says we are a guest, an unavailable or inconsistent placement
        // must not turn a missing host exclusion into a power-off permission.
        let placed = if self.ids.is_empty() { name_matches == 1 } else { self.ids.is_subset(&located) };
        if !placed {
            // A different numeric VMID rules a guest out. A different Proxmox label
            // cannot do that when the kernel hostname is our only hint.
            for target in targets {
                let view = &target.view;
                if let Some(id) = view.vmid
                    && (self.ids.is_empty() || self.matches(id, Some(&view.name)))
                    && !protected.guests.contains(&view.id)
                {
                    protected.guests.push(view.id.clone());
                }
            }
            for host in &monitor.settings.hosts {
                if host.kind == HostKind::Proxmox && !protected.hosts.contains(&host.id) {
                    protected.hosts.push(host.id.clone());
                }
            }
        }
        protected
    }

    pub(super) fn blocks(&self, t: &PowerTarget, assessment: &Assessment) -> bool {
        if self.ids.is_empty() && self.name.is_none() {
            return true;
        }
        match t.view.kind {
            Kind::Machine => {
                self.name.as_ref().is_some_and(|name| t.view.name.eq_ignore_ascii_case(name))
                    || assessment.guests.iter().any(|g| self.matches(g.vmid, g.name.as_deref()))
            }
            _ => t.view.vmid.is_some_and(|id| self.matches(id, Some(&t.view.name))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn root_and_local_label_are_independent_and_conflicts_only_add_exclusions() {
        let root = "1 2 3:4 / / rw - ext4 /dev/mapper/pve-vm--726--disk--0 rw\n1 2 3:4 / /mnt rw - ext4 /dev/mapper/pve-vm--999--disk--0 rw";
        let local = Local::from_hints(["ct727"].into_iter(), root, "mirror.lan\n");
        assert!(local.matches(726, None));
        assert!(local.matches(727, None));
        assert!(local.matches(300, Some("mirror")));
        assert!(!local.matches(999, None));
    }
}
