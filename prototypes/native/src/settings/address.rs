//! Verify a candidate with an isolated, unauthenticated client. These results
//! never enter the current hub's response or session-expiration paths.
use super::{Field, Settings};
use serde_json::Value;
use std::{sync::Arc, time::Duration};

pub(crate) enum Address {
    Hub(String),
    Code(String),
}

impl Address {
    pub(crate) fn verify(&self) -> Result<(), &'static str> {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .proxy(None)
            .max_redirects(0)
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(4)))
            .build()
            .into();
        let get = |base: &str, path: &str| {
            let mut response = agent.get(format!("{base}{path}")).call().map_err(|_| "Server unreachable")?;
            let status = response.status().as_u16();
            if status == 403 {
                return Err("Access denied");
            }
            if status >= 500 {
                return Err("Server unavailable");
            }
            if (300..400).contains(&status) {
                return Err("Redirect refused");
            }
            let bytes = response.body_mut().with_config().limit(65536).read_to_vec().map_err(|_| "Invalid response")?;
            Ok((status, serde_json::from_slice::<Value>(&bytes).map_err(|_| "Invalid response")?))
        };
        match self {
            Self::Hub(base) => {
                let (status, v) = get(base, "/api/health")?;
                if status != 200 || v["ok"] != true || v["version"].as_str().is_none_or(|s| s.trim().is_empty()) {
                    return Err("Not a Superlab hub");
                }
                // A generic health endpoint alone is not a Superlab identity.
                let (status, v) = get(base, "/api/status")?;
                if status != 401 || v["error"] != "not signed in" {
                    return Err("Not a Superlab hub");
                }
            }
            Self::Code(base) => {
                let (status, v) = get(base, "/.well-known/t3/environment")?;
                if status != 200 || v["environmentId"].as_str().is_none_or(|s| s.trim().is_empty()) {
                    return Err("Not T3 Code");
                }
            }
        }
        Ok(())
    }
}

impl Settings {
    pub(super) fn verify(&mut self, candidate: Address) {
        self.reset_fields();
        self.status = Some(("Checking address…", false));
        self.check = Some(Arc::new(candidate));
    }
    pub(crate) fn take_check(&mut self) -> Option<Arc<Address>> {
        let candidate = self.check.take()?;
        self.checking = Arc::downgrade(&candidate);
        Some(candidate)
    }
    pub(crate) fn verified(&mut self, candidate: &Arc<Address>, result: Result<(), &'static str>) -> Option<String> {
        if !self.checking.ptr_eq(&Arc::downgrade(candidate)) {
            return None;
        }
        self.checking = Default::default();
        if let Err(message) = result {
            self.status = Some((message, true));
            return None;
        }
        match &**candidate {
            Address::Hub(base) => Some(base.clone()),
            Address::Code(origin) => {
                self.config.code.clone_from(origin);
                self.save();
                None
            }
        }
    }
    pub(super) fn disconnecting(&self, field: Field) -> bool {
        field == Field::Code && !self.config.code.is_empty() && self.drafts[field as usize].trim().is_empty()
    }
}
