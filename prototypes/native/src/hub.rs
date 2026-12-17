use serde::{Deserialize, de::DeserializeOwned};
use serde_json::Value;
use std::{sync::Mutex, time::Duration};
use ureq::{
    Agent, Body,
    http::{Request, Response},
};

pub mod power;
mod storage;
pub(crate) use storage::cache::Binding;

#[derive(Deserialize, serde::Serialize)]
pub struct Status {
    #[serde(default)]
    pub home: bool,
    #[serde(default)]
    pub local_models: bool,
    pub services: Option<crate::view::services::Services>,
    pub generated_at: u64,
    pub hosts: Vec<Host>,
    pub guests: Vec<Guest>,
    pub storage: Vec<Pool>,
    pub alerts: Vec<Alert>,
    // Current hubs have a read-only log. Only older hubs report approvals.
    #[serde(skip_serializing)]
    proposals: Option<Proposals>,
}

#[derive(Deserialize)]
struct Proposals {
    #[serde(default)]
    pending: usize,
}

#[derive(Deserialize, serde::Serialize)]
pub struct Alert {
    pub subject: String,
    pub kind: String,
    pub message: String,
}

#[derive(Deserialize, serde::Serialize)]
pub struct Host {
    pub id: String,
    pub kind: String,
    pub ok_at: Option<u64>,
    pub error: Option<String>,
    stale: bool,
    report: Option<Report>,
}

#[derive(Deserialize, serde::Serialize)]
pub struct Report {
    pub collected_us: Option<u64>,
    pub cpu: Option<Cpu>,
    pub memory: Option<Memory>,
    pub uptime_secs: Option<u64>,
}

#[derive(Deserialize, serde::Serialize)]
pub struct Cpu {
    pub busy_pct: f64,
    pub cores: Option<u32>,
}

#[derive(Deserialize, serde::Serialize)]
pub struct Memory {
    pub used_bytes: u64,
    pub total_bytes: u64,
}

#[derive(Deserialize, serde::Serialize)]
pub struct Traffic {
    pub rx_bytes_s: Option<f64>,
    pub tx_bytes_s: Option<f64>,
}

#[derive(Deserialize, serde::Serialize)]
pub struct Guest {
    // Absent on older hubs. An object with null rates is a new hub still sampling.
    pub traffic: Option<Traffic>,
    pub host: String,
    pub name: Option<String>,
    pub vmid: Option<u32>,
    pub kind: Option<String>,
    pub stale: bool,
    pub template: bool,
    #[serde(default)]
    pub locked: bool,
    pub status: String,
    pub cpu_pct: Option<f64>,
    pub mem_used_bytes: Option<u64>,
    pub mem_total_bytes: Option<u64>,
}

impl Guest {
    pub fn key(&self) -> String {
        crate::shell::identity::guest_key(&self.host, self.vmid, self.name.as_deref().unwrap_or_default())
    }

    pub fn identity(&self) -> String {
        let kind = match self.kind.as_deref() {
            Some("container") => "CT",
            Some("vm") => "VM",
            _ => "Guest",
        };
        self.vmid.map_or_else(|| kind.to_owned(), |id| format!("{kind} {id}"))
    }

    pub fn label(&self) -> String {
        self.name.clone().filter(|n| !n.is_empty()).unwrap_or_else(|| self.identity())
    }

    pub fn state(&self, host: &Host) -> &str {
        if self.stale || host.fresh().is_none() { "stale" } else { &self.status }
    }
}

#[derive(Deserialize, serde::Serialize)]
pub struct Pool {
    pub host: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub kind: String,
    pub stale: bool,
    pub status: String,
    pub used_bytes: Option<u64>,
    pub available_bytes: Option<u64>,
}

pub fn network_share(kind: &str) -> bool {
    matches!(
        kind.to_ascii_lowercase().as_str(),
        "cifs"
            | "smb3"
            | "smbfs"
            | "nfs"
            | "nfs4"
            | "sshfs"
            | "fuse.sshfs"
            | "davfs"
            | "davfs2"
            | "fuse.davfs"
            | "ceph"
            | "cephfs"
            | "glusterfs"
            | "fuse.glusterfs"
            | "fuse.rclone"
            | "fuse.s3fs"
    )
}

impl Pool {
    pub fn pct(&self, host: &Host) -> Option<f64> {
        host.fresh()?;
        if self.stale || self.status == "unavailable" {
            return None;
        }
        let used = self.used_bytes? as f64;
        let total = used + self.available_bytes? as f64;
        (total > 0.).then_some(100. * used / total)
    }
}

impl Host {
    pub fn fresh(&self) -> Option<&Report> {
        self.report.as_ref().filter(|_| !self.stale && self.error.is_none())
    }

    pub fn label(&self) -> &str {
        if self.error.is_some() {
            "Unreachable"
        } else if self.report.is_none() {
            "No data yet"
        } else if self.stale {
            "Stale"
        } else {
            self.platform()
        }
    }

    pub fn platform(&self) -> &str {
        match self.kind.as_str() {
            "proxmox" => "Proxmox",
            "macos" => "macOS",
            "linux" => "Linux",
            kind => kind,
        }
    }
}

impl Report {
    pub fn memory_pct(&self) -> Option<f64> {
        let m = self.memory.as_ref()?;
        (m.total_bytes > 0).then(|| 100.0 * m.used_bytes as f64 / m.total_bytes as f64)
    }
}

impl Status {
    // A separately monitored VM or container belongs to its Proxmox host.
    // Ambiguous names and VMIDs must not hide a physical host.
    pub fn nested(&self, host: &Host) -> bool {
        let hosts: Vec<_> = self.hosts.iter().map(|h| (h.id.as_str(), h.kind.as_str())).collect();
        let guests: Vec<_> = self.guests.iter().filter(|g| !g.template).map(crate::view::tenant).collect();
        crate::shell::identity::parent(&host.id, &host.kind, &hosts, &guests).is_some()
    }

    pub fn guests_on(&self, host: &Host) -> impl Iterator<Item = &Guest> + Clone {
        self.guests.iter().filter(move |g| g.host == host.id && !g.template)
    }

    pub fn guests(&self, host: &Host) -> (usize, usize) {
        let guests = self.guests_on(host);
        let running = guests.clone().filter(|g| g.state(host) == "running");
        (running.count(), guests.count())
    }

    pub fn fullest(&self, host: &Host) -> Option<(f64, &Pool)> {
        self.storage
            .iter()
            .filter(|p| p.host == host.id && !(host.kind == "linux" && network_share(&p.kind)))
            .filter_map(|p| Some((p.pct(host)?, p)))
            .max_by(|a, b| a.0.total_cmp(&b.0))
    }

    pub fn disk_pct(&self, host: &Host) -> Option<f64> {
        self.fullest(host).map(|(pct, _)| pct)
    }
}

#[derive(Deserialize, serde::Serialize)]
pub struct History {
    pub from: u64,
    pub to: u64,
    interval_secs: u64,
    hosts: Vec<Series>,
}

#[derive(Deserialize, serde::Serialize)]
struct Series {
    host: String,
    samples: Vec<Sample>,
}

#[derive(Deserialize, serde::Serialize)]
struct Sample {
    t: u64,
    cpu_busy_pct: Option<f64>,
    mem_used_frac: Option<f64>,
}

impl History {
    pub(crate) fn valid(&self) -> bool {
        self.from < self.to && self.interval_secs > 0
    }
    // A minute may cover multiple columns. Never extend it to the next report.
    pub fn columns(&self, host: &str, memory: bool, width: usize) -> Vec<Option<f64>> {
        let mut bins = vec![(0.0, 0_u32); width];
        if let Some(series) = self.hosts.iter().find(|s| s.host == host) {
            let span = u128::from(self.to - self.from);
            let position = |t: u64| u128::from(t.clamp(self.from, self.to) - self.from) * width as u128;
            for sample in &series.samples {
                let value = if memory { sample.mem_used_frac.map(|v| v * 100.0) } else { sample.cpu_busy_pct };
                let Some(pct) = value else { continue };
                let left = (position(sample.t) / span) as usize;
                let right = position(sample.t.saturating_add(self.interval_secs)).div_ceil(span) as usize;
                for bin in bins.iter_mut().take(right).skip(left) {
                    bin.0 += pct;
                    bin.1 += 1;
                }
            }
        }
        bins.into_iter().map(|(sum, count)| (count > 0).then(|| sum / f64::from(count))).collect()
    }
}

#[derive(Deserialize, serde::Serialize)]
pub struct Fleet {
    pub status: Status,
    pub history: Option<History>,
    #[serde(skip)]
    pub power: power::Power,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Failure {
    Login,
    Expired,
    Unavailable,
    Unreachable,
}

pub fn origin(raw: &str) -> Option<String> {
    // Reject URL syntax that a forgiving parser would normalize away (including
    // empty userinfo, relative paths and alternate spellings of loopback IPs).
    let (scheme, authority) = raw.split_once("://")?;
    let authority = authority.strip_suffix('/').unwrap_or(authority);
    if authority.is_empty()
        || authority.len() > 260
        || authority.ends_with(':')
        || !authority.bytes().all(|b| b.is_ascii_alphanumeric() || b".-:[]_".contains(&b))
    {
        return None;
    }
    let url = url::Url::parse(raw).ok()?;
    if url.port() == Some(0) {
        return None;
    }
    match scheme {
        "https" => {}
        "http" if matches!(url.host_str()?, "127.0.0.1" | "[::1]") => {
            let port = authority.strip_prefix(url.host_str()?)?;
            if !port.is_empty() && !port.starts_with(':') {
                return None;
            }
        }
        _ => return None,
    }
    Some(url.origin().ascii_serialization())
}

fn api_path(path: &str) -> bool {
    let Some(tail) = path.strip_prefix("/api/") else { return false };
    let route = tail.split('?').next().unwrap();
    route != "auth/login"
        && !path.contains(['#', '\\'])
        && !path.contains(char::is_control)
        && route.split('/').all(|part| {
            let decoded = percent_encoding::percent_decode_str(part).decode_utf8();
            decoded.is_ok_and(|s| {
                !matches!(&*s, "" | "." | "..")
                    && !s.contains(['/', '\\', '%', '?', '#'])
                    && !s.contains(char::is_control)
            })
        })
}

fn agent() -> Agent {
    Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_connect(Some(Duration::from_secs(5)))
        .timeout_global(Some(Duration::from_secs(10)))
        .build()
        .into()
}

fn valid_secret(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn valid_cookie(base: &str, pair: &str) -> bool {
    pair.split_once('=').is_some_and(|(name, id)| {
        valid_secret(id)
            && (name == "superlab_session" || (name == "__Host-superlab_session" && base.starts_with("https://")))
    })
}

fn session_cookie<'a>(base: &str, line: &'a str) -> Option<&'a str> {
    let mut parts = line.split(';').map(str::trim);
    let pair = parts.next()?;
    let has = |attr: &str| parts.clone().any(|s| s.eq_ignore_ascii_case(attr));
    if !valid_cookie(base, pair)
        || !has("Path=/")
        || !has("HttpOnly")
        || has("Max-Age=0")
        || parts.clone().any(|s| s.to_ascii_lowercase().starts_with("domain="))
        || (has("Secure") && !base.starts_with("https://"))
        || (pair.starts_with("__Host-") && !has("Secure"))
    {
        return None;
    }
    Some(pair)
}

struct Session {
    cookie: String,
    csrf: String,
}

enum Transfer {
    Upload,
    Download,
}

pub struct Hub {
    base: String,
    agent: Agent,
    session: Mutex<Option<Session>>,
}

fn clear(base: &str, cookie: &str) {
    if let Ok(store) = storage::Store::open() {
        store.clear(base, cookie);
    }
}

fn csrf(response: &mut Response<Body>) -> Result<String, Failure> {
    #[derive(Deserialize)]
    struct Proof {
        csrf_token: String,
    }

    let bytes = response.body_mut().with_config().limit(4096).read_to_vec().map_err(|_| Failure::Unavailable)?;
    let proof: Proof = serde_json::from_slice(&bytes).map_err(|_| Failure::Unavailable)?;
    if !valid_secret(&proof.csrf_token) {
        return Err(Failure::Unavailable);
    }
    Ok(proof.csrf_token)
}

impl Hub {
    pub fn login(base: String, token: String) -> Result<Self, Failure> {
        let base = origin(&base).ok_or(Failure::Login)?;
        if token.trim().is_empty() || token.len() > 4096 {
            return Err(Failure::Login);
        }
        let agent = agent();
        let mut response = agent
            .post(format!("{base}/api/auth/login"))
            .header("Origin", &base)
            .header("Content-Type", "application/json")
            .send(serde_json::json!({"token": token.trim()}).to_string())
            .map_err(|_| Failure::Unreachable)?;
        if response.status() == 401 {
            return Err(Failure::Login);
        }
        if !response.status().is_success() {
            return Err(Failure::Unavailable);
        }
        let cookie = response
            .headers()
            .get_all("set-cookie")
            .iter()
            .filter_map(|h| h.to_str().ok())
            .find_map(|line| session_cookie(&base, line))
            .ok_or(Failure::Login)?
            .to_owned();
        let session = Session { cookie, csrf: csrf(&mut response)? };
        let saved = storage::Store::open().and_then(|store| store.save(&base, &session.cookie));
        let hub = Self { base, agent, session: Mutex::new(Some(session)) };
        // A read-only profile can still use the authenticated session in
        // memory. binding() only enables snapshots for a matching saved login.
        if let Err(e) = saved
            && !matches!(e.kind(), std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::ReadOnlyFilesystem)
        {
            hub.logout();
            return Err(Failure::Unavailable);
        }
        Ok(hub)
    }

    pub fn resume(base: String) -> Result<Self, Failure> {
        let base = origin(&base).ok_or(Failure::Login)?;
        let cookie = storage::Store::open().and_then(|store| store.read(&base)).map_err(|_| Failure::Login)?;
        if !valid_cookie(&base, &cookie) {
            clear(&base, &cookie);
            return Err(Failure::Login);
        }
        let agent = agent();
        let mut response = agent
            .get(format!("{base}/api/auth/session"))
            .header("Cookie", &cookie)
            .call()
            .map_err(|_| Failure::Unreachable)?;
        // load_session returns 401. A host guard can reject a request
        // with 403 before even examining the session.
        if response.status() == 401 {
            clear(&base, &cookie);
            return Err(Failure::Expired);
        }
        if !response.status().is_success() {
            return Err(Failure::Unavailable);
        }
        let session = Session { cookie, csrf: csrf(&mut response)? };
        Ok(Self { base, agent, session: Mutex::new(Some(session)) })
    }

    fn send(
        &self,
        session: &Session,
        method: &str,
        path: &str,
        body: Value,
        transfer: Option<Transfer>,
    ) -> Result<Response<Body>, ureq::Error> {
        let req = Request::builder()
            .method(method)
            .uri(format!("{}{path}", self.base))
            .header("Cookie", &session.cookie)
            .header("Accept", "application/json, text/plain");
        if method == "GET" {
            return self.agent.run(req.body(())?);
        }
        let req = req.header("Origin", &self.base).header("x-csrf-token", &session.csrf);
        if method == "DELETE" && body.is_null() {
            return self.agent.run(req.body(())?);
        }
        let req = req.header("Content-Type", "application/json").body(body.to_string())?;
        if let Some(direction) = transfer {
            let idle = Some(Duration::from_secs(30));
            let req = self
                .agent
                .configure_request(req)
                // The upstream leg can be silent after the upload body is fully sent.
                .timeout_per_read(if matches!(direction, Transfer::Upload) { None } else { idle })
                .timeout_per_write(idle)
                .timeout_global(Some(Duration::from_secs(300)))
                .build();
            return self.agent.run(req);
        }
        // Triage waits for up to 60s upstream. Both power calls probe inventory for up to 20s.
        let seconds = match path {
            "/api/triage" => 70,
            "/api/ask" => 21,
            "/api/power/preview" | "/api/power/execute" => 30,
            _ => return self.agent.run(req),
        };
        self.agent.run(self.agent.configure_request(req).timeout_global(Some(Duration::from_secs(seconds))).build())
    }

    pub fn logout(&self) {
        if let Some(session) = self.session.lock().unwrap().take() {
            clear(&self.base, &session.cookie);
            let _ = self.send(&session, "POST", "/api/auth/logout", serde_json::json!({}), None);
        }
    }

    pub fn upload(&self, path: &str, body: Value) -> (u16, Value) {
        self.request_with("POST", path, body, Some(Transfer::Upload))
    }

    pub fn download(&self, path: &str, body: Value) -> (u16, Value) {
        self.request_with("POST", path, body, Some(Transfer::Download))
    }

    pub fn request(&self, method: &str, path: &str, body: Value) -> (u16, Value) {
        self.request_with(method, path, body, None)
    }

    fn request_with(&self, method: &str, path: &str, body: Value, transfer: Option<Transfer>) -> (u16, Value) {
        if !matches!(method, "GET" | "POST" | "PUT" | "DELETE") || !api_path(path) {
            return (400, Value::Null);
        }
        let mut current = self.session.lock().unwrap();
        let Some(session) = current.as_ref() else { return (401, Value::Null) };
        let result = self.send(session, method, path, body, transfer);
        // A 403 may request a fresh proof. Preserve the cookie until 401 or explicit logout.
        if result.as_ref().is_ok_and(|r| r.status() == 401) || (path == "/api/auth/logout" && method == "POST") {
            clear(&self.base, &session.cookie);
            *current = None;
        }
        result.map_or((0, Value::Null), |response| decode(path, response))
    }

    fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T, Failure> {
        match self.request("GET", path, Value::Null) {
            (200..=299, value) => serde_json::from_value(value).map_err(|_| Failure::Unavailable),
            (401, _) => Err(Failure::Expired),
            (0, _) => Err(Failure::Unreachable),
            _ => Err(Failure::Unavailable),
        }
    }

    pub fn load(&self, minutes: u32) -> Result<Fleet, Failure> {
        let status = self.get("/api/status")?;
        let history = match self.get::<History>(&format!("/api/history?minutes={minutes}")) {
            Ok(h) if h.valid() => Some(h),
            Err(Failure::Expired) => return Err(Failure::Expired),
            _ => None,
        };
        let power = match self.get("/api/power/targets") {
            Ok(power) => power,
            Err(Failure::Expired) => return Err(Failure::Expired),
            Err(_) => power::Power::default(),
        };
        Ok(Fleet { status, history, power })
    }
}

fn decode(path: &str, mut response: Response<Body>) -> (u16, Value) {
    let mut status = response.status().as_u16();
    if status == 204 || (300..400).contains(&status) {
        return (status, Value::Null);
    }
    let headers = response.headers();
    if status == 200
        && path.split('?').next() == Some("/api/jobs")
        && headers.get("x-superlab-legacy-history").is_some_and(|v| v == "unavailable")
    {
        status = 206;
    }
    let ask = path == "/api/status" && headers.get("x-superlab-ask").is_some_and(|v| v == "1");
    let json =
        headers.get("content-type").and_then(|v| v.to_str().ok()).is_some_and(|v| v.starts_with("application/json"));
    let limit = if json { 16 * 1024 * 1024 } else { 1024 * 1024 };
    let bytes = match response.body_mut().with_config().limit(limit).read_to_vec() {
        Ok(bytes) => bytes,
        Err(_) if status >= 400 => return (status, Value::Null),
        Err(ureq::Error::BodyExceedsLimit(_)) => return (502, Value::Null),
        Err(_) => return (0, Value::Null),
    };
    if !json {
        return (status, Value::String(String::from_utf8_lossy(&bytes).into_owned()));
    }
    match serde_json::from_slice(&bytes) {
        Ok(Value::Object(mut fields)) if ask => {
            fields.insert("ask_enabled".into(), Value::Bool(true));
            (status, Value::Object(fields))
        }
        Ok(value) => (status, value),
        Err(_) => (if status < 300 { 502 } else { status }, Value::Null),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_send_credentials_to_explicit_secure_origins_or_loopback() {
        assert!(origin("http://127.0.0.1:9000").is_some());
        assert!(origin("http://[::1]:9000").is_some());
        assert!(origin("https://example.org/").is_some());
        for bad in [
            "http://example.org",
            "http://127.0.0.1@example.org",
            "https://user@example.org",
            "https://example.org/api",
            "https://@example.org/",
            "https://example.org/a/..",
            "https://example.org?token",
            "https://example.org#fragment",
            "http://127.1",
            "http://127.0.0.1.",
            "http://localhost",
            "http://127.0.0.1:0",
            "https://example.org\\@example.com",
        ] {
            assert!(origin(bad).is_none());
        }
    }

    #[test]
    fn only_relative_api_routes_allow_queries() {
        assert!(api_path("/api/notes/read?path=folder%2Fnote.md"));
        for path in [
            "https://other.org/api/status",
            "//other.org",
            "/api/../x",
            "/api/%2e%2E/x",
            "/api/%2fother",
            "/api/%5cother",
            "/api/a#b",
            "/api/%250a",
        ] {
            assert!(!api_path(path));
        }
    }

    #[test]
    fn secure_cookie_requires_https_and_host_scope() {
        let https = "https://example.org";
        let http = "http://127.0.0.1";
        let cookie = format!("__Host-superlab_session={}; Path=/; HttpOnly; SameSite=Strict", "a".repeat(64));
        let secure = format!("{cookie}; Secure");
        assert!(session_cookie(https, &secure).is_some());
        assert!(session_cookie(https, &cookie).is_none());
        assert!(session_cookie(http, &secure).is_none());
        assert!(session_cookie(https, &format!("{secure}; Domain=example.org")).is_none());
        assert!(session_cookie(http, &cookie.replace("__Host-", "")).is_some());
    }

    #[test]
    fn text_is_bounded_and_redirects_are_never_followed() {
        let text =
            |body| Response::builder().header("content-type", "text/plain").body(Body::builder().data(body)).unwrap();
        assert_eq!(decode("/api/example", text("123".to_string())), (200, Value::String("123".into())));
        assert_eq!(decode("/api/example", text("a".repeat(1024 * 1024 + 1))), (502, Value::Null));
        assert_eq!(agent().config().max_redirects(), 0);
    }

    #[test]
    fn transfer_outlives_the_normal_deadline_while_the_peer_keeps_moving_bytes() {
        use std::io::{BufRead, BufReader, Read, Write};
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let peer = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = BufReader::new(&stream);
            let mut length = 0;
            for line in request.by_ref().lines() {
                let line = line.unwrap();
                if line.is_empty() {
                    break;
                }
                if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length: ") {
                    length = n.parse::<usize>().unwrap();
                }
            }
            assert!(length > 0);
            request.read_exact(&mut vec![0; length]).unwrap();
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 4\r\n\r\n")
                .unwrap();
            for byte in b"true" {
                std::thread::sleep(Duration::from_millis(50));
                if stream.write_all(&[*byte]).is_err() {
                    break;
                }
            }
        });
        let hub = Hub {
            base,
            agent: Agent::config_builder().proxy(None).timeout_global(Some(Duration::from_millis(120))).build().into(),
            session: Mutex::new(Some(Session { cookie: "fixture".into(), csrf: "fixture".into() })),
        };
        let response = hub.download("/api/file?request=1", serde_json::json!({"offset":0}));
        peer.join().unwrap();
        assert_eq!(response, (200, Value::Bool(true)));
    }

    #[test]
    fn partial_job_history_preserves_the_list() {
        let list = serde_json::json!([{"id":"j1"}]);
        for (partial, status) in [(false, 200), (true, 206)] {
            let mut res = Response::builder().header("content-type", "application/json");
            if partial {
                res = res.header("x-superlab-legacy-history", "unavailable");
            }
            let res = res.body(Body::builder().data(list.to_string())).unwrap();
            assert_eq!(decode("/api/jobs?limit=100", res), (status, list.clone()));
        }
    }

    #[test]
    fn stale_reports_hide_live_values_and_templates_do_not_count() {
        let mut status: Status = serde_json::from_str(
            r#"{
            "generated_at":60, "alerts":[],
            "hosts":[{"id":"h","kind":"proxmox","stale":true,"report":{
                "cpu":{"busy_pct":2.0,"cores":null},"memory":{"total_bytes":200,"used_bytes":75}}}],
            "guests":[{"host":"h","stale":false,"template":false,"status":"running"},
                      {"host":"h","stale":false,"template":true,"status":"running"}],
            "storage":[{"host":"h","stale":false,"status":"available","used_bytes":4,"available_bytes":1},
                       {"host":"h","stale":false,"status":"unavailable","used_bytes":8,"available_bytes":1}]
        }"#,
        )
        .unwrap();
        let h = &status.hosts[0];
        assert!(h.fresh().is_none());
        assert_eq!(status.guests(h), (0, 1));
        assert_eq!(status.disk_pct(h), None);
        status.hosts[0].stale = false;
        let h = &status.hosts[0];
        assert_eq!(status.guests(h), (1, 1));
        assert_eq!(status.disk_pct(h), Some(80.));
        assert_eq!(h.fresh().unwrap().memory_pct(), Some(37.5));
    }

    #[test]
    fn linux_disk_excludes_network_mounts_without_hiding_their_usage() {
        let mut status:Status=serde_json::from_value(serde_json::json!({
            "generated_at":1,"alerts":[],"guests":[],
            "hosts":[{"id":"laptop","kind":"linux","stale":false,"report":{}}],
            "storage":[
                {"host":"laptop","name":"/","kind":"ext4","status":"available","stale":false,"used_bytes":84,"available_bytes":16},
                {"host":"laptop","name":"/mnt/share","kind":"CIFS","status":"available","stale":false,"used_bytes":88,"available_bytes":12},
                {"host":"laptop","name":"/mnt/remote","kind":"fuse.sshfs","status":"available","stale":false,"used_bytes":100,"available_bytes":0}
            ]
        })).unwrap();
        let host = &status.hosts[0];
        assert_eq!(status.disk_pct(host), Some(84.));
        assert_eq!(status.storage[2].pct(host), Some(100.));
        status.storage[0].stale = true;
        assert_eq!(status.disk_pct(host), None);
        for kind in ["proxmox", "macos"] {
            status.hosts[0].kind = kind.into();
            assert_eq!(status.disk_pct(&status.hosts[0]), Some(100.));
        }
    }

    #[test]
    fn zeros_are_real_samples_but_missing_minutes_and_metrics_stay_empty() {
        let history: History = serde_json::from_str(
            r#"{"from":60,"to":240,"interval_secs":60,
            "hosts":[{"host":"a","samples":[{"t":60,"cpu_busy_pct":0},{"t":180,"mem_used_frac":0.5}]}]}"#,
        )
        .unwrap();
        assert_eq!(history.columns("a", false, 6), [Some(0.), Some(0.), None, None, None, None]);
        assert_eq!(history.columns("a", true, 3), [None, None, Some(50.)]);
    }
}
