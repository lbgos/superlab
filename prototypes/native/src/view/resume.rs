use super::*;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
pub(crate) struct Saved {
    workloads: bool,
    detail: Option<Detail>,
    filter: Filter,
    memory: bool,
    minutes: u32,
    scroll: i32,
    detail_scroll: i32,
    data: Option<Fleet>,
}

impl crate::shell::restore::Valid for Saved {
    fn valid(&self) -> bool {
        use crate::shell::restore::offset;
        offset(self.scroll)
            && offset(self.detail_scroll)
            && matches!(self.minutes, 60 | 360 | 1440)
            && !matches!(self.detail, Some(Detail::Group(i,_)) if i >= workloads::GROUPS.len())
            && self.data.as_ref().and_then(|d| d.history.as_ref()).is_none_or(crate::hub::History::valid)
    }
}

impl View {
    pub(crate) fn cancel_save(&mut self, saved: Saved) {
        self.detail = saved.detail;
        if let Some(data) = saved.data {
            self.data = Some(Ok(data));
        }
    }

    pub fn save(&mut self) -> Saved {
        Saved {
            workloads: self.page == Page::Workloads,
            detail: self.detail.take(),
            filter: self.filter,
            memory: self.memory,
            minutes: self.minutes,
            scroll: self.scroll,
            detail_scroll: self.detail_scroll,
            data: self.data.take_if(|data| data.is_ok()).and_then(Result::ok),
        }
    }

    pub fn restore(&mut self, saved: Saved) {
        self.page = if saved.workloads { Page::Workloads } else { Page::Hosts };
        self.detail = saved.detail;
        self.filter = saved.filter;
        self.memory = saved.memory;
        self.minutes = saved.minutes;
        self.scroll = saved.scroll;
        self.detail_scroll = saved.detail_scroll;
        self.data = saved.data.map(Ok);
        self.cached = self.data.is_some();
        self.reconcile();
    }

    pub fn reconcile(&mut self) {
        if let Some(Ok(fleet)) = &mut self.data {
            fleet.power.reconcile_interruptions(&mut fleet.status);
            self.power_row.restore_active(fleet);
        }
        self.learn();
        let Some(Ok(fleet)) = &self.data else { return };
        let s = &fleet.status;
        self.detail = self.detail.take().filter(|detail| match detail {
            Detail::Alerts => !s.alerts.is_empty(),
            Detail::Host(id) => s.hosts.iter().any(|h| h.id == *id),
            Detail::Guest { host, vmid, .. } => {
                s.hosts.iter().any(|h| h.id == *host && s.guests_on(h).any(|g| g.vmid == Some(*vmid)))
            }
            Detail::Pool(id, name) => {
                s.hosts.iter().any(|h| h.id == *id) && s.storage.iter().any(|p| p.host == *id && p.name == *name)
            }
            Detail::Group(id, filter) => s.hosts.iter().any(|h| {
                s.guests_on(h).any(|g| workloads::classify(g) == *id && self.power_row.in_filter(fleet, h, g, *filter))
            }),
        });
    }
}
