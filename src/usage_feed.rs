//! Model usage from a ClickHouse container on a Proxmox host, read over SSH with
//! `pct exec` and a read-only `clickhouse-client`. The aggregate-only query from
//! [`activity::usage_query`] goes over stdin; output is bounded and parsed strictly.

use anyhow::{Result, ensure};
use serde::Deserialize;

use crate::activity::{self, Clickhouse, ModelUsage};
use crate::fleet::{self, SshRound};

/// SSH alias of the Proxmox host and the CTID of the ClickHouse container.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UsageSsh {
    pub ssh_alias: String,
    pub ctid: u32,
}

impl UsageSsh {
    pub fn validate(&self) -> Result<()> {
        ensure!(fleet::valid_alias(&self.ssh_alias), "usage_ssh: invalid ssh alias");
        ensure!((100..=999_999_999).contains(&self.ctid), "usage_ssh: CTID must be 100-999999999");
        Ok(())
    }

    fn remote(&self) -> String {
        format!("pct exec {} -- clickhouse-client --readonly 1", self.ctid)
    }

    pub(crate) fn fetch(&self, ch: &Clickhouse, round: &SshRound) -> Result<Vec<ModelUsage>> {
        activity::parse_usage(&self.run(&activity::usage_query(ch)?, round)?)
    }

    /// Runs read-only SQL (one or more statements) over stdin. stderr stays private: it can name
    /// hosts and users.
    pub(crate) fn run(&self, sql: &str, round: &SshRound) -> Result<String> {
        self.validate()?;
        let o =
            round.run(sql.as_bytes(), |timeout| fleet::ssh_command(&self.ssh_alias, None, timeout, &self.remote()))?;
        ensure!(!o.timed_out, "usage query timed out");
        ensure!(!o.truncated, "usage output too large");
        ensure!(o.exit_code == Some(0), "usage query failed");
        Ok(o.stdout)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_is_strict() {
        let ok: UsageSsh = serde_json::from_str(r#"{"ssh_alias":"hvx-1","ctid":108}"#).unwrap();
        ok.validate().unwrap();
        assert_eq!(ok.remote(), "pct exec 108 -- clickhouse-client --readonly 1");
        for bad in [
            r#"{"ssh_alias":"-oProxyCommand=x","ctid":108}"#,
            r#"{"ssh_alias":"a b","ctid":108}"#,
            r#"{"ssh_alias":"pve","ctid":99}"#,
        ] {
            let u: UsageSsh = serde_json::from_str(bad).unwrap();
            assert!(u.validate().is_err(), "{bad}");
        }
        assert!(serde_json::from_str::<UsageSsh>(r#"{"ssh_alias":"pve","ctid":"108; rm"}"#).is_err());
        assert!(serde_json::from_str::<UsageSsh>(r#"{"ssh_alias":"pve","ctid":108,"cmd":"x"}"#).is_err());
    }
}
