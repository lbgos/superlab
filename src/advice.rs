//! Opt-in incident triage advice from OpenCode Go. Off unless `SUPERLAB_TRIAGE_CONFIG` names an
//! owner-only JSON config. Only clamped alert counts by coarse kind leave the process; the reply is
//! reduced to plain text. The auth header lives in an owner-only file that curl reads with
//! `--header @FILE`; this process never opens it.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Extension, Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::status::{Alert, AlertKind, Severity, Status};
use crate::{ApiError, AppState};

pub const CONFIG_ENV: &str = "SUPERLAB_TRIAGE_CONFIG";
const ENDPOINT: &str = "https://opencode.ai/inference/go/openai/v1/chat/completions";
const REPLY_BYTES: u64 = 64 << 10;
const ADVICE_CHARS: usize = 1500;
const COUNT_CAP: u32 = 50;
/// Extra time curl gets past its own `--max-time` before it is killed.
const GRACE: Duration = Duration::from_secs(5);
const SYSTEM: &str = "You triage a small homelab from anonymous alert counts. Reply in at most six \
short plain-text lines: likely cause and what a human should check first. No commands, code, links \
or markdown.";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Absolute path to curl.
    pub curl: PathBuf,
    /// Owner-only file holding the one auth header line; curl reads it, this process does not.
    pub header_file: PathBuf,
    pub model: String,
    pub timeout_secs: u64,
}

pub struct Advisor {
    config: Config,
    /// Held while a request runs; a second request gets 429 instead of another curl.
    busy: Mutex<()>,
}

impl Advisor {
    /// Loads the config named by `SUPERLAB_TRIAGE_CONFIG`; `None` when unset.
    pub fn from_env() -> Result<Option<Arc<Self>>> {
        std::env::var_os(CONFIG_ENV).map(|p| Self::load(Path::new(&p)).map(Arc::new)).transpose()
    }

    pub fn load(path: &Path) -> Result<Self> {
        let mut file = owner_only(path).context("triage config")?;
        let mut raw = Vec::new();
        (&mut file).take(64 << 10).read_to_end(&mut raw)?;
        let c: Config = serde_json::from_slice(&raw).context("parse triage config")?;
        drop(owner_only(&c.header_file).context("triage header_file")?);
        trusted_exe(&c.curl).context("triage curl")?;
        ensure!((1..=60).contains(&c.timeout_secs), "timeout_secs must be 1..=60");
        ensure!(
            !c.model.is_empty()
                && c.model.len() <= 100
                && c.model.bytes().all(|b| b.is_ascii_alphanumeric() || b".-_".contains(&b)),
            "bad model"
        );
        Ok(Self { config: c, busy: Mutex::new(()) })
    }

    fn ask(&self, summary: &Summary) -> Result<String> {
        let c = &self.config;
        let mut header = std::ffi::OsString::from("@");
        header.push(&c.header_file);
        let mut cmd = Command::new(&c.curl);
        cmd.env_clear()
            .arg("--disable")
            .args(["--silent", "--fail", "--proto", "=https", "--proto-redir", "=https", "--max-redirs", "0"])
            .args(["--max-time", &c.timeout_secs.to_string(), "--max-filesize", &REPLY_BYTES.to_string()])
            .arg("--header")
            .arg(header)
            .args(["--header", "Content-Type: application/json", "--data-binary", "@-", ENDPOINT]);
        let timeout = Duration::from_secs(c.timeout_secs) + GRACE;
        parse_reply(&run_bounded(cmd, &request_body(&c.model, summary), REPLY_BYTES, timeout)?)
    }
}

/// Opens a regular file that is not a symlink (nor under one), owned by this user, mode 0?00.
pub(crate) fn owner_only(path: &Path) -> Result<File> {
    ensure!(path.is_absolute(), "{} must be absolute", path.display());
    ensure!(fs::canonicalize(path)? == path, "{} must not contain symlinks", path.display());
    let file = fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path)?;
    let meta = file.metadata()?;
    // SAFETY: geteuid has no preconditions.
    let euid = unsafe { libc::geteuid() };
    ensure!(
        meta.is_file() && meta.uid() == euid && meta.mode() & 0o077 == 0,
        "{} must be a regular file owned by this user with mode 0600",
        path.display()
    );
    Ok(file)
}

/// An executable not writable by anyone but root or this user.
pub(crate) fn trusted_exe(path: &Path) -> Result<()> {
    ensure!(path.is_absolute(), "{} must be absolute", path.display());
    let meta = fs::metadata(path)?;
    // SAFETY: geteuid has no preconditions.
    let euid = unsafe { libc::geteuid() };
    ensure!(
        meta.is_file()
            && meta.mode() & 0o111 != 0
            && meta.mode() & 0o022 == 0
            && (meta.uid() == 0 || meta.uid() == euid),
        "{} must be an executable owned by root or this user and not group/world writable",
        path.display()
    );
    Ok(())
}

/// Runs `cmd` with `input` on stdin and returns its stdout once it exits successfully within
/// `timeout` and `limit` bytes. Any failure kills and reaps the child.
pub(crate) fn run_bounded(mut cmd: Command, input: &[u8], limit: u64, timeout: Duration) -> Result<Vec<u8>> {
    let deadline = Instant::now() + timeout;
    let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().context("spawn")?;
    let mut finish = || -> Result<Vec<u8>> {
        child.stdin.take().context("stdin")?.write_all(input)?;
        let mut stdout = child.stdout.take().context("stdout")?;
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut out = Vec::new();
            let _ = tx.send((&mut stdout).take(limit + 1).read_to_end(&mut out).map(|_| out));
        });
        let out = rx.recv_timeout(deadline.saturating_duration_since(Instant::now())).context("timed out")??;
        ensure!(out.len() as u64 <= limit, "reply too large");
        loop {
            if let Some(st) = child.try_wait()? {
                ensure!(st.success(), "exited with {st}");
                return Ok(out);
            }
            ensure!(Instant::now() < deadline, "timed out");
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    let out = finish();
    if out.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    out
}

/// `GET /api/triage` reports that advice is enabled; both routes are absent when it is off.
pub fn router(advisor: Option<Arc<Advisor>>) -> Router<AppState> {
    let Some(advisor) = advisor else { return Router::new() };
    Router::new()
        .route("/api/triage", get(|| async { Json(json!({ "enabled": true })) }).post(triage))
        .layer(Extension(advisor))
}

async fn triage(
    axum::extract::State(s): axum::extract::State<AppState>,
    Extension(advisor): Extension<Arc<Advisor>>,
) -> Result<Json<Value>, ApiError> {
    let summary = Summary::from_status(&s.monitor.status(&s.db).await?);
    let sent = summary_json(&summary);
    let advice = tokio::task::spawn_blocking(move || {
        let Ok(_busy) = advisor.busy.try_lock() else {
            return Err(ApiError::new(StatusCode::TOO_MANY_REQUESTS, "advice already running"));
        };
        advisor.ask(&summary).map_err(|e| {
            tracing::warn!("triage advice: {e:#}");
            ApiError::new(StatusCode::BAD_GATEWAY, "advice unavailable")
        })
    })
    .await
    .map_err(|_| anyhow::anyhow!("triage task failed"))??;
    Ok(Json(json!({ "advice": advice, "sent": sent })))
}

#[derive(Debug, Default, Serialize, PartialEq)]
struct Counts {
    warn: u32,
    critical: u32,
}

/// Everything sent upstream: clamped counts, no names or text.
#[derive(Debug, Default, Serialize, PartialEq)]
struct Summary {
    hosts: u32,
    hosts_stale: u32,
    alerts: BTreeMap<&'static str, Counts>,
}

fn summary_json(s: &Summary) -> Value {
    serde_json::to_value(s).unwrap_or_default()
}

impl Summary {
    fn from_status(s: &Status) -> Self {
        Self::from_parts(s.hosts.iter().map(|h| h.stale), &s.alerts)
    }

    fn from_parts(stale: impl Iterator<Item = bool>, alerts: &[Alert]) -> Self {
        let clamp = |n: u32| n.min(COUNT_CAP);
        let mut out = Self::default();
        for st in stale {
            out.hosts = clamp(out.hosts + 1);
            out.hosts_stale = clamp(out.hosts_stale + u32::from(st));
        }
        for a in alerts {
            let kind = match a.kind {
                AlertKind::Pressure => "pressure",
                AlertKind::Disk | AlertKind::Storage => "disk",
                AlertKind::Backup => "backup",
                AlertKind::Stale | AlertKind::Host | AlertKind::Source => "stale",
            };
            let c = out.alerts.entry(kind).or_default();
            let n = if a.severity == Severity::Critical { &mut c.critical } else { &mut c.warn };
            *n = clamp(*n + 1);
        }
        out
    }
}

fn request_body(model: &str, summary: &Summary) -> Vec<u8> {
    json!({
        "model": model,
        "max_tokens": 400,
        "stream": false,
        "messages": [{"role": "system", "content": SYSTEM}, {"role": "user", "content": summary_json(summary).to_string()}],
    })
    .to_string()
    .into_bytes()
}

/// Keeps the first choice's text as plain printable lines.
fn parse_reply(raw: &[u8]) -> Result<String> {
    let v: Value = serde_json::from_slice(raw).context("triage reply")?;
    let Some(text) = v["choices"][0]["message"]["content"].as_str() else { bail!("no advice") };
    let clean: String = text
        .chars()
        .filter(|c| *c == '\n' || !c.is_control())
        .filter(|c| !"`<>[]*#|\\".contains(*c))
        .take(ADVICE_CHARS)
        .collect();
    let clean = clean.lines().map(str::trim).filter(|l| !l.is_empty()).take(8).collect::<Vec<_>>().join("\n");
    ensure!(!clean.is_empty(), "empty advice");
    Ok(clean)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn alert(severity: Severity, kind: AlertKind) -> Alert {
        Alert { severity, kind, subject: "ct726-secret".into(), message: "/srv/backup token=abc".into() }
    }

    #[test]
    fn summary_keeps_only_clamped_counts() {
        let mut alerts = vec![alert(Severity::Critical, AlertKind::Disk), alert(Severity::Warn, AlertKind::Storage)];
        alerts.extend((0..80).map(|_| alert(Severity::Warn, AlertKind::Backup)));
        let s = Summary::from_parts([true, false].into_iter(), &alerts);
        assert_eq!((s.hosts, s.hosts_stale), (2, 1));
        assert_eq!(s.alerts["disk"], Counts { warn: 1, critical: 1 });
        assert_eq!(s.alerts["backup"].warn, COUNT_CAP);
        let body: Value = serde_json::from_slice(&request_body("deepseek-v4.1-flash", &s)).unwrap();
        let user = body["messages"][1]["content"].as_str().unwrap();
        assert_eq!(
            user,
            r#"{"alerts":{"backup":{"critical":0,"warn":50},"disk":{"critical":1,"warn":1}},"hosts":2,"hosts_stale":1}"#
        );
        for leak in ["ct726", "secret", "/srv", "token", "abc"] {
            assert!(!user.contains(leak), "{leak} leaked");
        }
    }

    #[test]
    fn reply_is_reduced_to_plain_text() {
        let raw = json!({"choices": [{"message": {"content": "Check disk.\n\n```df -h```\n<b>x</b>\u{7}"}}]});
        let advice = parse_reply(raw.to_string().as_bytes()).unwrap();
        assert_eq!(advice, "Check disk.\ndf -h\nbx/b");
        assert!(parse_reply(b"{\"choices\":[]}").is_err());
        assert!(parse_reply(b"not json").is_err());
    }

    struct Dir(PathBuf);

    impl Dir {
        fn new(tag: &str) -> Self {
            let d = std::env::temp_dir().join(format!("superlab-advice-{tag}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&d);
            fs::create_dir_all(&d).unwrap();
            Self(fs::canonicalize(d).unwrap())
        }
        fn file(&self, name: &str, body: &str, mode: u32) -> PathBuf {
            let p = self.0.join(name);
            fs::write(&p, body).unwrap();
            fs::set_permissions(&p, fs::Permissions::from_mode(mode)).unwrap();
            p
        }
        /// A fake curl: records its argv, then runs `script`.
        fn advisor(&self, script: &str) -> Advisor {
            let argv = self.0.join("argv");
            let curl =
                self.file("curl", &format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > {}\n{script}\n", argv.display()), 0o700);
            let header = self.file("header", "Authorization: Bearer unused\n", 0o600);
            let cfg = json!({ "curl": curl, "header_file": header, "model": "m-1", "timeout_secs": 1 });
            Advisor::load(&self.file("triage.json", &cfg.to_string(), 0o600)).unwrap()
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn curl_gets_only_the_header_file_and_its_reply_is_bounded() {
        let d = Dir::new("run");
        let ok = r#"cat >/dev/null; echo '{"choices":[{"message":{"content":"Check disk."}}]}'"#;
        assert_eq!(d.advisor(ok).ask(&Summary::default()).unwrap(), "Check disk.");
        let argv = fs::read_to_string(d.0.join("argv")).unwrap();
        let argv: Vec<&str> = argv.lines().collect();
        assert_eq!(argv[0], "--disable");
        let at = argv.iter().position(|a| a.starts_with('@') && a.ends_with("/header")).unwrap();
        assert_eq!(argv[at - 1], "--header");
        assert!(!argv.iter().any(|a| matches!(*a, "--config" | "-K")));

        for script in ["cat >/dev/null; exit 22", "cat >/dev/null; head -c 70000 /dev/zero", "exec sleep 30"] {
            let started = Instant::now();
            assert!(d.advisor(script).ask(&Summary::default()).is_err(), "{script}");
            assert!(started.elapsed() < Duration::from_secs(1) + GRACE + Duration::from_secs(2), "{script}");
        }
    }

    #[test]
    fn exit_after_output_is_not_killed() {
        let d = Dir::new("late");
        let late = r#"cat >/dev/null; echo '{"choices":[{"message":{"content":"ok"}}]}'; exec 1>&-; sleep 0.3"#;
        assert_eq!(d.advisor(late).ask(&Summary::default()).unwrap(), "ok");
    }

    #[test]
    fn config_files_must_be_private_real_files() {
        let d = Dir::new("cfg");
        let curl = d.file("curl", "#!/bin/sh\n", 0o700);
        let header = d.file("header", "Authorization: x\n", 0o600);
        let cfg = |h: &Path| json!({ "curl": curl, "header_file": h, "model": "m", "timeout_secs": 5 }).to_string();
        let err = |p: &Path| format!("{:#}", Advisor::load(p).err().unwrap());
        assert!(Advisor::load(&d.file("ok.json", &cfg(&header), 0o600)).is_ok());
        assert!(err(&d.file("open.json", &cfg(&header), 0o644)).contains("mode 0600"));
        std::os::unix::fs::symlink(d.0.join("ok.json"), d.0.join("link.json")).unwrap();
        assert!(err(&d.0.join("link.json")).contains("symlinks"));
        let loose = d.file("loose", "Authorization: x\n", 0o640);
        assert!(err(&d.file("h1.json", &cfg(&loose), 0o600)).contains("header_file"));
        std::os::unix::fs::symlink(&header, d.0.join("hlink")).unwrap();
        assert!(err(&d.file("h2.json", &cfg(&d.0.join("hlink")), 0o600)).contains("header_file"));
        assert!(err(&d.file("rel.json", &cfg(Path::new("header")), 0o600)).contains("absolute"));
    }
}
