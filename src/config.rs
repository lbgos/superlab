use std::net::SocketAddr;
use std::path::PathBuf;

use clap::{Parser, Subcommand};

#[derive(Parser, Debug)]
#[command(name = "superlab", version, about = "Local-first homelab control panel")]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Command>,

    #[command(flatten)]
    pub config: Config,
}

#[derive(Subcommand, Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// Run the web server (default).
    Serve,
    /// Issue a new admin token, write it to the token file and end all sessions.
    ResetToken,
    /// Back up, verify and restore the notes vault and database.
    #[command(subcommand)]
    Backup(BackupCommand),
    /// Print fleet and activity status as JSON from the last collection.
    Status {
        /// Collect from every source first and save the result.
        #[arg(long)]
        collect: bool,
    },
    /// Record a heartbeat from a session, inference server or backup job.
    Heartbeat {
        #[arg(long, value_enum)]
        kind: crate::activity::Kind,
        #[arg(long)]
        id: String,
        #[arg(long)]
        state: String,
        #[arg(long)]
        model: Option<String>,
        /// Numeric metric as NAME=VALUE; repeatable.
        #[arg(long = "metric")]
        metrics: Vec<String>,
    },
    /// Print bounded, advisory triage input for an external model as JSON.
    Triage {
        #[arg(long, default_value_t = 16 * 1024)]
        max_bytes: usize,
    },
    /// Forge build jobs and host maintenance from the trusted ops config.
    Ops(crate::ops::OpsArgs),
    /// Serve MCP over stdio with search, reads, shared Inbox.md appends and requests recorded in the activity log.
    Mcp {
        /// Note path prefix shared with MCP, `/` for the whole vault; repeatable. No notes without it.
        #[arg(long = "notes-scope")]
        notes_scope: Vec<String>,
    },
    /// Bridge stdio to the server's MCP socket. Opens no database, vault or credentials.
    McpConnect { socket: PathBuf },
}

#[derive(Subcommand, Debug, Clone, PartialEq, Eq)]
pub enum BackupCommand {
    /// Write a new backup directory under DEST (outside the notes root).
    Create { dest: PathBuf },
    /// Check a backup against its manifest.
    Verify { backup: PathBuf },
    /// Restore a backup into TARGET, which must not exist yet.
    Restore { backup: PathBuf, target: PathBuf },
}

#[derive(clap::Args, Debug, Clone)]
pub struct Config {
    /// Address to listen on.
    #[arg(long, env = "SUPERLAB_BIND", default_value = "127.0.0.1:8080", global = true)]
    pub bind: SocketAddr,

    /// Directory for the database and the admin token file.
    #[arg(long, env = "SUPERLAB_DATA_DIR", default_value = "data", global = true)]
    pub data_dir: PathBuf,

    /// Host header values accepted besides loopback names, e.g. `lab.example:8080`.
    #[arg(long = "allowed-host", env = "SUPERLAB_ALLOWED_HOSTS", value_delimiter = ',', global = true)]
    pub allowed_hosts: Vec<String>,

    /// Markdown notes vault served under `/api/notes`. Notes are off when unset.
    #[arg(long, env = "SUPERLAB_NOTES_ROOT", global = true)]
    pub notes_root: Option<PathBuf>,

    /// Private (mode 0600) JSON file with hosts, collection interval, thresholds and
    /// opt-in analytics. Without it, only this machine is collected.
    #[arg(long, env = "SUPERLAB_STATUS_CONFIG", global = true)]
    pub status_config: Option<PathBuf>,

    /// Mark session cookies Secure and use the `__Host-` prefix. Enable behind TLS.
    #[arg(long, env = "SUPERLAB_SECURE_COOKIES", global = true)]
    pub secure_cookies: bool,

    /// Serve MCP on this Unix socket. Its directory must be owned by the server user, mode 0700.
    #[arg(long, env = "SUPERLAB_MCP_SOCKET", global = true)]
    pub mcp_socket: Option<PathBuf>,

    /// Note path prefix shared over the MCP socket, `/` for the whole vault; repeatable.
    #[arg(long = "mcp-notes-scope", env = "SUPERLAB_MCP_NOTES_SCOPE", value_delimiter = ',', global = true)]
    pub mcp_notes_scope: Vec<String>,
}

impl Config {
    pub fn db_path(&self) -> PathBuf {
        self.data_dir.join("superlab.db")
    }

    pub fn token_path(&self) -> PathBuf {
        self.data_dir.join("admin-token")
    }

    pub fn notes_lock_path(&self) -> PathBuf {
        self.data_dir.join("notes.lock")
    }

    pub fn session_cookie_name(&self) -> &'static str {
        if self.secure_cookies { "__Host-superlab_session" } else { "superlab_session" }
    }

    /// Guards against DNS rebinding: only loopback names, the bind IP and
    /// explicitly allowed hosts may address this server.
    pub fn host_allowed(&self, host: &str) -> bool {
        let host = host.trim().to_ascii_lowercase();
        if self.allowed_hosts.iter().any(|h| h.eq_ignore_ascii_case(&host) || h.eq_ignore_ascii_case(strip_port(&host)))
        {
            return true;
        }
        let name = strip_port(&host);
        if matches!(name, "localhost" | "127.0.0.1" | "[::1]") {
            return true;
        }
        let ip = self.bind.ip();
        !ip.is_unspecified() && name.trim_start_matches('[').trim_end_matches(']') == ip.to_string()
    }
}

pub fn strip_port(host: &str) -> &str {
    if host.starts_with('[') {
        return host.find(']').map_or(host, |end| &host[..=end]);
    }
    host.rsplit_once(':').map_or(host, |(name, _)| name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(bind: &str, allowed: &[&str]) -> Config {
        Config {
            bind: bind.parse().unwrap(),
            data_dir: "data".into(),
            allowed_hosts: allowed.iter().map(|s| s.to_string()).collect(),
            notes_root: None,
            status_config: None,
            secure_cookies: false,
            mcp_socket: None,
            mcp_notes_scope: vec![],
        }
    }

    #[test]
    fn loopback_hosts_are_allowed() {
        let c = config("127.0.0.1:8080", &[]);
        assert!(c.host_allowed("localhost:8080"));
        assert!(c.host_allowed("127.0.0.1:8080"));
        assert!(c.host_allowed("[::1]:8080"));
        assert!(!c.host_allowed("evil.example:8080"));
    }

    #[test]
    fn bind_ip_and_allowed_hosts() {
        let c = config("192.168.1.5:8080", &["lab.home"]);
        assert!(c.host_allowed("192.168.1.5:8080"));
        assert!(c.host_allowed("lab.home:8080"));
        assert!(!c.host_allowed("192.168.1.6:8080"));

        let any = config("0.0.0.0:8080", &[]);
        assert!(!any.host_allowed("0.0.0.0:8080"));
    }
}
