use super::*;

#[derive(serde::Serialize, Deserialize)]
pub(crate) struct Saved {
    role: Option<String>,
    auto: Option<bool>,
    apt: Option<bool>,
    held: Vec<Entry>,
    offset: i32,
    received: u64,
}

impl crate::shell::restore::Valid for Saved {
    fn valid(&self) -> bool {
        use crate::shell::restore::offset;
        offset(self.offset) && self.held.iter().all(|e| e.state == "quarantined")
    }
}

impl Maintenance {
    pub(crate) fn cancel_save(&mut self, saved: Saved) {
        self.held = saved.held;
    }

    pub fn save(&mut self) -> Saved {
        let auto = &self.policy["clean"]["auto"];
        Saved {
            role: self.policy["role"].as_str().map(str::to_owned),
            auto: self.policy["clean"].is_object().then_some(auto.is_object() || auto == true),
            apt: self.policy["update"].is_object().then_some(self.policy["update"]["apt_supported"] == true),
            held: std::mem::take(&mut self.held),
            offset: self.controls.offset,
            received: self.received,
        }
    }
    pub fn restore(&mut self, saved: Saved) {
        self.policy = json!({"role": saved.role, "clean": saved.auto.map(|auto|json!({"auto":auto})), "update":saved.apt.map(|apt|json!({"apt_supported":apt}))});
        self.held = saved.held;
        self.controls.offset = saved.offset;
        self.received = saved.received;
        self.cached = true;
        self.loaded = true;
    }
}
