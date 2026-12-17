use super::*;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
pub(crate) struct Saved {
    report: Option<Report>,
    generated_at: u64,
    list: bool,
    attention: bool,
    sort: Sort,
    focus: Option<Group>,
    opened: HashSet<Group>,
    before: Option<HashSet<Group>>,
    drawer: Option<String>,
    scroll: i32,
    detail: i32,
}

impl crate::shell::restore::Valid for Saved {
    fn valid(&self) -> bool {
        use crate::shell::restore::offset;
        offset(self.scroll) && offset(self.detail)
    }
}

impl Storage {
    pub(crate) fn cancel_save(&mut self, saved: Saved) {
        self.report = saved.report;
        self.focus = saved.focus;
        self.opened = saved.opened;
        self.before = saved.before;
        self.drawer = saved.drawer;
    }

    pub fn save(&mut self) -> Saved {
        Saved {
            report: self.report.take(),
            generated_at: self.page.generated_at,
            list: self.list,
            attention: self.attention,
            sort: self.sort,
            focus: self.focus.take(),
            opened: std::mem::take(&mut self.opened),
            before: self.before.take(),
            drawer: self.drawer.take(),
            scroll: self.page.scroll,
            detail: self.detail.scroll,
        }
    }

    pub fn restore(&mut self, saved: Saved) {
        self.list = saved.list;
        self.attention = saved.attention;
        self.sort = saved.sort;
        self.opened = saved.opened;
        self.before = saved.before;
        self.focus = saved.focus;
        self.drawer = saved.drawer;
        if let Some(report) = saved.report {
            self.model = report.clone().into();
            self.report = Some(report);
            self.page.restore(saved.generated_at, saved.scroll);
            self.detail.scroll = saved.detail;
        }
    }
}
