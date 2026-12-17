use super::*;
use anyhow::Context;
use futures_util::{SinkExt, StreamExt};
use serde_json::json;
use std::{collections::HashMap, io::Read, os::unix::fs::OpenOptionsExt, sync::Weak, thread, time::Instant};
use tokio::{
    io::AsyncWriteExt,
    net::TcpStream,
    sync::{mpsc, oneshot},
    time::timeout,
};
use tokio_websockets::{ClientBuilder, Limits, MaybeTlsStream, Message, WebSocketStream};
use zeroize::Zeroizing;

// /states doesn't include the area inherited from the device. Ask HA's
// template API, without interpolating entity names or user input.
const AREAS: &str = r#"{% set ns = namespace(items=[]) %}
{% for s in states %}{% set ns.items = ns.items + [(s.entity_id, area_name(s.entity_id))] %}{% endfor %}
{{ dict(ns.items) | to_json }}"#;

const ATTRIBUTES: &[&str] = &[
    "friendly_name",
    "device_class",
    "unit_of_measurement",
    "min",
    "max",
    "step",
    "options",
    "brightness",
    "temperature",
    "current_temperature",
    "min_temp",
    "max_temp",
    "target_temp_step",
    "hvac_modes",
];

pub(super) fn valid_entity_id(id: &str) -> bool {
    id.len() <= 255
        && id.split_once('.').is_some_and(|(d, n)| {
            [d, n]
                .iter()
                .all(|s| !s.is_empty() && s.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_'))
        })
}

fn entity(raw: &Value) -> Result<Entity> {
    let id = raw["entity_id"].as_str().context("entity")?;
    ensure!(valid_entity_id(id), "bad entity id");
    let mut attributes = json!({});
    for key in ATTRIBUTES {
        if let Some(value) = raw["attributes"].get(*key) {
            attributes[*key] = value.clone();
        }
    }
    let state = raw["state"].as_str().context("state")?;
    ensure!(state.len() <= 1024 && serde_json::to_vec(&attributes)?.len() <= 16384, "oversized state");
    Ok(Entity {
        entity_id: id.to_owned(),
        area: None,
        disabled: !raw["disabled_by"].is_null() || raw["disabled"] == true,
        state: state.to_owned(),
        attributes,
        wire_bytes: 0,
        limited: false,
        updated: raw["last_updated"].as_str().unwrap_or_default().chars().take(64).collect(),
    })
}

fn snapshot(home: &Home, live: bool) -> Result<()> {
    let raw: Vec<Value> = serde_json::from_slice(&home.config.request("states", None)?)?;
    ensure!(raw.len() <= MAX_ENTITIES, "too many entities");
    let areas: BTreeMap<String, Option<String>> = home
        .config
        .request("template", Some(json!({"template":AREAS})))
        .ok()
        .and_then(|v| serde_json::from_slice(&v).ok())
        .unwrap_or_default();
    let mut rows = BTreeMap::new();
    for r in raw {
        let mut e = entity(&r)?;
        e.area = areas.get(&e.entity_id).cloned().flatten().filter(|a| a.len() <= 256);
        rows.insert(e.entity_id.clone(), e.publish()?);
    }
    home.recorder().cache.retain(|id, _| rows.get(id).is_some_and(|e| !e.disabled));
    let mut s = home.state();
    s.history.retain(|id, _| rows.get(id).is_some_and(|e| !e.disabled));
    let old = std::mem::replace(&mut s.entities, rows);
    for id in s.entities.keys().cloned().collect::<Vec<_>>() {
        s.sample(&id);
    }
    s.revision += 1;
    if live {
        if s.outage.take().is_some() {
            tracing::info!("Home Assistant stream recovered");
        }
        s.live = true;
    }
    drop(s);
    drop(old);
    Ok(())
}

fn update(home: &Home, event: &Value) -> Result<()> {
    ensure!(event["event_type"] == "state_changed", "unexpected event");
    let data = &event["data"];
    let id = data["entity_id"].as_str().context("entity id")?;
    let new_state = data.get("new_state").context("missing new state")?;
    if new_state.is_null() {
        home.recorder().cache.remove(id);
        let mut s = home.state();
        s.entities.remove(id);
        s.history.remove(id);
        s.revision += 1;
        return Ok(());
    }
    let mut e = entity(new_state)?;
    ensure!(e.entity_id == id, "entity mismatch");
    // The subscriber is the only writer. Don't hold the reader lock while
    // parsing, measuring, or contacting HA to discover a new entity.
    let previous = home.state().entities.get(id).cloned();
    let Some(old) = previous else { return snapshot(home, true) };
    if !e.updated.is_empty() && old.updated >= e.updated {
        return Ok(());
    }
    e.area.clone_from(&old.area);
    e.disabled = old.disabled;
    let row = e.publish()?;
    let mut s = home.state();
    s.entities.insert(id.to_string(), row);
    s.sample(id);
    s.revision += 1;
    Ok(())
}

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

// Only these fixed categories reach the UI or logs. Upstream errors can
// contain private addresses, credentials or arbitrary response data.
const CONNECT: &str = "Home Assistant stream connect failed";
const AUTH_INVALID: &str = "Home Assistant stream auth_invalid";
const AUTH_TIMEOUT: &str = "Home Assistant stream auth timeout";
const CLOSED: &str = "Home Assistant stream closed";
const PROTOCOL: &str = "Home Assistant stream protocol error";
const HANDSHAKE: Duration = Duration::from_secs(5);
const PING_INTERVAL: Duration = Duration::from_secs(3);
const PONG_TIMEOUT: Duration = Duration::from_secs(4);
const FRAME_LIMIT: usize = 1 << 20;
const REQUEST_QUEUE: usize = 16;

pub(super) struct HistoryRequest {
    entity_id: String,
    deadline: tokio::time::Instant,
    reply: oneshot::Sender<Result<Vec<Sample>, ()>>,
}

pub(super) async fn fetch_history(
    sender: mpsc::Sender<HistoryRequest>,
    entity_id: String,
    wait: Duration,
) -> Option<Vec<Sample>> {
    let deadline = tokio::time::Instant::now() + wait;
    let (reply, response) = oneshot::channel();
    sender.try_send(HistoryRequest { entity_id, deadline, reply }).ok()?;
    match tokio::time::timeout_at(deadline, response).await {
        Ok(Ok(Ok(samples))) => Some(samples),
        _ => None,
    }
}

fn iso_time(secs: u64) -> String {
    let days = i64::try_from(secs / 86400).unwrap_or(i64::MAX);
    let rem = secs % 86400;
    let (hour, minute, second) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { y + 1 } else { y };
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

fn history_command(id: u64, entity_id: &str) -> Value {
    let end = now();
    let start = end.saturating_sub(DAY);
    json!({
        "id": id,
        "type": "history/history_during_period",
        "start_time": iso_time(start),
        "end_time": iso_time(end),
        "entity_ids": [entity_id],
        "minimal_response": true,
        "no_attributes": true,
        "significant_changes_only": false
    })
}

fn parse_history(entity_id: &str, result: &Value) -> Result<Vec<Sample>> {
    let map = result.as_object().context("history result")?;
    let Some(raw) = map.get(entity_id) else { return Ok(Vec::new()) };
    let raw = raw.as_array().context("history entity")?;
    let mut samples = Vec::with_capacity(raw.len().min(4096));
    for item in raw {
        let Some(state) = item.get("s").or_else(|| item.get("state")).and_then(Value::as_str) else { continue };
        let Ok(value) = state.parse::<f64>() else { continue };
        if !value.is_finite() {
            continue;
        }
        let Some(at) = item.get("lu").or_else(|| item.get("lc")).and_then(Value::as_f64) else { continue };
        if !at.is_finite() || at < 0.0 || at > u64::MAX as f64 {
            continue;
        }
        samples.push(Sample { at: at as u64, value });
    }
    Ok(samples)
}

fn auth_frame(config: &Config) -> Result<Zeroizing<Vec<u8>>> {
    config.validate()?;
    let file = std::fs::File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&config.header_file)?;
    Config::check_header(&file.metadata()?)?;
    // Bound even a concurrently growing file. Preallocate both buffers to
    // avoid reallocating (and leaving an unwiped copy) while handling secrets.
    let mut header = Zeroizing::new(Vec::with_capacity(4098));
    file.take(4097).read_to_end(&mut header)?;
    ensure!(header.len() <= 4096, "oversized header");
    let token = std::str::from_utf8(&header)?
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            let (scheme, token) = value.trim().split_once(' ')?;
            (name.eq_ignore_ascii_case("authorization") && scheme.eq_ignore_ascii_case("bearer"))
                .then_some(token.trim())
        })
        .context("missing bearer")?;
    ensure!(
        !token.is_empty() && token.bytes().all(|b| b.is_ascii_graphic() && !matches!(b, b'"' | b'\\')),
        "invalid bearer"
    );
    // The codec copies a shared payload into an unwiped masking buffer.
    // Encode this one final text frame directly in zeroizing storage instead.
    const PREFIX: &[u8] = br#"{"type":"auth","access_token":""#;
    const SUFFIX: &[u8] = br#""}"#;
    let len = PREFIX.len() + token.len() + SUFFIX.len();
    let mut frame = Zeroizing::new(Vec::with_capacity(len + 8));
    frame.push(0x81);
    if len <= 125 {
        frame.push(0x80 | len as u8);
    } else {
        frame.push(0x80 | 126);
        frame.extend_from_slice(&u16::try_from(len)?.to_be_bytes());
    }
    let offset = frame.len();
    frame.resize(offset + 4 + len, 0);
    let (mask, payload) = frame[offset..].split_at_mut(4);
    std::fs::File::open("/dev/urandom")?.read_exact(mask)?;
    for (i, byte) in PREFIX.iter().chain(token.as_bytes()).chain(SUFFIX).enumerate() {
        payload[i] = byte ^ mask[i % 4];
    }
    Ok(frame)
}

async fn receive(socket: &mut Socket) -> Result<Message, &'static str> {
    match socket.next().await {
        Some(Ok(msg)) if !msg.is_close() => Ok(msg),
        Some(Err(tokio_websockets::Error::Protocol(_) | tokio_websockets::Error::PayloadTooLong { .. })) => {
            Err(PROTOCOL)
        }
        _ => Err(CLOSED),
    }
}

async fn response(socket: &mut Socket) -> Result<Value, &'static str> {
    loop {
        let msg = receive(socket).await?;
        // The WebSocket client automatically queues a pong for each ping.
        if !msg.is_ping() && !msg.is_pong() {
            return serde_json::from_str(msg.as_text().ok_or(PROTOCOL)?).map_err(|_| PROTOCOL);
        }
    }
}

async fn authenticate(socket: &mut Socket, config: &Config) -> Result<(), &'static str> {
    if response(socket).await?["type"] != "auth_required" {
        return Err(PROTOCOL);
    }
    // Finish any queued control frames before borrowing the TCP/TLS stream.
    socket.flush().await.map_err(|_| CLOSED)?;
    {
        let frame = auth_frame(config).map_err(|_| AUTH_INVALID)?;
        let stream = socket.get_mut();
        stream.write_all(&frame).await.map_err(|_| CLOSED)?;
        stream.flush().await.map_err(|_| CLOSED)?;
    }
    match response(socket).await?["type"].as_str() {
        Some("auth_ok") => Ok(()),
        Some("auth_invalid") => Err(AUTH_INVALID),
        _ => Err(PROTOCOL),
    }
}

async fn subscribe(socket: &mut Socket) -> Result<(), &'static str> {
    socket
        .send(Message::text(r#"{"id":1,"type":"subscribe_events","event_type":"state_changed"}"#))
        .await
        .map_err(|_| CLOSED)?;
    let ack = response(socket).await?;
    if ack["type"] != "result" || ack["id"] != 1 || ack["success"] != true {
        return Err(PROTOCOL);
    }
    Ok(())
}

async fn connect(config: &Config, deadline: Duration) -> Result<Socket, &'static str> {
    let address = config.address.trim_end_matches('/');
    let (scheme, host) = address.split_once("://").ok_or(CONNECT)?;
    let scheme = match scheme.to_ascii_lowercase().as_str() {
        "https" => "wss",
        "http" => "ws",
        _ => return Err(CONNECT),
    };
    let client = ClientBuilder::new()
        .uri(&format!("{scheme}://{host}/api/websocket"))
        .map_err(|_| CONNECT)?
        .limits(Limits::default().max_payload_len(Some(FRAME_LIMIT)));
    let (mut socket, _) = timeout(deadline, client.connect()).await.map_err(|_| CONNECT)?.map_err(|_| CONNECT)?;
    timeout(deadline, authenticate(&mut socket, config)).await.map_err(|_| AUTH_TIMEOUT)??;
    timeout(deadline, subscribe(&mut socket)).await.map_err(|_| PROTOCOL)??;
    Ok(socket)
}

async fn follow(config: &Config, owner: &Weak<Home>) -> Result<(), &'static str> {
    let socket = connect(config, HANDSHAKE).await?;
    // The subscription is active before /states starts. Changes arriving
    // during the snapshot stay queued, including the first buffered event.
    {
        let home = owner.upgrade().ok_or(CLOSED)?;
        snapshot(&home, true).map_err(|_| "Home Assistant snapshot failed")?;
    }
    let (mut sink, mut stream) = socket.split();
    let (requests_tx, mut requests_rx) = mpsc::channel::<HistoryRequest>(REQUEST_QUEUE);
    {
        let home = owner.upgrade().ok_or(CLOSED)?;
        home.recorder().requests = Some(requests_tx.clone());
    }
    let mut waiters: HashMap<u64, HistoryRequest> = HashMap::new();
    let result: Result<(), &'static str> = async {
        // HA command IDs must increase. Only the matching application pong
        // satisfies a ping, regardless of traffic on the state subscription.
        let mut id = 1_u64;
        let mut ping_id: Option<u64> = None;
        let mut deadline = tokio::time::Instant::now() + PING_INTERVAL;
        loop {
            if owner.strong_count() == 0 {
                break Ok(());
            }
            let now = tokio::time::Instant::now();
            let expired: Vec<u64> =
                waiters.iter().filter(|(_, request)| request.deadline <= now).map(|(id, _)| *id).collect();
            for command_id in expired {
                if let Some(request) = waiters.remove(&command_id) {
                    let _ = request.reply.send(Err(()));
                }
            }
            if now >= deadline {
                if ping_id.is_some() {
                    break Err(CLOSED);
                }
                id += 1;
                let command_id = id;
                ping_id = Some(command_id);
                deadline = now + PONG_TIMEOUT;
                let ping = Message::text(json!({"type":"ping","id":command_id}).to_string());
                if tokio::time::timeout_at(deadline, sink.send(ping)).await.map_or(true, |r| r.is_err()) {
                    break Err(CLOSED);
                }
                continue;
            }
            let wake =
                waiters.values().map(|request| request.deadline).min().unwrap_or(deadline).min(deadline);
            tokio::select! {
                request = requests_rx.recv() => {
                    let Some(request) = request else { break Ok(()) };
                    if request.deadline <= tokio::time::Instant::now() {
                        let _ = request.reply.send(Err(()));
                        continue;
                    }
                    id += 1;
                    let command_id = id;
                    let payload = history_command(command_id, &request.entity_id).to_string();
                    if payload.len() > FRAME_LIMIT
                        || tokio::time::timeout_at(deadline, sink.send(Message::text(payload)))
                            .await
                            .map_or(true, |r| r.is_err())
                    {
                        let _ = request.reply.send(Err(()));
                        break Err(CLOSED);
                    }
                    waiters.insert(command_id, request);
                }
                message = stream.next() => {
                    let msg = match message {
                        Some(Ok(msg)) if !msg.is_close() => msg,
                        Some(Err(tokio_websockets::Error::Protocol(_) | tokio_websockets::Error::PayloadTooLong { .. })) => {
                            break Err(PROTOCOL);
                        }
                        _ => break Err(CLOSED),
                    };
                    // The WebSocket client automatically queues a pong for each ping.
                    if msg.is_ping() || msg.is_pong() {
                        continue;
                    }
                    let Some(text) = msg.as_text() else { break Err(PROTOCOL) };
                    if text.len() > FRAME_LIMIT {
                        break Err(PROTOCOL);
                    }
                    let Ok(data) = serde_json::from_str::<Value>(text) else { break Err(PROTOCOL) };
                    match data["type"].as_str() {
                        Some("pong") if ping_id.is_some() && data["id"].as_u64() == ping_id => {
                            ping_id = None;
                            deadline = tokio::time::Instant::now() + PING_INTERVAL;
                        }
                        Some("event") if data["id"].as_u64() == Some(1) => {
                            let Some(home) = owner.upgrade() else { break Err(CLOSED) };
                            if update(&home, &data["event"]).is_err() {
                                break Err(PROTOCOL);
                            }
                        }
                        Some("result") => {
                            let Some(command_id) = data["id"].as_u64() else { break Err(PROTOCOL) };
                            if let Some(request) = waiters.remove(&command_id) {
                                let parsed = if data["success"] == true {
                                    parse_history(&request.entity_id, &data["result"]).map_err(|_| ())
                                } else {
                                    Err(())
                                };
                                let _ = request.reply.send(parsed);
                            }
                        }
                        _ => break Err(PROTOCOL),
                    }
                }
                _ = tokio::time::sleep_until(wake) => {}
            }
        }
    }.await;
    if let Some(home) = owner.upgrade() {
        let mut recorder = home.recorder();
        if recorder.requests.as_ref().is_some_and(|sender| sender.same_channel(&requests_tx)) {
            recorder.requests = None;
        }
    }
    for request in waiters.into_values() {
        let _ = request.reply.send(Err(()));
    }
    result
}

pub(super) fn start(home: &Arc<Home>) {
    let owner = Arc::downgrade(home);
    let config = home.config.clone();
    let runtime = tokio::runtime::Handle::current();
    thread::spawn(move || {
        let minimum = Duration::from_millis(250);
        let mut delay = minimum;
        while owner.strong_count() > 0 {
            let started = Instant::now();
            let Err(reason) = runtime.block_on(follow(&config, &owner)) else { break };
            let Some(home) = owner.upgrade() else { break };
            {
                let mut s = home.state();
                if s.live && started.elapsed() >= Duration::from_secs(5) {
                    delay = minimum;
                }
                if s.outage.is_none_or(|o| o.reason != reason) {
                    let since = s.outage.map_or_else(now, |o| o.since);
                    s.live = false;
                    s.outage = Some(Outage { since, reason });
                    s.revision += 1;
                    tracing::warn!(reason, "Home Assistant stream disconnected");
                } else if s.live {
                    s.live = false;
                    s.revision += 1;
                }
            }
            // Home data does not depend on the stream: keep a states snapshot
            // available, marked stale with the outage, while retrying.
            let _ = snapshot(&home, false);
            drop(home);
            thread::sleep(delay);
            delay = (delay * 2).min(Duration::from_secs(4));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::{Body, to_bytes},
        http::Request,
    };
    use std::{fs, os::unix::fs::OpenOptionsExt};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
        time::sleep,
    };
    use tokio_websockets::ServerBuilder;
    use tower::ServiceExt;

    struct FakeHa {
        listener: TcpListener,
        config: Config,
    }

    impl Drop for FakeHa {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.config.header_file);
        }
    }

    impl FakeHa {
        async fn new() -> Self {
            use std::io::Write;
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let header_file =
                std::env::temp_dir().canonicalize().unwrap().join(format!("ha-{}-{}", std::process::id(), addr.port()));
            let mut f = fs::File::options().create_new(true).write(true).mode(0o600).open(&header_file).unwrap();
            writeln!(f, "Authorization: Bearer synthetic").unwrap();
            Self { listener, config: Config { address: format!("http://{addr}/"), header_file } }
        }

        fn hub(&self) -> Router {
            self.hub_with_home().0
        }

        fn hub_with_home(&self) -> (Router, Arc<Home>) {
            let home = Arc::new(Home {
                config: self.config.clone(),
                state: Mutex::new(Snapshot::default()),
                busy: Mutex::new(()),
                recorder: Mutex::new(Recorder::default()),
            });
            start(&home);
            let router = Router::new()
                .route("/api/home", get(super::super::snapshot))
                .route("/api/home/history/{id}", get(super::super::history))
                .layer(Extension(Arc::clone(&home)));
            (router, home)
        }

        async fn accept(&self) -> TcpStream {
            timeout(Duration::from_secs(3), self.listener.accept()).await.unwrap().unwrap().0
        }

        async fn upgrade(&self) -> WebSocketStream<TcpStream> {
            let (req, socket) = ServerBuilder::new().accept(self.accept().await).await.unwrap();
            assert_eq!(req.uri().path(), "/api/websocket");
            assert!(!req.headers().contains_key("authorization"));
            socket
        }

        async fn login(&self) -> WebSocketStream<TcpStream> {
            let mut socket = self.upgrade().await;
            socket.send(Message::text(r#"{"type":"auth_required"}"#)).await.unwrap();
            assert_eq!(read_json(&mut socket).await, json!({"type":"auth","access_token":"synthetic"}));
            socket
        }

        async fn subscribed(&self) -> WebSocketStream<TcpStream> {
            let mut socket = self.login().await;
            socket.send(Message::text(r#"{"type":"auth_ok"}"#)).await.unwrap();
            assert_eq!(
                read_json(&mut socket).await,
                json!({"id":1,"type":"subscribe_events","event_type":"state_changed"})
            );
            socket.send(Message::text(r#"{"type":"result","id":1,"success":true,"result":null}"#)).await.unwrap();
            socket
        }

        async fn snapshot(&self, state: &str) {
            let states = json!([{"entity_id":"sensor.test","state":state,"attributes":{}}]).to_string();
            self.snapshot_body(&states, "{}").await;
        }

        async fn respond(&self, expected: &str, body: &str) {
            let mut client = self.accept().await;
            let mut request = Vec::new();
            loop {
                assert_ne!(client.read_buf(&mut request).await.unwrap(), 0);
                let raw = std::str::from_utf8(&request).unwrap();
                let Some((headers, data)) = raw.split_once("\r\n\r\n") else { continue };
                assert!(headers.starts_with(expected));
                assert!(headers.contains("Authorization: Bearer synthetic"));
                let size =
                    headers.lines().find_map(|l| l.strip_prefix("Content-Length: ")).map_or(0, |s| s.parse().unwrap());
                if data.len() >= size {
                    break;
                }
            }
            let response =
                format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            client.write_all(response.as_bytes()).await.unwrap();
        }

        async fn snapshot_body(&self, states: &str, areas: &str) {
            self.respond("GET /api/states", states).await;
            self.respond("POST /api/template", areas).await;
        }
    }

    async fn read_json(socket: &mut WebSocketStream<TcpStream>) -> Value {
        let msg = timeout(PING_INTERVAL + Duration::from_secs(1), socket.next()).await.unwrap().unwrap().unwrap();
        serde_json::from_str(msg.as_text().unwrap()).unwrap()
    }

    async fn view(hub: &Router, query: &str) -> Value {
        let request = Request::get(format!("/api/home{query}")).body(Body::empty()).unwrap();
        let res = hub.clone().oneshot(request).await.unwrap();
        if res.status() == StatusCode::NO_CONTENT {
            return Value::Null;
        }
        assert_eq!(res.status(), StatusCode::OK);
        serde_json::from_slice(&to_bytes(res.into_body(), MAX_REPLY).await.unwrap()).unwrap()
    }

    async fn wait_for(hub: &Router, state: &str, stale: bool) -> Value {
        timeout(Duration::from_secs(1), async {
            loop {
                let current = view(hub, "").await;
                if current["stale"] == stale && current["entities"][0]["state"] == state {
                    break current;
                }
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("state did not reach /api/home within one second")
    }

    async fn history_json(hub: &Router, id: &str) -> Value {
        let request = Request::get(format!("/api/home/history/{id}")).body(Body::empty()).unwrap();
        let res = hub.clone().oneshot(request).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        serde_json::from_slice(&to_bytes(res.into_body(), MAX_REPLY).await.unwrap()).unwrap()
    }

    async fn history_round_trip(
        hub: &Router,
        socket: &mut WebSocketStream<TcpStream>,
        id: &str,
        result: Value,
    ) -> (Value, Value) {
        let hub = hub.clone();
        let id = id.to_owned();
        let request = tokio::spawn(async move { history_json(&hub, &id).await });
        let cmd = read_json(socket).await;
        assert_eq!(cmd["type"], "history/history_during_period");
        let command_id = cmd["id"].as_u64().unwrap();
        socket
            .send(Message::text(
                json!({"id": command_id, "type": "result", "success": true, "result": result}).to_string(),
            ))
            .await
            .unwrap();
        (cmd, request.await.unwrap())
    }

    #[tokio::test]
    async fn auth_frames_round_trip_at_the_extended_length_boundary() {
        let ha = FakeHa::new().await;
        for len in [125, 126, 4096] {
            let token = "x".repeat(len - br#"{"type":"auth","access_token":""}"#.len());
            fs::write(&ha.config.header_file, format!("Authorization: Bearer {token}\n")).unwrap();
            let (result, ()) = tokio::join!(connect(&ha.config, HANDSHAKE), async {
                let mut socket = ha.upgrade().await;
                socket.send(Message::text(r#"{"type":"auth_required"}"#)).await.unwrap();
                assert_eq!(read_json(&mut socket).await, json!({"type":"auth","access_token":token}));
                socket.send(Message::text(r#"{"type":"auth_invalid"}"#)).await.unwrap();
            });
            assert_eq!(result.err(), Some(AUTH_INVALID));
        }
    }

    #[tokio::test]
    async fn quiet_then_live_event_drop_and_resubscribe() {
        let ha = FakeHa::new().await;
        let hub = ha.hub();
        let mut socket = ha.subscribed().await;
        ha.snapshot("42").await;
        let initial = wait_for(&hub, "42", false).await;
        let since = format!("?since={}", initial["revision"]);
        socket.send(Message::ping("ha")).await.unwrap();
        let pong = timeout(Duration::from_secs(1), socket.next()).await.unwrap().unwrap().unwrap();
        assert!(pong.is_pong() && &**pong.as_payload() == b"ha");
        for id in 2..=3 {
            assert_eq!(read_json(&mut socket).await, json!({"type":"ping","id":id}));
            socket.send(Message::text(json!({"type":"pong","id":id}).to_string())).await.unwrap();
        }
        assert!(view(&hub, &since).await.is_null());
        let event = json!({"type":"event","id":1,"event":{"event_type":"state_changed",
            "data":{"entity_id":"sensor.test","new_state":{"entity_id":"sensor.test","state":"43"}}}});
        socket.send(Message::text(event.to_string())).await.unwrap();
        wait_for(&hub, "43", false).await;
        assert_eq!(view(&hub, &since).await["entities"][0]["state"], "43");
        drop(socket);
        ha.snapshot("44").await;
        let stale = wait_for(&hub, "44", true).await;
        assert_eq!(stale["outage"]["reason"], CLOSED);
        let _socket = ha.subscribed().await;
        ha.snapshot("45").await;
        let live = wait_for(&hub, "45", false).await;
        assert!(live.get("outage").is_none());
        assert!(live["revision"].as_u64() > stale["revision"].as_u64());
    }

    #[tokio::test]
    async fn missing_pong_disconnects_even_with_incoming_events() {
        let ha = FakeHa::new().await;
        let hub = ha.hub();
        let mut socket = ha.subscribed().await;
        ha.snapshot("42").await;
        assert_eq!(read_json(&mut socket).await, json!({"type":"ping","id":2}));
        sleep(PONG_TIMEOUT / 2).await;
        let event = json!({"type":"event","id":1,"event":{"event_type":"state_changed",
            "data":{"entity_id":"sensor.test","new_state":{"entity_id":"sensor.test","state":"43"}}}});
        socket.send(Message::text(event.to_string())).await.unwrap();
        wait_for(&hub, "43", false).await;
        ha.snapshot("44").await;
        assert_eq!(wait_for(&hub, "44", true).await["outage"]["reason"], CLOSED);
        let _socket = ha.subscribed().await;
        ha.snapshot("45").await;
        wait_for(&hub, "45", false).await;
    }

    #[tokio::test]
    async fn rejected_auth_still_serves_a_stale_snapshot_without_upstream_details() {
        let ha = FakeHa::new().await;
        let hub = ha.hub();
        let mut socket = ha.login().await;
        socket.send(Message::text(r#"{"type":"auth_invalid","message":"sensitive detail"}"#)).await.unwrap();
        ha.snapshot("42").await;
        let stale = wait_for(&hub, "42", true).await;
        assert_eq!(stale["outage"]["reason"], AUTH_INVALID);
        assert!(!stale.to_string().contains("sensitive"));
    }

    #[tokio::test]
    async fn slow_upgrade_and_auth_have_separate_deadlines() {
        let ha = FakeHa::new().await;
        let deadline = Duration::from_millis(200);
        let (result, _tcp) = tokio::join!(connect(&ha.config, deadline), ha.accept());
        assert_eq!(result.err(), Some(CONNECT));
        let (result, _socket) = tokio::join!(connect(&ha.config, deadline), ha.login());
        assert_eq!(result.err(), Some(AUTH_TIMEOUT));
    }
    #[test]
    fn time_and_entity_id_formatting_are_bounded() {
        assert_eq!(iso_time(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso_time(1_700_000_000), "2023-11-14T22:13:20Z");
        assert!(valid_entity_id("sensor.power"));
        assert!(!valid_entity_id("sensor.Bad"));
        assert!(!valid_entity_id("sensor."));
        assert!(!valid_entity_id(&format!("sensor.{}", "a".repeat(255))));
    }

    #[tokio::test]
    async fn history_backfill_merges_dedupes_sorts_and_caches() {
        let ha = FakeHa::new().await;
        let (hub, home) = ha.hub_with_home();
        let mut socket = ha.subscribed().await;
        ha.snapshot("42").await;
        wait_for(&hub, "42", false).await;
        let live = home.state().history["sensor.test"].back().copied().unwrap();
        let older = live.at - 3600;
        let duplicate = live.at - 60;
        let expired = live.at - DAY - 10;
        let result = json!({"sensor.test": [
            {"s": "7.5", "lu": older as f64},
            {"s": "8", "lu": duplicate as f64},
            {"s": "9", "lu": duplicate as f64},
            {"s": "1", "lu": live.at as f64},
            {"s": "5", "lu": expired as f64}
        ]});
        let (cmd, body) = history_round_trip(&hub, &mut socket, "sensor.test", result).await;
        assert_eq!(cmd["entity_ids"], json!(["sensor.test"]));
        assert_eq!(cmd["minimal_response"], true);
        assert_eq!(cmd["no_attributes"], true);
        assert_eq!(cmd["significant_changes_only"], false);
        assert!(cmd["start_time"].as_str().unwrap().ends_with('Z'));
        assert!(cmd["end_time"].as_str().unwrap().ends_with('Z'));
        let samples = body.as_array().unwrap();
        let ats: Vec<u64> = samples.iter().map(|s| s["at"].as_u64().unwrap()).collect();
        assert!(ats.windows(2).all(|w| w[0] < w[1]));
        assert!(!ats.contains(&expired));
        assert!(samples.iter().any(|s| s["at"] == older && s["value"] == 7.5));
        let duplicated: Vec<&Value> = samples.iter().filter(|s| s["at"].as_u64() == Some(duplicate)).collect();
        assert_eq!(duplicated.len(), 1);
        assert_eq!(duplicated[0]["value"].as_f64().unwrap(), 9.0);
        let live_row: Vec<&Value> = samples.iter().filter(|s| s["at"].as_u64() == Some(live.at)).collect();
        assert_eq!(live_row.len(), 1);
        assert_eq!(live_row[0]["value"].as_f64().unwrap(), 42.0);
        assert_eq!(history_json(&hub, "sensor.test").await, body);
        assert!(timeout(Duration::from_millis(100), socket.next()).await.is_err());
    }

    #[tokio::test]
    async fn history_non_numeric_states_are_ignored() {
        let ha = FakeHa::new().await;
        let (hub, home) = ha.hub_with_home();
        let mut socket = ha.subscribed().await;
        ha.snapshot("42").await;
        wait_for(&hub, "42", false).await;
        let at = home.state().history["sensor.test"].back().unwrap().at;
        let result = json!({"sensor.test": [
            {"s": "unavailable", "lu": (at - 300) as f64},
            {"s": "12.5", "lu": (at - 200) as f64},
            {"s": "NaN", "lu": (at - 100) as f64}
        ]});
        let (_, body) = history_round_trip(&hub, &mut socket, "sensor.test", result).await;
        let samples = body.as_array().unwrap();
        assert_eq!(samples.len(), 2);
        assert_eq!(samples[0]["value"].as_f64().unwrap(), 12.5);
        assert_eq!(samples[1]["value"].as_f64().unwrap(), 42.0);
    }

    #[tokio::test]
    async fn oversized_history_response_falls_back_to_live_samples() {
        let ha = FakeHa::new().await;
        let hub = ha.hub();
        let mut socket = ha.subscribed().await;
        ha.snapshot("42").await;
        wait_for(&hub, "42", false).await;
        let hub_for_request = hub.clone();
        let request = tokio::spawn(async move { history_json(&hub_for_request, "sensor.test").await });
        let cmd = read_json(&mut socket).await;
        assert_eq!(cmd["type"], "history/history_during_period");
        let result = json!({"sensor.test": [{"s": "1", "lu": 1.0, "pad": "x".repeat(FRAME_LIMIT)}]});
        let reply = json!({"id": cmd["id"], "type": "result", "success": true, "result": result}).to_string();
        assert!(reply.len() > FRAME_LIMIT);
        assert!(socket.send(Message::text(reply)).await.is_ok());
        let body = timeout(Duration::from_secs(2), request).await.unwrap().unwrap();
        let samples = body.as_array().unwrap();
        assert_eq!(samples.len(), 1);
        assert_eq!(samples[0]["value"].as_f64().unwrap(), 42.0);
    }

    #[tokio::test]
    async fn history_timeout_falls_back_to_live_samples() {
        let ha = FakeHa::new().await;
        let (hub, home) = ha.hub_with_home();
        let mut socket = ha.subscribed().await;
        ha.snapshot("42").await;
        wait_for(&hub, "42", false).await;
        let samples = super::super::history_for(&home, "sensor.test", Duration::from_millis(100)).await;
        assert_eq!(samples.len(), 1);
        assert_eq!(samples[0].value, 42.0);
        let cmd = read_json(&mut socket).await;
        assert_eq!(cmd["type"], "history/history_during_period");
        assert_eq!(cmd["entity_ids"], json!(["sensor.test"]));
    }

    async fn read_history_command(socket: &mut WebSocketStream<TcpStream>) -> Value {
        loop {
            let message = read_json(socket).await;
            if message["type"] == "history/history_during_period" {
                return message;
            }
            assert_eq!(message["type"], "ping", "unexpected message while waiting for history: {message}");
            socket.send(Message::text(json!({"type":"pong","id":message["id"]}).to_string())).await.unwrap();
        }
    }

    fn history_reply(id: u64, entity: &str, samples: Value) -> String {
        let mut result = serde_json::Map::new();
        result.insert(entity.to_owned(), samples);
        json!({"id": id, "type": "result", "success": true, "result": Value::Object(result)}).to_string()
    }

    #[tokio::test]
    async fn history_commands_interleave_with_pings_using_increasing_ids() {
        let ha = FakeHa::new().await;
        let (hub, _home) = ha.hub_with_home();
        let mut socket = ha.subscribed().await;
        let states = json!([
            {"entity_id":"sensor.a","state":"1","attributes":{}},
            {"entity_id":"sensor.b","state":"2","attributes":{}}
        ])
        .to_string();
        ha.snapshot_body(&states, "{}").await;
        wait_for(&hub, "1", false).await;

        let hub_for_a = hub.clone();
        let request_a = tokio::spawn(async move { history_json(&hub_for_a, "sensor.a").await });
        let cmd_a = read_history_command(&mut socket).await;
        let id_a = cmd_a["id"].as_u64().unwrap();
        assert!(id_a >= 2);
        let at = now() - 3600;
        socket.send(Message::text(history_reply(id_a, "sensor.a", json!([{"s":"5","lu":at as f64}])))).await.unwrap();
        let body_a = request_a.await.unwrap();
        assert!(body_a.as_array().unwrap().iter().any(|s| s["value"].as_f64() == Some(5.0)));

        let ping = timeout(PING_INTERVAL + Duration::from_secs(1), async {
            loop {
                let message = read_json(&mut socket).await;
                if message["type"] == "ping" {
                    break message;
                }
                assert_eq!(message["type"], "pong", "unexpected message while waiting for ping: {message}");
            }
        })
        .await
        .expect("no keepalive ping after history command");
        let ping_id = ping["id"].as_u64().unwrap();
        assert!(ping_id > id_a, "ping id {ping_id} is not after history id {id_a}");
        socket.send(Message::text(json!({"type":"pong","id":ping_id}).to_string())).await.unwrap();

        let hub_for_b = hub.clone();
        let request_b = tokio::spawn(async move { history_json(&hub_for_b, "sensor.b").await });
        let cmd_b = read_history_command(&mut socket).await;
        let id_b = cmd_b["id"].as_u64().unwrap();
        assert!(id_b > ping_id, "history id {id_b} is not after ping id {ping_id}");
        socket.send(Message::text(history_reply(id_b, "sensor.b", json!([{"s":"6","lu":at as f64}])))).await.unwrap();
        let body_b = request_b.await.unwrap();
        assert!(body_b.as_array().unwrap().iter().any(|s| s["value"].as_f64() == Some(6.0)));
    }

    #[tokio::test]
    async fn history_results_route_by_id_while_events_keep_flowing() {
        let ha = FakeHa::new().await;
        let (hub, _home) = ha.hub_with_home();
        let mut socket = ha.subscribed().await;
        let states = json!([
            {"entity_id":"sensor.a","state":"1","attributes":{}},
            {"entity_id":"sensor.b","state":"2","attributes":{}}
        ])
        .to_string();
        ha.snapshot_body(&states, "{}").await;
        wait_for(&hub, "1", false).await;

        let hub_for_a = hub.clone();
        let request_a = tokio::spawn(async move { history_json(&hub_for_a, "sensor.a").await });
        let cmd_a = read_history_command(&mut socket).await;
        let hub_for_b = hub.clone();
        let request_b = tokio::spawn(async move { history_json(&hub_for_b, "sensor.b").await });
        let cmd_b = read_history_command(&mut socket).await;
        let id_a = cmd_a["id"].as_u64().unwrap();
        let id_b = cmd_b["id"].as_u64().unwrap();
        assert_ne!(id_a, id_b);

        let event = json!({"type":"event","id":1,"event":{"event_type":"state_changed",
            "data":{"entity_id":"sensor.a","new_state":{"entity_id":"sensor.a","state":"43"}}}});
        socket.send(Message::text(event.to_string())).await.unwrap();
        wait_for(&hub, "43", false).await;

        let at = now() - 1800;
        socket.send(Message::text(history_reply(id_b, "sensor.b", json!([{"s":"8","lu":at as f64}])))).await.unwrap();
        let body_b = timeout(Duration::from_secs(2), request_b).await.unwrap().unwrap();
        let values_b: Vec<f64> = body_b.as_array().unwrap().iter().map(|s| s["value"].as_f64().unwrap()).collect();
        assert!(values_b.contains(&8.0));
        assert!(!values_b.contains(&7.0));
        assert!(!values_b.contains(&43.0));

        socket.send(Message::text(history_reply(id_a, "sensor.a", json!([{"s":"7","lu":at as f64}])))).await.unwrap();
        let body_a = timeout(Duration::from_secs(2), request_a).await.unwrap().unwrap();
        let values_a: Vec<f64> = body_a.as_array().unwrap().iter().map(|s| s["value"].as_f64().unwrap()).collect();
        assert!(values_a.contains(&7.0));
        assert!(values_a.contains(&43.0));
        assert!(!values_a.contains(&8.0));
    }

    #[tokio::test]
    async fn disconnect_fails_pending_history_waiter_without_waiting_for_timeout() {
        let ha = FakeHa::new().await;
        let (hub, _home) = ha.hub_with_home();
        let mut socket = ha.subscribed().await;
        ha.snapshot("42").await;
        wait_for(&hub, "42", false).await;

        let hub_for_request = hub.clone();
        let request = tokio::spawn(async move { history_json(&hub_for_request, "sensor.test").await });
        let _cmd = read_history_command(&mut socket).await;
        drop(socket);
        let started = Instant::now();
        let body = timeout(Duration::from_secs(1), request).await.expect("waiter waited for its full timeout").unwrap();
        assert!(started.elapsed() < Duration::from_secs(1));
        assert_eq!(body.as_array().unwrap().len(), 1);
        assert_eq!(body[0]["value"].as_f64().unwrap(), 42.0);

        ha.snapshot("43").await;
        let _socket = timeout(Duration::from_secs(2), ha.subscribed()).await.expect("stream did not reconnect");
        ha.snapshot("44").await;
        wait_for(&hub, "44", false).await;
    }

    #[tokio::test]
    async fn concurrent_history_requests_for_the_same_entity_share_one_command() {
        let ha = FakeHa::new().await;
        let (hub, _home) = ha.hub_with_home();
        let mut socket = ha.subscribed().await;
        ha.snapshot("42").await;
        wait_for(&hub, "42", false).await;

        let hub_for_first = hub.clone();
        let first = tokio::spawn(async move { history_json(&hub_for_first, "sensor.test").await });
        let cmd = read_history_command(&mut socket).await;
        let hub_for_second = hub.clone();
        let second = tokio::spawn(async move { history_json(&hub_for_second, "sensor.test").await });
        let second =
            timeout(Duration::from_secs(1), second).await.expect("duplicate waited on the shared fetch").unwrap();
        assert_eq!(second.as_array().unwrap().len(), 1);
        assert_eq!(second[0]["value"].as_f64().unwrap(), 42.0);

        let deadline = tokio::time::Instant::now() + Duration::from_millis(250);
        loop {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            if left.is_zero() {
                break;
            }
            let Ok(Some(Ok(message))) = timeout(left, socket.next()).await else { break };
            if message.as_text().is_some_and(|text| text.contains("history/history_during_period")) {
                panic!("duplicate history command for the same entity");
            }
        }

        let at = now() - 900;
        socket
            .send(Message::text(history_reply(
                cmd["id"].as_u64().unwrap(),
                "sensor.test",
                json!([{"s":"7.5","lu":at as f64}]),
            )))
            .await
            .unwrap();
        let first = timeout(Duration::from_secs(2), first).await.unwrap().unwrap();
        let values: Vec<f64> = first.as_array().unwrap().iter().map(|s| s["value"].as_f64().unwrap()).collect();
        assert!(values.contains(&7.5));
        assert!(values.contains(&42.0));
    }

    #[tokio::test]
    async fn timed_out_history_waiter_leaves_the_shared_socket_usable() {
        let ha = FakeHa::new().await;
        let (hub, home) = ha.hub_with_home();
        let mut socket = ha.subscribed().await;
        ha.snapshot("42").await;
        wait_for(&hub, "42", false).await;

        let samples = super::super::history_for(&home, "sensor.test", Duration::from_millis(100)).await;
        assert_eq!(samples.len(), 1);
        assert_eq!(samples[0].value, 42.0);
        let first = read_history_command(&mut socket).await;
        sleep(Duration::from_millis(150)).await;

        let hub_for_request = hub.clone();
        let request = tokio::spawn(async move { history_json(&hub_for_request, "sensor.test").await });
        let second = read_history_command(&mut socket).await;
        assert!(second["id"].as_u64().unwrap() > first["id"].as_u64().unwrap());
        let at = now() - 600;
        socket
            .send(Message::text(history_reply(
                second["id"].as_u64().unwrap(),
                "sensor.test",
                json!([{"s":"9","lu":at as f64}]),
            )))
            .await
            .unwrap();
        let body = timeout(Duration::from_secs(2), request).await.unwrap().unwrap();
        assert!(body.as_array().unwrap().iter().any(|s| s["value"].as_f64() == Some(9.0)));
    }

    #[tokio::test]
    async fn history_for_unknown_entity_does_not_query_or_cache() {
        let ha = FakeHa::new().await;
        let (hub, home) = ha.hub_with_home();
        let mut socket = ha.subscribed().await;
        ha.snapshot("42").await;
        wait_for(&hub, "42", false).await;

        let body = super::super::history_for(&home, "sensor.other", Duration::from_millis(200)).await;
        assert!(body.is_empty());
        assert!(
            timeout(Duration::from_millis(200), socket.next()).await.is_err(),
            "unknown entity queried Home Assistant"
        );
        assert!(home.recorder().cache.is_empty(), "unknown entity was cached");
        assert!(home.recorder().inflight.is_empty());
    }

    #[tokio::test]
    async fn history_backfill_sample_count_is_bounded() {
        let ha = FakeHa::new().await;
        let (hub, home) = ha.hub_with_home();
        let mut socket = ha.subscribed().await;
        ha.snapshot("42").await;
        wait_for(&hub, "42", false).await;
        let live = home.state().history["sensor.test"].back().copied().unwrap();
        let base = live.at - 10000;
        let raw: Vec<Value> = (0..5000).map(|i| json!({"s":"1","lu":(base + i * 2) as f64})).collect();
        let (_, body) = history_round_trip(&hub, &mut socket, "sensor.test", json!({"sensor.test": raw})).await;
        let samples = body.as_array().unwrap();
        assert!(samples.len() <= MAX_POINTS, "backfill returned {} samples, over the {MAX_POINTS} cap", samples.len());
        let cached = home.recorder().cache.get("sensor.test").map_or(0, |entry| entry.samples.len());
        assert!(cached <= MAX_POINTS, "cached {cached} backfill samples, over the {MAX_POINTS} cap");
        assert_eq!(home.state().history["sensor.test"].len(), 1);
    }
}
