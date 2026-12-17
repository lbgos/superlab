//! On-demand llama-swap snapshots. No background reader or database.
use crate::{AppState, now, services};
use anyhow::{Result, ensure};
use axum::{Extension, Json, Router, extract::DefaultBodyLimit, http::StatusCode, routing::get};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, VecDeque},
    io::Read,
    os::unix::fs::MetadataExt,
    path::PathBuf,
    process::{Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    address: String,
    header_file: Option<PathBuf>,
    exporter: Option<String>,
    #[serde(default)]
    endpoints: BTreeMap<String, String>,
}

pub(crate) fn name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 100
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

impl Config {
    pub fn validate(&self) -> Result<()> {
        for addr in [&self.address].into_iter().chain(self.exporter.iter()).chain(self.endpoints.values()) {
            ensure!(services::valid_address(addr), "invalid local models URL");
        }
        ensure!(self.endpoints.keys().all(|s| name(s)), "invalid model");
        if let Some(path) = &self.header_file {
            ensure!(
                path.is_absolute() && path.canonicalize()? == *path,
                "expected absolute header path without symlinks"
            );
            let meta = path.symlink_metadata()?;
            // SAFETY: geteuid takes no arguments.
            ensure!(
                meta.is_file()
                    && meta.uid() == unsafe { libc::geteuid() }
                    && meta.mode() & 0o077 == 0
                    && meta.len() <= 4096,
                "expected owner-only header file"
            );
        }
        Ok(())
    }
    fn curl(&self, path: &str, seconds: u64) -> Result<Command> {
        self.validate()?;
        let mut c = services::curl(seconds);
        c.args(["--connect-timeout", "1", "--max-filesize", "2097152"]);
        if let Some(file) = &self.header_file {
            let mut header = std::ffi::OsString::from("@");
            header.push(file);
            c.arg("--header").arg(header);
        }
        c.arg("--url").arg(format!("{}{path}", self.address.trim_end_matches('/')));
        Ok(c)
    }

    fn get(&self, path: &str) -> Option<Value> {
        let bytes = crate::advice::run_bounded(self.curl(path, 2).ok()?, &[], 2 << 20, Duration::from_secs(3)).ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    // The SSE feed also includes logs. Pipe it straight into a fixed, anchored
    // allowlist outside the hub. Only a numeric counter can reach our stdout.
    fn inflight(&self) -> Option<u32> {
        let mut child = self.curl("/api/events", 2).ok()?.arg("--no-buffer").stdout(Stdio::piped()).spawn().ok()?;
        let line = Command::new("/usr/bin/grep")
            .env_clear()
            .args(["-m1", "-E", r#"^data:\{"type":"inflight","data":"\{\\"total\\":[0-9]{1,9}\}"\}$"#])
            .stdin(child.stdout.take()?)
            .output();
        let _ = child.kill();
        let _ = child.wait();
        let bytes = line.ok()?.stdout;
        let event: Value = serde_json::from_slice(bytes.strip_prefix(b"data:")?).ok()?;
        let data: Value = serde_json::from_str(event["data"].as_str()?).ok()?;
        data["total"].as_u64()?.try_into().ok()
    }

    fn catalog(&self) -> Option<Vec<String>> {
        let v = self.get("/v1/models")?;
        Some(
            v["data"]
                .as_array()?
                .iter()
                .filter_map(|m| m["id"].as_str())
                .filter(|s| name(s))
                .take(128)
                .map(String::from)
                .collect(),
        )
    }

    fn telemetry(&self) -> Option<Telemetry> {
        let mut cmd = services::curl(2);
        cmd.args(["--connect-timeout", "1", "--url", self.exporter.as_ref()?]);
        let bytes = crate::advice::run_bounded(cmd, &[], 128 << 10, Duration::from_secs(3)).ok()?;
        serde_json::from_slice(&bytes).ok()
    }
}

#[derive(Serialize, Deserialize)]
#[serde(try_from = "Value")]
struct Telemetry {
    ram: Option<Ram>,
    gpus: Vec<Gpu>,
    sizes: BTreeMap<String, u64>,
    slots: Vec<Slot>,
    queue: Option<u32>,
}
// The exporter reports RAM in MiB, just like VRAM. A missing per-model
// amount is unknown, never inferred from the file size or GPU allocation.
#[derive(Serialize)]
struct Ram {
    used: u64,
    free: u64,
    models: BTreeMap<String, u64>,
}
impl Ram {
    fn read(v: &Value) -> Option<Self> {
        let used = count(&v["used"], MAX_MEMORY_MIB)?;
        let free = count(&v["free"], MAX_MEMORY_MIB - used)
            .or_else(|| count(&v["total"], MAX_MEMORY_MIB)?.checked_sub(used))?;
        (used + free > 0).then(|| Self { used, free, models: amounts(&v["models"], used, name) })
    }
}
#[derive(Serialize)]
struct Gpu {
    name: String,
    used: u64,
    free: u64,
    util: Option<u32>,
    temp: Option<u32>,
    power: Option<f64>,
    models: BTreeMap<String, u64>,
    services: BTreeMap<String, u64>,
}
#[derive(Serialize)]
struct Slot {
    model: String,
    busy: bool,
    context: Option<u64>,
    used: Option<u64>,
    generated: Option<u64>,
    speed: Option<f64>,
}

#[derive(Serialize)]
struct Tokens {
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    cache_tokens: Option<u64>,
    draft_tokens: Option<u64>,
    draft_acc_tokens: Option<u64>,
    prompt_per_second: Option<f64>,
    tokens_per_second: Option<f64>,
}
// Limits allow large accelerators and long contexts while rejecting overflow,
// corrupt readings and sentinel values independently of neighbouring fields.
const MAX_MEMORY_MIB: u64 = 1024 * 1024;
const MAX_TOKENS: u64 = 64 * 1024 * 1024;
fn count(v: &Value, max: u64) -> Option<u64> {
    v.as_u64().filter(|&n| n <= max)
}
fn rate(v: &Value, max: f64) -> Option<f64> {
    v.as_f64().filter(|n| (0.0..max).contains(n))
}
fn amounts(v: &Value, max: u64, valid: impl Fn(&str) -> bool) -> BTreeMap<String, u64> {
    v.as_object()
        .into_iter()
        .flatten()
        .filter_map(|(k, v)| {
            if !valid(k) {
                return None;
            }
            Some((k.clone(), count(v, max)?))
        })
        .collect()
}
fn gpu_name(s: &str) -> bool {
    !s.trim().is_empty() && s.len() <= 80 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b" -_().".contains(&b))
}
impl TryFrom<Value> for Telemetry {
    type Error = &'static str;
    fn try_from(v: Value) -> Result<Self, Self::Error> {
        let ram = Ram::read(&v["ram"]);
        if ram.is_none()
            && !v["gpus"].is_array()
            && !v["slots"].is_array()
            && !v["sizes"].is_object()
            && !v["queue"].is_u64()
        {
            return Err("missing telemetry");
        }
        let gpus = v["gpus"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|g| {
                let card = g["name"].as_str().filter(|s| gpu_name(s))?;
                let used = count(&g["used"], MAX_MEMORY_MIB)?;
                let free = count(&g["free"], MAX_MEMORY_MIB - used)?;
                Some(Gpu {
                    name: card.to_owned(),
                    used,
                    free,
                    util: count(&g["util"], 100).map(|n| n as u32),
                    temp: count(&g["temp"], 150).map(|n| n as u32),
                    power: rate(&g["power"], 5000.),
                    models: amounts(&g["models"], used, name),
                    services: amounts(&g["services"], used, gpu_name),
                })
            })
            .collect();
        let slots = v["slots"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|s| {
                let context = count(&s["context"], MAX_TOKENS).filter(|&n| n > 0);
                Some(Slot {
                    model: s["model"].as_str().filter(|s| name(s))?.into(),
                    busy: s["busy"].as_bool()?,
                    context,
                    used: count(&s["used"], context.unwrap_or(MAX_TOKENS)),
                    generated: count(&s["generated"], MAX_TOKENS),
                    speed: rate(&s["speed"], 1_000_000.),
                })
            })
            .collect();
        Ok(Self {
            ram,
            gpus,
            slots,
            sizes: amounts(&v["sizes"], 16 << 40, name),
            queue: count(&v["queue"], 100_000).map(|n| n as u32),
        })
    }
}
impl Tokens {
    fn read(v: &Value) -> Option<Self> {
        let fields = v.as_object()?;
        let tokens = |key: &str| count(fields.get(key)?, MAX_TOKENS);
        let draft_tokens = tokens("draft_tokens");
        let input_tokens = tokens("input_tokens");
        Some(Self {
            input_tokens,
            output_tokens: tokens("output_tokens"),
            draft_tokens,
            cache_tokens: tokens("cache_tokens"),
            draft_acc_tokens: tokens("draft_acc_tokens").filter(|&n| draft_tokens.is_none_or(|d| n <= d)),
            prompt_per_second: rate(&v["prompt_per_second"], 10_000_000.),
            tokens_per_second: rate(&v["tokens_per_second"], 1_000_000.),
        })
    }
}

#[derive(Serialize)]
struct Request {
    at: u64,
    model: String,
    status: u16,
    duration_ms: u64,
    tokens: Option<Tokens>,
}

// Go time.Time marshals to RFC3339 with optional fractional seconds.
fn epoch(s: &str) -> Option<u64> {
    if !s.is_ascii() || s.len() > 40 {
        return None;
    }
    let (date, zone) = s.split_at_checked(19)?;
    let offset = if let Some(frac) = zone.strip_prefix('.') {
        frac.trim_start_matches(|c: char| c.is_ascii_digit())
    } else {
        zone
    };
    let text = std::ffi::CString::new(format!("{date}{offset}")).ok()?;
    // SAFETY: both strings are NUL terminated and the zero-initialized tm is writable.
    unsafe {
        let mut tm = std::mem::zeroed::<libc::tm>();
        let end = libc::strptime(text.as_ptr(), c"%Y-%m-%dT%H:%M:%S%z".as_ptr(), &mut tm);
        if end.is_null() || *end != 0 {
            return None;
        }
        let offset = tm.tm_gmtoff;
        (libc::timegm(&mut tm) - offset).try_into().ok()
    }
}

#[derive(Default)]
struct History {
    requests: BTreeMap<(u64, u64), Request>,
    actions: VecDeque<Value>,
    pending: Option<(String, Operation, Instant)>,
}
impl History {
    fn add(&mut self, rows: &[Value], at: u64) {
        let cutoff = at.saturating_sub(86400);
        self.requests.retain(|(t, _), _| *t >= cutoff);
        for row in rows {
            let Some(time) = row["timestamp"].as_str().and_then(epoch).filter(|t| *t >= cutoff && *t <= at + 60) else {
                continue;
            };
            let Some(model) = row["model"].as_str().filter(|s| name(s)) else { continue };
            let (Some(id), Some(code), Some(duration_ms)) =
                (row["id"].as_u64(), row["resp_status_code"].as_u64(), row["duration_ms"].as_u64())
            else {
                continue;
            };
            if !(100..=599).contains(&code) || duration_ms > 86_400_000 {
                continue;
            }
            self.requests.insert(
                (time, id),
                Request {
                    at: time,
                    model: model.into(),
                    status: code as u16,
                    duration_ms,
                    tokens: Tokens::read(&row["tokens"]),
                },
            );
            if self.requests.len() > 4096 {
                self.requests.pop_first();
            }
        }
        self.actions.retain(|a| a["at"].as_u64().is_some_and(|t| t >= cutoff));
    }
}

struct Server {
    config: Config,
    history: Mutex<History>,
    read: Mutex<()>,
}

impl Server {
    fn snapshot(&self) -> Option<Value> {
        let _guard = self.read.try_lock().ok()?;
        let c = &self.config;
        let mut models = c.catalog()?;
        let running = c.get("/running")?;
        let running = running["running"].as_array()?;
        models.sort_by_key(|m| !running.iter().any(|r| r["model"] == *m));
        let models: Vec<_> = models
            .iter()
            .map(|model| {
                let row = running.iter().find(|r| r["model"] == *model);
                let state = match row.and_then(|r| r["state"].as_str()) {
                    Some("ready") => "ready",
                    Some("starting" | "loading") => "loading",
                    Some("stopping") => "stopping",
                    Some("failed") => "failed",
                    _ if row.is_some() => "unknown",
                    _ => "available",
                };
                let endpoint = c
                    .endpoints
                    .get(model)
                    .cloned()
                    .unwrap_or_else(|| format!("{}/v1", c.address.trim_end_matches('/')));
                json!({"name":model,"state":state,"ttl":row.and_then(|r|count(&r["ttl"],31_536_000)),"endpoint":endpoint})
            })
            .collect();
        let (metrics, inflight, telemetry) = std::thread::scope(|s| {
            let counter = s.spawn(|| c.inflight().filter(|&n| n <= 100_000));
            let gpu = s.spawn(|| c.telemetry());
            (c.get("/api/metrics"), counter.join().ok().flatten(), gpu.join().ok().flatten())
        });
        let at = now();
        let rows = metrics.as_ref().and_then(Value::as_array);
        let mut h = self.history.lock().ok()?;
        h.add(rows.map_or(&[], Vec::as_slice), at);
        let pending = h.pending.as_ref().map(
            |(name, operation, start)| json!({"model":name,"action":operation,"seconds":start.elapsed().as_secs(), "limit":operation.limit()}),
        );
        // Keep the rolling window for recovery, but never serve it during an outage.
        let requests: Vec<_> = if rows.is_some() { h.requests.values().rev().collect() } else { vec![] };
        Some(json!({
            "models":models, "requests":requests, "loads":h.actions, "pending":pending,"now":at,
            "inflight":inflight, "history_unavailable":rows.is_none(),
            "telemetry_unavailable":c.exporter.is_some() && telemetry.is_none(),
            "telemetry":telemetry,
        }))
    }
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Operation {
    Load,
    Unload,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Control {
    model: String,
    action: Operation,
}

// Model loading can include eviction and reading tens of GiB from disk.
const LOAD_SECONDS: u64 = 180;
const UNLOAD_SECONDS: u64 = 30;
impl Operation {
    fn limit(self) -> u64 {
        match self {
            Self::Load => LOAD_SECONDS,
            Self::Unload => UNLOAD_SECONDS,
        }
    }
    fn verify(self, model: &str, listing: Option<&Value>) -> Option<&'static str> {
        let Some(rows) = listing.and_then(|v| v["running"].as_array()) else {
            return Some("Status unavailable");
        };
        let row = rows.iter().find(|r| r["model"] == model);
        match self {
            Self::Load if row.is_some_and(|r| r["state"] == "ready") => None,
            Self::Load => Some("Not loaded"),
            Self::Unload if row.is_some() => Some("Still loaded"),
            Self::Unload if rows.iter().any(|r| r["model"].as_str().is_none()) => Some("Status unavailable"),
            Self::Unload => None,
        }
    }
}

fn run(config: &Config, action: Operation, model: &str) -> Result<Option<&'static str>> {
    let mut cmd = match action {
        Operation::Load => config.curl(&format!("/upstream/{model}/health"), action.limit())?,
        Operation::Unload => {
            let mut cmd = config.curl(&format!("/api/models/unload/{model}"), action.limit())?;
            cmd.args(["--request", "POST"]);
            cmd
        }
    };
    cmd.args(["--no-fail", "--write-out", "%{response_code}"]);
    // curl's exit code distinguishes a timeout (28) from refused connections.
    // Bound the body even on older curl versions without chunked size enforcement.
    let mut child = cmd.stdout(Stdio::piped()).spawn()?;
    let mut data = Vec::new();
    let read = child.stdout.take().unwrap().take(65537).read_to_end(&mut data);
    if read.is_err() || data.len() > 65536 {
        let _ = child.kill();
        let _ = child.wait();
        return Ok(Some("Invalid response"));
    }
    let status = child.wait()?;
    match status.code() {
        Some(0) => {}
        Some(28) => return Ok(Some("Timed out")),
        Some(63) => return Ok(Some("Invalid response")), // curl --max-filesize
        _ => return Ok(Some("Server unreachable")),
    }
    let error = action.verify(model, config.get("/running").as_ref());
    if error.is_none() || (data.len() >= 3 && data[data.len() - 3] == b'2') {
        return Ok(error);
    }

    let text = String::from_utf8_lossy(&data).to_ascii_lowercase();
    Ok(Some(if text.contains("out of memory") || text.contains("cuda_error_out_of_memory") {
        "Out of memory"
    } else if text.contains("no such file") {
        "File missing"
    } else if text.contains("timeout") {
        "Timed out"
    } else if matches!(action, Operation::Load) {
        "Load failed"
    } else {
        "Unload failed"
    }))
}

async fn control(Extension(server): Extension<Arc<Server>>, Json(req): Json<Control>) -> StatusCode {
    if !name(&req.model) {
        return StatusCode::BAD_REQUEST;
    }
    let c = server.clone();
    let model = req.model.clone();
    let Ok(Some(true)) =
        tokio::task::spawn_blocking(move || c.config.catalog().map(|list| list.contains(&model))).await
    else {
        return StatusCode::BAD_GATEWAY;
    };
    let start = Instant::now();
    {
        let Ok(mut history) = server.history.lock() else { return StatusCode::INTERNAL_SERVER_ERROR };
        if history.pending.is_some() {
            return StatusCode::CONFLICT;
        }
        history.pending = Some((req.model.clone(), req.action, start));
    }
    // Loads can outlive the HTTP request. Only an owner POST can start one.
    tokio::task::spawn_blocking(move || {
        let error = run(&server.config, req.action, &req.model).unwrap_or(Some("Server unreachable"));
        if let Ok(mut h) = server.history.lock() {
            h.pending = None;
            h.actions.push_front(json!({"at":now(),"model":req.model,"action":req.action,"duration_ms":start.elapsed().as_millis(),"error":error}));
            h.actions.truncate(256);
        }
    });
    StatusCode::ACCEPTED
}
async fn read(Extension(server): Extension<Arc<Server>>) -> Result<Json<Value>, StatusCode> {
    tokio::task::spawn_blocking(move || server.snapshot()).await.ok().flatten().map(Json).ok_or(StatusCode::BAD_GATEWAY)
}

pub fn router(state: &AppState) -> Router<AppState> {
    let Some(config) = state.monitor.settings.local_models.clone() else { return Router::new() };
    let server = Arc::new(Server { config, history: Mutex::default(), read: Mutex::default() });
    Router::new()
        .route("/api/local-models", get(read).post(control))
        .layer(DefaultBodyLimit::max(512))
        .layer(Extension(server))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_numbers_only() {
        let mut h = History::default();
        let t = epoch("2026-03-05T01:00:00.383+01:00").unwrap();
        assert_eq!(epoch("2026-03-05T00:00:00Z"), Some(t));
        let mut r = json!({"timestamp":"2026-03-05T00:00:00Z","model":"cedar","id":3,"resp_status_code":201,"duration_ms":372,
      "tokens":{"input_tokens":523,"output_tokens":155,"prompt_per_second":525.65,"tokens_per_second":100.5,"text":"discard"},"prompt":"discard","metadata":{"foo":"discard"}});
        h.add(&[r.clone(), r.clone()], t);
        assert_eq!(h.requests.len(), 1);
        let result = json!(h.requests.values().next());
        assert_eq!(result["duration_ms"], 372);
        assert_eq!(result["status"], 201);
        for k in ["input_tokens", "output_tokens", "prompt_per_second", "tokens_per_second"] {
            assert_eq!(result["tokens"][k], r["tokens"][k]);
        }
        assert!(!result.to_string().contains("discard"));
        for i in 0..4200 {
            r["id"] = json!(i);
            h.add(std::slice::from_ref(&r), t);
        }
        assert_eq!(h.requests.len(), 4096);
        h.add(&[], t + 86401);
        assert!(h.requests.is_empty());
    }
    #[test]
    fn paths_are_single_catalog_names() {
        for s in ["", "..", "name/health", "a?b", "a%2fb", "a#b", "a b", "-flag"] {
            assert!(!name(s))
        }
        assert!(name("cedar-v1.2_mini"));
    }
    #[test]
    fn ram_uses_reported_mib_only() {
        let t: Telemetry =
            serde_json::from_value(json!({"ram":{"used":2432,"total":8192,"models":{"oak":1024,"bad":4000}}})).unwrap();
        let ram = t.ram.unwrap();
        assert_eq!((ram.used, ram.free), (2432, 5760));
        assert_eq!(ram.models, BTreeMap::from([("oak".into(), 1024)]));
        assert!(Ram::read(&json!({"used":2432,"total":1024})).is_none());
    }
    #[test]
    fn malformed_readings_are_isolated() {
        let data:Telemetry=serde_json::from_value(json!({
            "gpus":[{"name":"Atlas","used":310,"free":202,"util":101,"temp":4000000000u64,"power":1e300,"models":{"oak":300,"bad":-3}},{"name":"Incomplete"},{"name":"Broken","used":-1,"free":15}],
            "slots":[{"model":"oak","busy":true,"context":2048,"used":9000,"generated":789,"speed":-4}],
            "queue":4000000000u64,"sizes":{"oak":1024,"huge":u64::MAX}
        })).unwrap();
        assert_eq!(data.gpus.len(), 1);
        let card = &data.gpus[0];
        assert_eq!((card.util, card.temp, card.power), (None, None, None));
        assert_eq!(card.models["oak"], 300);
        assert_eq!(data.sizes.len(), 1);
        assert_eq!(data.queue, None);
        assert_eq!(data.slots[0].used, None);
        assert_eq!(data.slots[0].speed, None);
        assert_eq!(data.slots[0].generated, Some(789));
    }

    #[test]
    fn unlisted_gpu_model_names_are_preserved() {
        let t: Telemetry = serde_json::from_value(json!({
            "gpus": [{"name":"Example GPU A","used":12288,"free":4096,"models":{"maple-1.5":12288}}]
        }))
        .unwrap();
        assert_eq!(t.gpus[0].models, BTreeMap::from([("maple-1.5".into(), 12288)]));
        assert!(t.gpus[0].services.is_empty());
    }

    #[test]
    fn invalid_context_preserves_busy_slot_and_independent_readings() {
        for context in [Value::Null, json!(-1), json!("bad"), json!(0), json!(MAX_TOKENS + 1)] {
            let t: Telemetry = serde_json::from_value(json!({"slots":[{"model":"oak","busy":true,
                "context":context,"used":88,"generated":22,"speed":14.5}]}))
            .unwrap();
            let slots = json!(t.slots);
            assert_eq!(
                slots[0],
                json!({"model":"oak","busy":true,"context":null,"used":88,"generated":22,"speed":14.5})
            );
        }
    }
    #[test]
    fn invalid_token_counters_do_not_erase_good_ones() {
        let mut h = History::default();
        let time = "2026-03-05T00:00:00Z";
        h.add(&[json!({"timestamp":time,"model":"oak","id":1,"resp_status_code":200,"duration_ms":32,
          "tokens":{"input_tokens":u64::MAX,"output_tokens":58,"prompt_per_second":-8,"tokens_per_second":1e300,"draft_tokens":3,"draft_acc_tokens":99}})],epoch(time).unwrap());
        let tokens = h.requests.values().next().unwrap().tokens.as_ref().unwrap();
        assert_eq!((tokens.input_tokens, tokens.output_tokens), (None, Some(58)));
        assert_eq!((tokens.prompt_per_second, tokens.tokens_per_second), (None, None));
        assert_eq!(tokens.draft_acc_tokens, None);
    }
    #[test]
    fn verify_only_the_requested_transition() {
        let loaded = json!({"running":[{"model":"oak","state":"ready"}]});
        let gone = json!({"running":[]});
        assert_eq!(Operation::Load.verify("oak", Some(&loaded)), None);
        assert_eq!(Operation::Load.verify("pine", Some(&loaded)), Some("Not loaded"));
        assert_eq!(Operation::Load.verify("oak", Some(&gone)), Some("Not loaded"));
        assert_eq!(Operation::Unload.verify("oak", Some(&loaded)), Some("Still loaded"));
        assert_eq!(Operation::Unload.verify("oak", Some(&gone)), None);
        assert_eq!(Operation::Unload.verify("oak", None), Some("Status unavailable"));
    }
}
