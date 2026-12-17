use super::*;

#[derive(serde::Serialize, Deserialize)]
pub(crate) struct Saved {
    tab: Tab,
    folded: [bool; 5],
    scroll: i32,
    running: Option<running::Status>,
    quotas: Option<quotas::Snapshot>,
    usage: Option<usage::Usage>,
    generated_at: u64,
}

impl crate::shell::restore::Valid for Saved {
    fn valid(&self) -> bool {
        use crate::shell::restore::offset;
        offset(self.scroll)
            && self.usage.as_ref().is_none_or(usage::Usage::valid)
            && self.quotas.as_ref().is_none_or(quotas::Snapshot::valid)
    }
}

impl Ai {
    pub(crate) fn cancel_save(&mut self, saved: Saved) {
        self.running.feed.data = saved.running;
        if let Some(usage) = saved.usage {
            self.usage = usage;
        }
        if let Some(quotas) = saved.quotas {
            self.quotas.feed.data = Some(quotas);
        }
    }

    pub fn save(&mut self) -> Saved {
        Saved {
            tab: self.tab,
            folded: self.folded,
            scroll: self.scroll,
            running: self.running.feed.data.take(),
            quotas: (self.tab == Tab::Quotas).then(|| self.quotas.feed.data.take()).flatten(),
            usage: (self.tab == Tab::Usage).then(|| std::mem::take(&mut self.usage)),
            generated_at: self.generated_at,
        }
    }

    pub fn restore(&mut self, saved: Saved) {
        self.tab = saved.tab;
        self.folded = saved.folded;
        self.scroll = saved.scroll;
        self.running.feed.data = saved.running;
        self.quotas.feed.data = saved.quotas;
        self.quotas.cached = self.quotas.feed.data.is_some();
        self.usage = saved.usage.unwrap_or_default();
        self.generated_at = saved.generated_at;
        self.running.cached = self.running.feed.data.is_some();
        self.usage.cached = self.tab == Tab::Usage;
    }
}
