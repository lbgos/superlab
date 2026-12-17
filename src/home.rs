//! Subscribe to Home Assistant over WebSocket before taking a
//! snapshot so a change during reconnect cannot fall between the two requests.
//! If the subscription fails, refresh states as a stale snapshot meanwhile.
mod control;
mod stream;

use crate::{AppState, advice, now, services};
use anyhow::{Result, ensure};
use axum::{
    Extension, Json, Router,
    extract::{DefaultBodyLimit, Path, Query},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    os::unix::{fs::MetadataExt, process::CommandExt},
    path::PathBuf,
    process::Command,
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant},
};

const MAX_ENTITIES: usize = 1024;
// Leave room under the native client's 16 MiB limit. Reserve the envelope
// (including optional stream status) and a comma per entity.
const MAX_REPLY: usize = 12 << 20;
const ENVELOPE: usize = 256;
const ROW_BUDGET: usize = (MAX_REPLY - ENVELOPE) / MAX_ENTITIES - 1;
const DAY: u64 = 86400;
const BACKFILL_TIMEOUT: Duration = Duration::from_secs(4);
const BACKFILL_TTL: Duration = Duration::from_secs(300);
// Minute buckets for the day plus the 60 most recent changes in full.
const MAX_POINTS: usize = 1441 + 60;

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    address: String,
    header_file: PathBuf,
}

impl Config {
    pub fn validate(&self) -> Result<()> {
        ensure!(services::valid_address(&self.address), "invalid Home Assistant address");
        let path = &self.header_file;
        ensure!(
            path.is_absolute() && std::fs::canonicalize(path)? == *path,
            "expected absolute header path without symlinks"
        );
        Self::check_header(&std::fs::symlink_metadata(path)?)
    }

    fn check_header(meta: &std::fs::Metadata) -> Result<()> {
        // SAFETY: geteuid takes no arguments.
        ensure!(
            meta.is_file()
                && meta.uid() == unsafe { libc::geteuid() }
                && meta.mode() & 0o077 == 0
                && meta.len() <= 4096,
            "expected owner-only Home Assistant header file"
        );
        Ok(())
    }

    fn command(&self, path: &str) -> Result<Command> {
        self.validate()?;
        let mut header = std::ffi::OsString::from("@");
        header.push(&self.header_file);
        let mut cmd = services::curl(4);
        cmd.args(["--connect-timeout", "2", "--header"])
            .arg(header)
            .arg("--url")
            .arg(format!("{}/api/{path}", self.address.trim_end_matches('/')));
        let parent = std::process::id() as libc::pid_t;
        // SAFETY: only async-signal-safe system calls between fork and exec.
        // Recheck parentage after arming the signal to close the fork/prctl race.
        unsafe {
            cmd.pre_exec(move || {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL as libc::c_ulong, 0, 0, 0) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::getppid() != parent {
                    return Err(std::io::Error::from_raw_os_error(libc::ECHILD));
                }
                Ok(())
            });
        }
        Ok(cmd)
    }

    fn request(&self, path: &str, body: Option<Value>) -> Result<Vec<u8>> {
        let mut cmd = self.command(path)?;
        cmd.args(["--write-out", "%{response_code}"]);
        let input = if let Some(data) = body {
            cmd.args(["--header", "Content-Type: application/json", "--data-binary", "@-"]);
            serde_json::to_vec(&data)?
        } else {
            Vec::new()
        };
        // A full refresh can contain the same large option lists as the stream.
        let limit = if path == "states" { 32 << 20 } else { 8 << 20 };
        let mut bytes = advice::run_bounded(cmd, &input, limit, Duration::from_secs(5))?;
        ensure!(bytes.len() >= 3 && bytes[bytes.len() - 3] == b'2', "bad status");
        bytes.truncate(bytes.len() - 3);
        Ok(bytes)
    }
}

#[derive(Debug, Clone, Serialize)]
struct Entity {
    entity_id: String,
    area: Option<String>,
    disabled: bool,
    state: String,
    attributes: Value,
    #[serde(skip)]
    updated: String,
    #[serde(skip)]
    wire_bytes: usize,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    limited: bool,
}

impl Entity {
    // Only the stream thread builds rows. Measure escaped JSON before publishing.
    fn publish(mut self) -> Result<Arc<Self>> {
        self.wire_bytes = serde_json::to_vec(&self)?.len();
        Ok(Arc::new(self))
    }

    // Preserve the actual state and bounded display metadata. Never expose
    // a partial set of legal choices or silently make up control limits.
    fn compact(&self) -> Self {
        let mut attributes = serde_json::json!({});
        for (field, limit) in [("friendly_name", 384), ("unit_of_measurement", 64), ("device_class", 64)] {
            if let Some(text) = self.attributes[field].as_str().filter(|s| s.len() <= limit) {
                attributes[field] = Value::String(text.to_owned());
            }
        }
        Self {
            entity_id: self.entity_id.clone(),
            area: self.area.clone(),
            state: self.state.clone(),
            disabled: self.disabled,
            attributes,
            limited: true,
            updated: String::new(),
            wire_bytes: 0,
        }
    }

    fn domain(&self) -> &str {
        self.entity_id.split_once('.').unwrap().0
    }
}

#[derive(Clone, Copy, Serialize)]
struct Sample {
    at: u64,
    value: f64,
}

#[derive(Clone, Copy, Serialize)]
struct Outage {
    since: u64,
    reason: &'static str,
}

#[derive(Default)]
struct Snapshot {
    outage: Option<Outage>,
    live: bool,
    revision: u64,
    entities: BTreeMap<String, Arc<Entity>>,
    history: BTreeMap<String, VecDeque<Sample>>,
}

impl Snapshot {
    fn over_budget(&self) -> bool {
        ENVELOPE + self.entities.values().map(|e| e.wire_bytes + 1).sum::<usize>() > MAX_REPLY
    }

    fn sample(&mut self, id: &str) {
        let e = &self.entities[id];
        if e.domain() != "sensor" || e.disabled {
            return;
        }
        let Ok(value) = e.state.parse::<f64>() else { return };
        if !value.is_finite() {
            return;
        }
        let at = now();
        let samples = self.history.entry(id.to_string()).or_default();
        if let Some(i) = samples.len().checked_sub(61)
            && samples[i].at / 60 == samples[i + 1].at / 60
        {
            samples.remove(i);
        }
        while samples.len() >= MAX_POINTS || samples.front().is_some_and(|s| s.at + DAY < at) {
            samples.pop_front();
        }
        samples.push_back(Sample { at, value });
    }
}

#[derive(Default)]
struct Recorder {
    cache: HashMap<String, CachedHistory>,
    inflight: HashSet<String>,
    requests: Option<tokio::sync::mpsc::Sender<stream::HistoryRequest>>,
}

struct CachedHistory {
    fetched_at: Instant,
    samples: Vec<Sample>,
}

struct Home {
    config: Config,
    state: Mutex<Snapshot>,
    busy: Mutex<()>,
    recorder: Mutex<Recorder>,
}

impl Home {
    fn state(&self) -> MutexGuard<'_, Snapshot> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn recorder(&self) -> MutexGuard<'_, Recorder> {
        self.recorder.lock().unwrap_or_else(|e| e.into_inner())
    }
}

pub fn router(state: &AppState) -> Router<AppState> {
    let Some(config) = state.monitor.settings.home_assistant.clone() else { return Router::new() };
    // A native client can keep its conditional revision across hub restarts.
    let revision =
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis() as u64;
    let home = Arc::new(Home {
        config,
        state: Mutex::new(Snapshot { revision, ..Snapshot::default() }),
        busy: Mutex::new(()),
        recorder: Mutex::new(Recorder::default()),
    });
    stream::start(&home);
    Router::new()
        .route("/api/home", get(snapshot))
        .route("/api/home/history/{id}", get(history))
        // Everyday controls deliberately use session, CSRF and same-origin checks without fresh re-authentication.
        .route("/api/home/control", post(control::call).layer(DefaultBodyLimit::max(1024)))
        .layer(Extension(home))
}

#[derive(Deserialize)]
struct Since {
    since: Option<u64>,
}

#[derive(Serialize)]
struct View<'a> {
    revision: u64,
    stale: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    outage: Option<Outage>,
    entities: Vec<&'a Entity>,
}

async fn snapshot(Extension(home): Extension<Arc<Home>>, Query(q): Query<Since>) -> Result<Response, crate::ApiError> {
    tokio::task::spawn_blocking(move || {
        let (revision, stale, outage, over, mut rows) = {
            let s = home.state();
            if q.since == Some(s.revision) {
                return StatusCode::NO_CONTENT.into_response();
            }
            (s.revision, !s.live, s.outage, s.over_budget(), s.entities.values().cloned().collect::<Vec<_>>())
        };
        // Immutable rows keep this revision consistent after releasing the lock.
        if over {
            for row in &mut rows {
                if row.wire_bytes > ROW_BUDGET {
                    *row = Arc::new(row.compact());
                }
            }
        }
        Json(View { revision, stale, outage, entities: rows.iter().map(Arc::as_ref).collect() }).into_response()
    })
    .await
    .map_err(|_| crate::ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "Home snapshot failed"))
}

async fn history(Extension(home): Extension<Arc<Home>>, Path(id): Path<String>) -> Json<Vec<Sample>> {
    Json(history_for(&home, &id, BACKFILL_TIMEOUT).await)
}

struct InflightGuard {
    home: Arc<Home>,
    id: String,
}

impl Drop for InflightGuard {
    fn drop(&mut self) {
        self.home.recorder().inflight.remove(&self.id);
    }
}

fn live_samples(home: &Home, id: &str, at: u64) -> Vec<Sample> {
    home.state().history.get(id).into_iter().flatten().filter(|s| s.at >= at.saturating_sub(DAY)).copied().collect()
}

/// Only entities in the current snapshot and enabled are looked up in the recorder.
fn known(home: &Home, id: &str) -> bool {
    home.state().entities.get(id).is_some_and(|e| !e.disabled)
}

/// Same shape as live history: the newest 60 samples in full, older ones one per minute, at most MAX_POINTS.
fn bound(mut samples: Vec<Sample>) -> Vec<Sample> {
    samples.sort_by_key(|s| s.at);
    let recent = samples.len().saturating_sub(60);
    let mut out: Vec<Sample> = Vec::with_capacity(samples.len().min(MAX_POINTS));
    for (i, sample) in samples.into_iter().enumerate() {
        if i < recent
            && let Some(last) = out.last_mut()
            && last.at / 60 == sample.at / 60
        {
            *last = sample;
        } else {
            out.push(sample);
        }
    }
    let excess = out.len().saturating_sub(MAX_POINTS);
    out.drain(..excess);
    out
}

fn merge_samples(backfill: Vec<Sample>, live: Vec<Sample>, at: u64) -> Vec<Sample> {
    let oldest = at.saturating_sub(DAY);
    let mut merged: Vec<Sample> = backfill.into_iter().chain(live).filter(|s| s.at >= oldest).collect();
    // Stable sort keeps live samples after backfilled ones, so a shared timestamp keeps the live value.
    merged.sort_by_key(|s| s.at);
    let mut out: Vec<Sample> = Vec::with_capacity(merged.len());
    for sample in merged {
        if let Some(last) = out.last_mut()
            && last.at == sample.at
        {
            *last = sample;
        } else {
            out.push(sample);
        }
    }
    bound(out)
}

async fn history_for(home: &Arc<Home>, id: &str, wait: Duration) -> Vec<Sample> {
    let at = now();
    if !stream::valid_entity_id(id) || !id.starts_with("sensor.") {
        return live_samples(home, id, at);
    }
    if !known(home, id) {
        return live_samples(home, id, at);
    }
    let cached = {
        let r = home.recorder();
        r.cache.get(id).filter(|c| c.fetched_at.elapsed() < BACKFILL_TTL).map(|c| c.samples.clone())
    };
    let backfill = match cached {
        Some(samples) => Some(samples),
        None => {
            let sender = {
                let mut r = home.recorder();
                if !r.inflight.insert(id.to_owned()) {
                    None
                } else if let Some(sender) = r.requests.clone() {
                    Some(sender)
                } else {
                    r.inflight.remove(id);
                    None
                }
            };
            match sender {
                None => None,
                Some(sender) => {
                    let _guard = InflightGuard { home: Arc::clone(home), id: id.to_owned() };
                    let result = stream::fetch_history(sender, id.to_owned(), wait).await;
                    let result = result.map(bound);
                    if let Some(samples) = result.as_ref().filter(|_| known(home, id)) {
                        home.recorder().cache.insert(
                            id.to_owned(),
                            CachedHistory { fetched_at: Instant::now(), samples: samples.clone() },
                        );
                    }
                    result
                }
            }
        }
    };
    let at = now();
    let live = live_samples(home, id, at);
    merge_samples(backfill.unwrap_or_default(), live, at)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn even_maximally_escaped_display_fields_fit_the_compact_budget() {
        let row = Entity {
            entity_id: format!("select.{}", "a".repeat(248)),
            area: Some("\0".repeat(256)),
            disabled: false,
            state: "\0".repeat(1024),
            attributes: json!({"friendly_name":"\0".repeat(384),
                "unit_of_measurement":"\0".repeat(64),"device_class":"\0".repeat(64),
                "options":["x".repeat(12000)]}),
            updated: String::new(),
            wire_bytes: 0,
            limited: false,
        }
        .publish()
        .unwrap();
        assert!(row.wire_bytes > ROW_BUDGET);
        let small = row.compact();
        assert_eq!(small.state, row.state);
        assert_eq!(small.area, row.area);
        assert!(small.limited && small.attributes.get("options").is_none());
        assert!(serde_json::to_vec(&small).unwrap().len() <= ROW_BUDGET);
        let view = View {
            revision: u64::MAX,
            stale: true,
            outage: Some(Outage { since: u64::MAX, reason: "Home Assistant stream auth timeout" }),
            entities: vec![&small; MAX_ENTITIES],
        };
        assert!(serde_json::to_vec(&view).unwrap().len() <= MAX_REPLY);
    }

    #[test]
    fn history_expires_old_points_bounds_bursts_and_ignores_unavailable() {
        let mut s = Snapshot::default();
        let id = "sensor.power";
        s.entities.insert(
            id.into(),
            Entity {
                entity_id: id.into(),
                area: None,
                disabled: false,
                state: "123".into(),
                attributes: json!({}),
                updated: String::new(),
                wire_bytes: 0,
                limited: false,
            }
            .publish()
            .unwrap(),
        );
        let t = now();
        s.history.insert(id.into(), (0..=1441).rev().map(|i| Sample { at: t - i * 60, value: 1. }).collect());
        for _ in 0..2000 {
            s.sample(id);
        }
        let n = s.history[id].len();
        assert!((1440..=MAX_POINTS).contains(&n));
        assert!(s.history[id][0].at + DAY >= t);
        Arc::make_mut(s.entities.get_mut(id).unwrap()).state = "unavailable".into();
        s.sample(id);
        assert_eq!(s.history[id].len(), n);
        assert_eq!(s.history[id].back().unwrap().value, 123.);
    }
}
