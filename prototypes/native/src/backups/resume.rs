use super::*;

#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct Saved {
    report: Option<Report>,
    generated_at: u64,
    expanded: Option<String>,
    scroll: i32,
}

impl crate::shell::restore::Valid for Saved {
    fn valid(&self) -> bool {
        use crate::shell::restore::offset;
        offset(self.scroll)
    }
}

impl Backups {
    pub(crate) fn cancel_save(&mut self, saved: Saved) {
        self.report = saved.report;
        self.expanded = saved.expanded;
    }

    pub fn save(&mut self) -> Saved {
        Saved {
            report: self.report.take(),
            generated_at: self.page.generated_at,
            expanded: self.expanded.take(),
            scroll: self.page.scroll,
        }
    }

    pub fn restore(&mut self, saved: Saved) {
        self.expanded = saved.expanded;
        if let Some(report) = saved.report {
            self.model = report.clone().into();
            self.report = Some(report);
            self.page.restore(saved.generated_at, saved.scroll);
        }
    }
}
