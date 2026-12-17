//! Public health endpoints and the latest result from one Speedtest Tracker.
//! Keep a small, time-ordered window in the existing persisted monitor cache.
use crate::{
    ApiError, AppState, advice,
    status::{Entry, Source},
};
use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    extract::{Query, State},
    routing::get,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    process::Command,
    time::{Duration, Instant},
};

const LIMIT: usize = 512;
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Service {
    name: String,
    address: String,
    guest: String,
    kind: Kind,
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Seerr,
    Jellyfin,
    Navidrome,
    Immich,
    Nextcloud,
    SpeedtestTracker,
    Http,
}

impl Kind {
    fn path(self) -> &'static str {
        match self {
            Self::Seerr => "/api/v1/status",
            Self::Jellyfin => "/System/Info/Public",
            Self::Navidrome => "/ping",
            Self::Immich => "/api/server/version",
            Self::Nextcloud => "/status.php",
            Self::SpeedtestTracker => "/api/speedtest/latest",
            Self::Http => "",
        }
    }
}

pub(crate) fn valid_address(addr: &str) -> bool {
    addr.len() <= 512
        && addr.parse::<axum::http::Uri>().is_ok_and(|u| {
            matches!(u.scheme_str(), Some("http" | "https"))
                && u.host().is_some_and(|h| !h.is_empty())
                && u.authority().is_some_and(|a| !a.as_str().contains('@'))
                && u.query().is_none()
                && !addr.contains(['#', '\\'])
        })
}

pub fn validate(specs: &[Service]) -> Result<()> {
    ensure!(specs.len() <= 16, "at most 16 service checks");
    let mut seen = HashSet::new();
    for s in specs {
        ensure!(valid_address(&s.address), "invalid service URL");
        ensure!(
            !s.name.trim().is_empty() && s.name.len() <= 64 && seen.insert(&s.name),
            "invalid or duplicate service name"
        );
        ensure!(
            s.guest
                .split_once('/')
                .is_some_and(|(host, id)| crate::fleet::valid_alias(host) && id.parse::<u32>().is_ok()),
            "expected guest host/vmid"
        );
    }
    ensure!(
        specs.iter().filter(|s| s.kind == Kind::SpeedtestTracker).count() <= 1,
        "only one Speedtest Tracker supported"
    );
    Ok(())
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Check {
    name: String,
    guest: String,
    up: bool,
    ms: u64,
    version: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Test {
    id: u64,
    created_at: String,
    at: u64,
    failed: bool,
    download: Option<f64>,
    upload: Option<f64>,
    ping: Option<f64>,
}

#[derive(Debug, Default, Clone, Deserialize, Serialize)]
pub struct Readings {
    tracker: [u8; 32],
    #[serde(skip)]
    checks: Vec<Check>,
    speed: Entry<Vec<Test>>,
}

#[derive(Debug, Serialize)]
pub struct Report {
    checks: Vec<Check>,
    speed: Option<Source<Vec<Test>>>,
}

fn key(specs: &[Service]) -> [u8; 32] {
    specs
        .iter()
        .find(|s| s.kind == Kind::SpeedtestTracker)
        .map(|s| Sha256::digest(s.address.trim_end_matches('/')).into())
        .unwrap_or_default()
}

pub fn report(specs: &[Service], cached: Option<&Readings>, now: u64, max_age: u64) -> Option<Report> {
    if specs.is_empty() {
        return None;
    }
    let cached = cached.filter(|c| c.tracker == key(specs));
    let speed = specs.iter().any(|s| s.kind == Kind::SpeedtestTracker).then(|| {
        let mut entry = cached.map(|c| c.speed.clone()).unwrap_or_default();
        if let Some(data) = &mut entry.data {
            data.drain(..data.len().saturating_sub(96));
        }
        Source { stale: entry.stale(now, max_age), entry }
    });
    Some(Report { checks: cached.map(|c| c.checks.clone()).unwrap_or_default(), speed })
}

pub(crate) fn curl(timeout: u64) -> Command {
    let mut cmd = Command::new("/usr/bin/curl");
    cmd.env_clear().args([
        "--disable",
        "--silent",
        "--fail",
        "--globoff",
        "--proto",
        "=https,http",
        "--max-redirs",
        "0",
        "--max-time",
        &timeout.to_string(),
    ]);
    cmd
}

fn probe(spec: &Service, timeout: u64) -> Result<(Option<String>, Option<Test>)> {
    let mut cmd = curl(timeout);
    let url = format!("{}{}", spec.address.trim_end_matches('/'), spec.kind.path());
    cmd.args(["--write-out", "%{response_code}", "--url", &url]);
    let bytes = advice::run_bounded(cmd, &[], 256 * 1024, Duration::from_secs(timeout + 1))?;
    ensure!(bytes.len() >= 3 && bytes[bytes.len() - 3] == b'2', "bad status");
    let body = &bytes[..bytes.len() - 3];
    let v: Value = serde_json::from_slice(body).unwrap_or_default();
    let version = match spec.kind {
        Kind::Seerr => Some(v["version"].as_str().context("version")?.to_owned()),
        Kind::Jellyfin => Some(v["Version"].as_str().context("Version")?.to_owned()),
        Kind::Immich => Some(format!(
            "{}.{}.{}",
            v["major"].as_u64().context("major")?,
            v["minor"].as_u64().context("minor")?,
            v["patch"].as_u64().context("patch")?
        )),
        Kind::Nextcloud => {
            ensure!(v["installed"] == true && v["maintenance"] == false, "maintenance");
            Some(v["versionstring"].as_str().context("versionstring")?.to_owned())
        }
        _ => v["version"].as_str().map(str::to_owned),
    };
    let sample = (spec.kind == Kind::SpeedtestTracker).then(|| parse(&v["data"])).transpose()?;
    Ok((version.filter(|s| s.len() <= 64 && !s.chars().any(char::is_control)), sample))
}

// Tracker emits an ISO timestamp with fractional seconds and a UTC offset.
// Keep the exact string alongside Unix seconds for range queries.
fn timestamp(text: &str) -> Option<u64> {
    if !text.is_ascii() || text.len() > 48 {
        return None;
    }
    let (date, tail) = text.split_once('T')?;
    let (clock, zone) = tail.split_at_checked(8)?;
    let mut tm = unsafe { std::mem::zeroed::<libc::tm>() };
    let date = std::ffi::CString::new(format!("{date}T{clock}")).ok()?;
    // SAFETY: both strings are NUL terminated and tm is writable.
    let end = unsafe { libc::strptime(date.as_ptr(), c"%Y-%m-%dT%H:%M:%S".as_ptr(), &mut tm) };
    if end.is_null() || end != date.as_ptr().wrapping_add(19).cast_mut() {
        return None;
    }
    let zone = if let Some(frac) = zone.strip_prefix('.') {
        frac.trim_start_matches(|c: char| c.is_ascii_digit())
    } else {
        zone
    };
    let offset = if zone == "Z" {
        0
    } else {
        let (sign, z) = zone.split_at_checked(1)?;
        let (h, m) = z.split_once(':')?;
        let (h, m) = (h.parse::<u8>().ok()?, m.parse::<u8>().ok()?);
        if h > 23 || m > 59 {
            return None;
        }
        (h as i64 * 3600 + m as i64 * 60)
            * match sign {
                "+" => 1,
                "-" => -1,
                _ => return None,
            }
    };
    let day = tm.tm_mday;
    // SAFETY: strptime filled in the calendar fields.
    let at = unsafe { libc::timegm(&mut tm) };
    (tm.tm_mday == day).then(|| u64::try_from(at - offset).ok()).flatten()
}

fn parse(v: &Value) -> Result<Test> {
    let id = v["id"].as_u64().context("id")?;
    let created_at = v["created_at"].as_str().context("time")?.to_owned();
    let at = timestamp(&created_at).context("invalid time")?;
    let failed = v["failed"].as_bool().context("failed")?;
    let number = |k: &str| -> Result<Option<f64>> {
        if failed {
            return Ok(None);
        }
        Ok(Some(v[k].as_f64().filter(|n| *n >= 0.).context("invalid measurement")?))
    };
    Ok(Test {
        id,
        created_at,
        at,
        failed,
        download: number("download")?,
        upload: number("upload")?,
        ping: number("ping")?,
    })
}

pub fn collect(specs: &[Service], previous: Option<Readings>, at: u64, timeout: u64) -> Readings {
    let key = key(specs);
    let mut cache = previous.filter(|c| c.tracker == key).unwrap_or(Readings { tracker: key, ..Default::default() });
    cache.checks.clear();
    std::thread::scope(|scope| {
        let jobs: Vec<_> = specs
            .iter()
            .map(|s| {
                scope.spawn(move || {
                    let start = Instant::now();
                    let result = probe(s, timeout.clamp(1, 5));
                    let ms = start.elapsed().as_millis() as u64;
                    let up = result.is_ok();
                    let (version, sample) = result.unwrap_or_default();
                    (Check { name: s.name.clone(), guest: s.guest.clone(), up, ms, version }, sample)
                })
            })
            .collect();
        for (s, job) in specs.iter().zip(jobs) {
            let (check, sample) = job.join().expect("service probe");
            cache.checks.push(check);
            if s.kind == Kind::SpeedtestTracker {
                let entry = &mut cache.speed;
                if let Some(test) = sample {
                    let mut tests = entry.data.take().unwrap_or_default();
                    if !tests.iter().any(|t| t.id == test.id) {
                        tests.push(test);
                        tests.sort_by_key(|t| (t.at, t.id));
                        tests.drain(..tests.len().saturating_sub(LIMIT));
                    }
                    entry.record(at, Ok(tests));
                } else {
                    entry.record(at, Err("Tracker unavailable".into()));
                }
            }
        }
    });
    cache
}

#[derive(Deserialize)]
struct Range {
    from: u64,
    to: u64,
}

pub fn router(state: &AppState) -> Router<AppState> {
    if !state.monitor.settings.services.iter().any(|s| s.kind == Kind::SpeedtestTracker) {
        return Router::new();
    }
    Router::new().route("/api/speedtest", get(history))
}

async fn history(State(state): State<AppState>, Query(q): Query<Range>) -> Result<Json<Vec<Test>>, ApiError> {
    if q.from > q.to || q.to - q.from > 31 * 86400 {
        return Err(ApiError::bad_request("expected up to 31 days"));
    }
    let cache = state.monitor.cache.read().unwrap_or_else(|e| e.into_inner());
    let readings = cache.services.as_ref().filter(|c| c.tracker == key(&state.monitor.settings.services));
    Ok(Json(
        readings
            .and_then(|r| r.speed.data.as_ref())
            .into_iter()
            .flatten()
            .filter(|t| (q.from..=q.to).contains(&t.at))
            .cloned()
            .collect(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tracker_time_preserves_offsets_and_rejects_invalid_dates() {
        assert_eq!(timestamp("2026-12-14T18:00:00.000000+00:00"), Some(1797271200));
        assert_eq!(timestamp("2026-12-14T20:00:00+02:00"), timestamp("2026-12-14T18:00:00Z"));
        assert_eq!(timestamp("2026-02-30T00:00:00Z"), None);
        assert_eq!(timestamp("2026-12-14T18:00:00"), None);
    }
}
