use super::*;

#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct Saved {
    workers: bool,
    jobs: Vec<Job>,
    opts: Options,
    job: Option<i64>,
    scroll: i32,
    dialog_scroll: i32,
    received: u64,
}

impl crate::shell::restore::Valid for Saved {
    fn valid(&self) -> bool {
        use crate::shell::restore::offset;
        offset(self.scroll)
            && offset(self.dialog_scroll)
            && self
                .opts
                .repos
                .iter()
                .all(|r| !r.name.is_empty() && !r.recipes.is_empty() && r.recipes.iter().all(|name| !name.is_empty()))
    }
}

impl Forge {
    pub(crate) fn cancel_save(&mut self, saved: Saved) {
        self.jobs = saved.jobs;
        self.opts = saved.opts;
    }

    pub fn save(&mut self) -> Saved {
        Saved {
            workers: self.workers,
            jobs: std::mem::take(&mut self.jobs),
            opts: std::mem::take(&mut self.opts),
            job: if let Some(Dialog::Job(id)) = self.dialog { Some(id) } else { None },
            scroll: self.scroll,
            dialog_scroll: self.dialog_scroll,
            received: self.cached.unwrap_or_else(|| {
                crate::shell::header::now().saturating_sub(self.received.map_or(0, |t| t.elapsed().as_secs()))
            }),
        }
    }
    pub fn restore(&mut self, saved: Saved) {
        self.workers = saved.workers;
        self.jobs = saved.jobs;
        self.opts = saved.opts;
        self.sync_form();
        self.dialog = saved.job.map(Dialog::Job);
        self.detail = self.jobs.iter().find(|j| Some(j.id) == saved.job).cloned();
        self.scroll = saved.scroll;
        self.dialog_scroll = saved.dialog_scroll;
        // Only successful requests set these. Both must land before a write.
        self.received = None;
        self.options_at = None;
        self.cached = Some(saved.received);
    }
}
