//! Only curl opens a bearer file. Each WebSocket upgrade consumes a fresh RPC ticket.
use super::*;
use std::fs;

#[path = "panels.rs"]
pub(super) mod panels;

pub(super) fn header_metadata(path: &Path) -> Result<fs::Metadata> {
    ensure!(path.is_absolute() && fs::canonicalize(path)? == path, "expected absolute path without symlinks");
    let meta = fs::symlink_metadata(path)?;
    // SAFETY: geteuid has no preconditions.
    ensure!(
        meta.is_file() && meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o077 == 0,
        "expected private regular file"
    );
    Ok(meta)
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Failure {
    Refused,
    Invalid,
    Unknown,
    Changed,
    Unreachable,
    Unavailable,
    Busy,
    Off,
    Conflict,
}

use Failure::*;
pub(super) type Reply<T> = std::result::Result<T, Failure>;

pub(super) trait Transport: Send + Sync {
    fn thread(&self, bot: &str) -> Reply<Value>;
    fn list(&self, signal: Value) -> Reply<Value>;
    fn set_time_zone(&self, zone: &str) -> Reply<()>;
    fn shell(&self) -> Reply<Value>;
    fn can_stop(&self) -> bool;
    fn subscribe(self: Arc<Self>, bot: &str) -> Reply<Subscription>;
    fn interrupt(&self, frame: String) -> Reply<Outcome>;
}

impl Transport for Bots {
    fn thread(&self, bot: &str) -> Reply<Value> {
        self.thread_get(&format!("{THREADS}{}/bounded", segment(bot)), "bounded thread").map_err(|_| Unreachable)
    }

    fn shell(&self) -> Reply<Value> {
        self.thread_get("/api/orchestration/shell", "shell").map_err(|_| Unreachable)
    }

    fn list(&self, signal: Value) -> Reply<Value> {
        let body = self.curl(LIST, Request::JsonPost(signal.to_string().as_bytes())).map_err(|_| Unreachable)?;
        serde_json::from_slice(&body).map_err(|_| Changed)
    }

    fn set_time_zone(&self, zone: &str) -> Reply<()> {
        let owner = self.config.owner_header_file.as_deref().ok_or(Off)?;
        let body = json!({"timeZone":zone}).to_string();
        let reply = self
            .curl_with(owner, "/api/bots/preferences/set", Request::JsonPost(body.as_bytes()))
            .map_err(|_| Unreachable)?;
        let preferences: Value = serde_json::from_slice(&reply).map_err(|_| Changed)?;
        if preferences["timeZone"] != zone {
            return Err(Changed);
        }
        Ok(())
    }

    fn can_stop(&self) -> bool {
        self.config.owner_header_file.is_some()
    }

    fn subscribe(self: Arc<Self>, bot: &str) -> Reply<Subscription> {
        Subscription::open(self, bot.to_owned())
    }

    fn interrupt(&self, frame: String) -> Reply<Outcome> {
        self.operate(&frame)
    }
}

impl Bots {
    fn rpc(&self, header: &Path) -> Reply<ws::Socket> {
        let ticket =
            self.curl_with(header, RPC_TICKET, Request::BarePost).and_then(|b| ticket(&b)).map_err(|_| Unreachable)?;
        let target = format!("{RPC_SOCKET}{ticket}");
        drop(ticket);
        let deadline = Instant::now() + Duration::from_secs(self.config.timeout_secs);
        let (scheme, host) = self.base.split_once("://").ok_or(Invalid)?;
        let port = if scheme == "https" { 443 } else { 80 };
        let authority =
            if crate::config::strip_port(host) == host { format!("{host}:{port}") } else { host.to_owned() };
        let result = if scheme == "https" {
            let exe = self.config.openssl.as_deref().unwrap_or(Path::new("/usr/bin/openssl"));
            ws::Socket::tls(exe, &authority, self.config.ca_file.as_deref(), &target, deadline)
        } else {
            ws::Socket::connect(&authority, &target, deadline)
        };
        drop(target);
        result.map_err(|_| Unreachable)
    }

    fn operate(&self, frame: &str) -> Reply<Outcome> {
        let owner = self.config.owner_header_file.as_deref().ok_or(Off)?;
        let Ok(mut socket) = self.rpc(owner) else { return Ok(Outcome::NotDispatched(String::new())) };
        let mut exchange = || -> Result<Outcome> {
            socket.send_text(frame)?;
            loop {
                let messages: Value = serde_json::from_str(&socket.recv_text()?)?;
                let batch = messages.as_array().map(Vec::as_slice).unwrap_or_else(|| std::slice::from_ref(&messages));
                if let Some(result) = batch.iter().find_map(send::settle) {
                    return Ok(result);
                }
            }
        };
        let outcome = exchange().unwrap_or_else(|_| Outcome::Unknown(String::new()));
        socket.close();
        Ok(outcome)
    }

    pub(super) fn native_send(&self, req: &SendRequest, attachments: Vec<Value>) -> Result<Outcome, Refusal> {
        if attachments.is_empty() || !req.text.trim().is_empty() {
            send::validate(req)?;
        } else if !plain_id(&req.bot)
            || !send::uuid(&req.client_message_id)
            || req.text.chars().count() > send::MAX_TEXT_CHARS
        {
            return Err(Refusal::Invalid("invalid attachment message"));
        }
        if !self.can_stop() {
            return Err(Refusal::Off);
        }
        let Ok(list) = self.list(json!({})) else { return Ok(Outcome::NotDispatched(String::new())) };
        let row = items(&list).take(MAX_BOTS).find(|r| r["threadId"] == req.bot).ok_or(Refusal::UnknownBot)?;
        if row["stopped"] == true {
            return Err(Refusal::Stopped);
        }
        let mut frame = send::dispatch_frame(req);
        let ledger_request;
        let key = if attachments.is_empty() {
            req
        } else {
            // v1 excludes NUL. Bind the retry to the same attachments without retaining any file data.
            let mut value: Value = serde_json::from_str(&frame).map_err(|_| Refusal::Invalid("invalid"))?;
            value["payload"]["attachments"] = Value::Array(attachments);
            frame = value.to_string();
            ledger_request = SendRequest {
                bot: req.bot.clone(),
                client_message_id: req.client_message_id.clone(),
                text: format!("{}\0{}", req.text, value["payload"]["attachments"]),
            };
            &ledger_request
        };
        let ledger = || self.sends.lock().unwrap_or_else(|e| e.into_inner());
        if let Begin::Accepted(sequence) = ledger().begin(key, Instant::now())? {
            return Ok(Outcome::Accepted { sequence });
        }
        let result = self.operate(&frame).unwrap_or_else(|_| Outcome::NotDispatched(String::new()));
        ledger().finish(&req.client_message_id, &result, Instant::now());
        Ok(result)
    }
}

#[derive(Clone)]
pub(super) struct Roster {
    pub bots: Vec<Bot>,
    pub reactions: HashMap<String, String>,
    pub body: Value,
}

impl Roster {
    pub fn load(source: &dyn Transport, signal: Value, send: bool, prefetch: Option<&str>) -> Reply<Self> {
        let viewing = ident(&signal["viewing"]);
        let live = viewing.is_some();
        let list = source.list(signal)?;
        let rows = list.as_array().ok_or(Changed)?;
        let bots = reduce(&list, None, None, None).bots;
        let shell = if live { Value::Null } else { source.shell().unwrap_or_default() };
        let threads: HashMap<_, _> = items(&shell["threads"]).filter_map(|t| Some((t["id"].as_str()?, t))).collect();
        let records: HashMap<_, _> = rows.iter().filter_map(|r| Some((r["threadId"].as_str()?, r))).collect();
        let mut out = Vec::new();
        let mut reactions = HashMap::new();
        for bot in &bots {
            let row = records.get(bot.id.as_str()).ok_or(Changed)?;
            if viewing.as_deref().or(prefetch) == Some(bot.id.as_str())
                && let Some(map) = row["reactions"].as_object()
            {
                for (message, emoji) in map.iter().take(MAX_MESSAGES) {
                    if message.len() <= 512
                        && let Some(e) = emoji.as_str().filter(|e| e.len() <= 64)
                    {
                        reactions.insert(message.clone(), e.to_owned());
                    }
                }
            }
            let thread = threads.get(bot.id.as_str()).copied().unwrap_or(&Value::Null);
            let mut value = serde_json::to_value(bot).map_err(|_| Changed)?;
            value["icon"] = json!(slug(&row["icon"]));
            if let Some(group) = ident(&row["sharedMemory"]) {
                value["sharedMemory"] = json!(group);
            }
            value["state"] = json!(if bot.stopped {
                "stopped"
            } else if thread["activeRunId"].is_string() {
                "working"
            } else {
                "idle"
            });
            value["pendingRequests"] = json!(u32::from(thread["pendingRuntimeRequest"].is_object()));
            let visible = match &bot.history_from {
                Ok(None) => true,
                Ok(Some(start)) => stamp(&row["previewAt"]).is_some_and(|t| t >= *start),
                Err(()) => false,
            };
            if visible && let Some(preview) = row["lastNotification"].as_str() {
                value["preview"] = json!(preview.chars().take(240).collect::<String>());
            }
            out.push(value);
        }
        Ok(Self {
            bots,
            reactions,
            body: json!({"v":1,"bots":out,"capabilities":{"send":send,"stop":send && source.can_stop()}}),
        })
    }

    pub fn bot(&self, id: &str) -> Reply<&Bot> {
        self.bots.iter().find(|b| b.id == id).ok_or(Unknown)
    }
}

type Cancel = Box<dyn FnOnce() + Send + Sync>;

pub(super) struct Subscription {
    reader: Option<std::thread::JoinHandle<()>>,
    cancel: Option<Cancel>,
    state: Arc<Mutex<timeline::Window>>,
}

impl Drop for Subscription {
    fn drop(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            cancel();
        }
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

impl Subscription {
    pub fn changed(&self) -> bool {
        self.reader.as_ref().is_none_or(|r| r.is_finished()) || self.state.lock().map_or(true, |s| s.dirty)
    }

    pub fn snapshot(&self, roster: &mut Roster) -> Reply<Value> {
        if self.reader.as_ref().is_none_or(|r| r.is_finished()) {
            return Err(Unreachable);
        }
        self.state.lock().map_err(|_| Changed)?.snapshot(roster)
    }

    fn open(source: Arc<Bots>, bot: String) -> Reply<Self> {
        let state = Arc::new(Mutex::new(timeline::Window::new(&bot)));
        let copy = state.clone();
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        // Linux delivers PDEATHSIG when the spawning thread exits. Keep it alive for this socket.
        let reader = std::thread::Builder::new()
            .name("bots-live".into())
            .spawn(move || {
                let Ok(mut socket) = Self::connect(&source, &bot) else { return };
                let Ok(cancel) = socket.cancel_handle() else { return };
                let _ = Self::read(&mut socket, &copy, tx, cancel);
            })
            .map_err(|_| Unavailable)?;
        let cancel = rx.recv().map_err(|_| Unreachable)?;
        Ok(Self { reader: Some(reader), cancel: Some(cancel), state })
    }

    fn connect(source: &Bots, bot: &str) -> Reply<ws::Socket> {
        let mut socket = source.rpc(&source.config.header_file)?;
        for (id, tag, payload) in [
            ("1", "orchestration.subscribeThread", json!({"threadId":bot,"acceptBoundedSnapshot":true})),
            ("2", "orchestration.subscribeShell", json!({})),
        ] {
            socket
                .send_text(&json!({"_tag":"Request","id":id,"tag":tag,"payload":payload,"headers":[]}).to_string())
                .map_err(|_| Unreachable)?;
        }
        Ok(socket)
    }

    fn read(
        socket: &mut ws::Socket,
        state: &Mutex<timeline::Window>,
        tx: std::sync::mpsc::SyncSender<Cancel>,
        cancel: Cancel,
    ) -> Result<()> {
        let mut ready = Some((tx, cancel));
        let mut pong = Instant::now();
        let mut ping = pong + Duration::from_secs(5);
        loop {
            // wait rolls the socket deadline. Keep the configured one until the snapshot arrives.
            if ready.is_none() {
                if Instant::now() >= ping {
                    ensure!(pong.elapsed() < Duration::from_secs(15), "heartbeat timeout");
                    socket.send_text(r#"{"_tag":"Ping"}"#)?;
                    ping = Instant::now() + Duration::from_secs(5);
                }
                if !socket.wait(ping)? {
                    continue;
                }
            }
            let batch =
                serde_json::from_str::<Value>(&socket.recv_text()?).map_err(|_| anyhow::anyhow!("invalid envelope"))?;
            for msg in batch.as_array().map(Vec::as_slice).unwrap_or_else(|| std::slice::from_ref(&batch)) {
                match msg["_tag"].as_str() {
                    Some("Pong") => pong = Instant::now(),
                    Some("Chunk") => {
                        let id = msg["requestId"].as_str().context("missing id")?;
                        ensure!(matches!(id, "1" | "2"), "unexpected id");
                        for item in msg["values"].as_array().context("missing values")? {
                            state
                                .lock()
                                .map_err(|_| anyhow::anyhow!("window closed"))?
                                .apply(id, item)
                                .map_err(|_| anyhow::anyhow!("invalid event"))?;
                        }
                        socket.send_text(&json!({"_tag":"Ack","requestId":id}).to_string())?;
                    }
                    _ => anyhow::bail!("subscription ended"),
                }
            }
            if ready.is_some()
                && state.lock().map_err(|_| anyhow::anyhow!("window closed"))?.ready()
                && let Some((tx, cancel)) = ready.take()
            {
                ensure!(tx.send(cancel).is_ok(), "viewer closed");
                pong = Instant::now();
                ping = pong + Duration::from_secs(5);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::ws::tests::{accept_upgrade, read_client_frame, server_frame};
    use super::*;
    use std::io::Write;
    use std::net::TcpListener;

    #[test]
    fn first_snapshot_cannot_extend_the_upgrade_deadline() {
        let (mut socket, mut peer) = ws::tests::socket_pair(Instant::now());
        let snapshot = json!({"kind":"snapshot","snapshotSequence":1,"hasMoreHistory":false,
            "projection":{"thread":{"id":"a"},"visibleTurnItems":[],"runs":[]}});
        let chunk = json!({"_tag":"Chunk","requestId":"1","values":[snapshot]});
        peer.write_all(&server_frame(1, chunk.to_string().as_bytes())).unwrap();
        peer.write_all(&server_frame(8, &[])).unwrap();
        let state = Mutex::new(timeline::Window::new("a"));
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let cancel = socket.cancel_handle().unwrap();
        assert!(Subscription::read(&mut socket, &state, tx, cancel).is_err());
        assert!(rx.try_recv().is_err());
        assert!(!state.lock().unwrap().ready());
    }

    #[test]
    fn acknowledges_interleaved_shell_and_replay_updates_and_settles_the_turn() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = listener.local_addr().unwrap().to_string();
        let server = std::thread::spawn(move || {
            let (mut peer, _) = listener.accept().unwrap();
            peer.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            accept_upgrade(&mut peer);
            let snapshot = json!({"kind":"snapshot","snapshotSequence":1,"hasMoreHistory":false,
                "projection":{"thread":{"id":"a"},"visibleTurnItems":[],"runs":[] }});
            let event = |sequence: u64, kind: &str, payload: Value| {
                json!({"kind":"event","sequence":sequence,
                "event":{"threadId":"a","type":kind,"payload":payload}})
            };
            let run = |status: &str| json!({"threadId":"a","id":"run","status":status});
            let message = |streaming: bool| {
                json!({"threadId":"a","runId":"run","id":"m","type":"assistant_message",
                "text":if streaming {"one"} else {"one two"},"streaming":streaming})
            };
            for (id, values) in [
                ("1", vec![snapshot]),
                ("2", vec![json!({"kind":"thread.updated","thread":{"id":"b","activeRunId":"other"}})]),
                ("1", vec![event(2, "run.created", run("running")), event(3, "turn-item.updated", message(true))]),
                ("1", vec![event(4, "turn-item.updated", message(false)), event(5, "run.updated", run("completed"))]),
            ] {
                let frame = json!({"_tag":"Chunk","requestId":id,"values":values});
                peer.write_all(&server_frame(1, frame.to_string().as_bytes())).unwrap();
                let (opcode, bytes) = read_client_frame(&mut peer);
                assert_eq!(opcode, 1);
                let ack: Value = serde_json::from_slice(&bytes).unwrap();
                assert_eq!(ack, json!({"_tag":"Ack","requestId":id}));
            }
            peer.write_all(&server_frame(8, &[])).unwrap();
        });
        let mut socket = ws::Socket::connect(&origin, "/ws", Instant::now() + Duration::from_secs(5)).unwrap();
        let state = Mutex::new(timeline::Window::new("a"));
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let cancel = socket.cancel_handle().unwrap();
        assert!(Subscription::read(&mut socket, &state, tx, cancel).is_err());
        server.join().unwrap();
        assert!(rx.try_recv().is_ok());
        let bots = reduce(&json!([{"threadId":"a","name":"Compass"}]), None, None, None).bots;
        let mut roster = Roster { bots, reactions: HashMap::new(), body: json!({"bots":[{"id":"b"}]}) };
        let projection = state.into_inner().unwrap().snapshot(&mut roster).unwrap();
        let result = timeline::timeline(&projection, "a", &roster).unwrap();
        assert!(roster.body["bots"][0]["state"] == "working");
        assert!(result.meta["sequence"] == 5 && result.meta["running"] == false);
        assert!(
            result.items.len() == 1 && result.items[0]["text"] == "one two" && result.items[0]["streaming"] == false
        );
    }
}

#[derive(Deserialize)]
#[serde(
    tag = "endpoint",
    content = "body",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub(super) enum Call {
    Mute { thread_id: String, muted: bool },
    Read { thread_id: String, notified_at: Value },
    Unread { thread_id: String },
    Delete { thread_id: String },
    Clear { thread_id: String },
    Rename { thread_id: String, name: String },
    React { thread_id: String, message_id: String, emoji: Value },
    CommandOutput { thread_id: String, command_id: String },
    ForceStop { thread_id: String, run_id: String },
}

impl Call {
    fn bot(&self) -> &str {
        use Call::*;
        match self {
            Mute { thread_id, .. }
            | Read { thread_id, .. }
            | Unread { thread_id }
            | Delete { thread_id }
            | Clear { thread_id }
            | Rename { thread_id, .. }
            | React { thread_id, .. }
            | CommandOutput { thread_id, .. }
            | ForceStop { thread_id, .. } => thread_id,
        }
    }

    fn post(&self, row: &Value) -> Reply<(&'static str, Value)> {
        use Call::*;
        let mut body = json!({"threadId":self.bot()});
        let path = match self {
            Mute { muted, .. } => {
                body["muted"] = json!(muted);
                "/api/bots/mute"
            }
            Read { notified_at, .. } if notified_at.is_null() || stamp(notified_at).is_some() => {
                body["notifiedAt"] = notified_at.clone();
                "/api/bots/read"
            }
            Unread { .. } => "/api/bots/unread",
            Delete { .. } => "/api/bots/delete",
            Clear { .. } => "/api/bots/clear",
            Rename { name, .. }
                if !name.trim().is_empty() && name.encode_utf16().count() <= 60 && !name.contains(char::is_control) =>
            {
                for key in [
                    "icon",
                    "persona",
                    "description",
                    "modelSelection",
                    "modelTemplate",
                    "workerModel",
                    "dailyTokenCap",
                    "starters",
                    "kind",
                    "skills",
                    "tools",
                    "ownSkills",
                ] {
                    if let Some(v) = row.get(key) {
                        body[key] = v.clone();
                    }
                }
                if !body["persona"].is_string()
                    || !body["modelSelection"].is_object()
                    || !body["dailyTokenCap"].is_number()
                {
                    return Err(Changed);
                }
                body["name"] = json!(name.trim());
                "/api/bots/update"
            }
            React { message_id, emoji, .. }
                if !message_id.is_empty()
                    && message_id.len() <= 512
                    && (emoji.is_null()
                        || matches!(emoji.as_str(), Some("👍" | "❤️" | "😂" | "‼️" | "❓" | "✅" | "👀" | "⏰"))) =>
            {
                body["messageId"] = json!(message_id);
                body["emoji"] = emoji.clone();
                "/api/bots/react"
            }
            _ => return Err(Invalid),
        };
        Ok((path, body))
    }
}

fn command_output(value: &Value) -> Reply<Value> {
    const CAP: usize = 256 << 10;
    if value["kind"] != "replace" {
        return Err(Changed);
    }
    let text = value["text"].as_str().ok_or(Changed)?;
    let start = text.ceil_char_boundary(text.len().saturating_sub(CAP));
    let running = value["running"].as_bool().ok_or(Changed)?;
    let truncated = value["truncated"].as_bool().ok_or(Changed)? || start > 0;
    Ok(json!({"v":1,"text":&text[start..],"running":running,"truncated":truncated}))
}

impl Bots {
    pub(super) fn listed(&self, id: &str) -> Reply<Value> {
        if !plain_id(id) {
            return Err(Invalid);
        }
        let list = self.list(json!({}))?;
        items(&list).take(MAX_BOTS).find(|r| r["threadId"] == id).cloned().ok_or(Unknown)
    }

    pub(super) fn visible(&self, id: &str) -> Reply<(timeline::Timeline, Value)> {
        if !plain_id(id) {
            return Err(Invalid);
        }
        let list = self.list(json!({}))?;
        let roster =
            Roster { bots: reduce(&list, None, None, None).bots, reactions: HashMap::new(), body: Value::Null };
        roster.bot(id)?;
        let raw = self.thread(id)?;
        Ok((timeline::timeline(&raw, id, &roster)?, raw))
    }

    pub(super) fn native_call(&self, call: Call) -> Reply<Value> {
        let id = call.bot();
        if let Call::CommandOutput { command_id, .. } = &call {
            if !self.visible(id)?.0.items.iter().any(|v| v["kind"] == "tool" && v["commandId"] == *command_id) {
                return Err(Unknown);
            }
            return self.exchange("orchestration.subscribeCommandOutput", json!({"threadId":id,"itemId":command_id}));
        }
        let owner = self.config.owner_header_file.as_deref().ok_or(Off)?;
        let mut reply = json!({"v":1,"ok":true});
        if let Call::ForceStop { run_id, .. } = &call {
            if self.visible(id)?.0.run.as_ref() != Some(run_id) {
                return Err(Conflict);
            }
            let result = self.exchange("orchestration.forceStopThread", json!({"threadId":id,"runId":run_id}))?;
            if !matches!(result["outcome"].as_str(), Some("killed" | "released" | "releasing" | "shared")) {
                return Err(Changed);
            }
            reply["outcome"] = result["outcome"].clone();
        } else {
            let row = self.listed(id)?;
            let (path, body) = call.post(&row)?;
            let raw =
                self.curl_with(owner, path, Request::JsonPost(body.to_string().as_bytes())).map_err(|_| Unreachable)?;
            let result: Value = serde_json::from_slice(&raw).map_err(|_| Changed)?;
            if !result.is_object()
                || result.get("error").is_some()
                || (!matches!(call, Call::Read { .. } | Call::Unread { .. } | Call::Delete { .. })
                    && result["threadId"] != id)
            {
                return Err(Changed);
            }
        }
        Ok(reply)
    }

    // Each read takes only the initial replacement. Closing releases the upstream subscriber.
    pub(super) fn exchange(&self, tag: &'static str, payload: Value) -> Reply<Value> {
        let header = match tag {
            "assets.createUrl"
            | "orchestration.subscribeCommandOutput"
            | "scheduledTasks.subscribe"
            | "server.getConfig"
            | "orchestration.searchThreads" => &self.config.header_file,
            "attachments.createUploadUrl"
            | "orchestration.forceStopThread"
            | "scheduledTasks.upsert"
            | "scheduledTasks.setEnabled"
            | "scheduledTasks.delete"
            | "scheduledTasks.runNow" => self.config.owner_header_file.as_ref().ok_or(Off)?,
            _ => return Err(Invalid),
        };
        let mut socket = self.rpc(header)?;
        socket
            .send_text(&json!({"_tag":"Request","id":"1","tag":tag,"payload":payload,"headers":[]}).to_string())
            .map_err(|_| Unreachable)?;
        let batch: Value = serde_json::from_str(&socket.recv_text().map_err(|_| Unreachable)?).map_err(|_| Changed)?;
        let msg = batch.as_array().and_then(|a| a.first()).unwrap_or(&batch);
        if msg["requestId"] != "1" {
            return Err(Changed);
        }
        let result = match msg["_tag"].as_str() {
            Some("Chunk") if tag == "orchestration.subscribeCommandOutput" => command_output(&msg["values"][0]),
            Some("Chunk") if tag == "scheduledTasks.subscribe" => {
                msg["values"].as_array().and_then(|values| values.last()).cloned().ok_or(Changed)
            }
            Some("Exit")
                if msg["exit"]["_tag"] == "Success"
                    && !matches!(tag, "orchestration.subscribeCommandOutput" | "scheduledTasks.subscribe") =>
            {
                Ok(msg["exit"]["value"].clone())
            }
            Some("Exit") if msg["exit"]["_tag"] == "Failure" => Err(Conflict),
            _ => Err(Changed),
        };
        socket.close();
        result
    }
}

#[cfg(test)]
mod call_tests {
    use super::*;

    #[test]
    fn calls_are_closed_and_rename_only_changes_the_name() {
        let row = json!({"threadId":"a","persona":"p","name":"old","modelSelection":{"model":"m"},"tools":["t"],"dailyTokenCap":7,"lastNotification":"omit"});
        for (name, extra) in [
            ("read", json!({"notifiedAt":null})),
            ("unread", json!({})),
            ("delete", json!({})),
            ("clear", json!({})),
            ("mute", json!({"muted":false})),
            ("react", json!({"messageId":"x","emoji":"👍"})),
            ("react", json!({"messageId":"x","emoji":null})),
            ("rename", json!({"name":"new"})),
        ] {
            let mut body = extra;
            body["threadId"] = json!("a");
            let call: Call = serde_json::from_value(json!({"endpoint":name,"body":body})).unwrap();
            let (path, payload) = call.post(&row).unwrap();
            if name == "rename" {
                assert_eq!(path, "/api/bots/update");
                assert!(payload["tools"] == row["tools"] && payload["name"] == "new" && payload["persona"] == "p");
                assert!(payload.get("lastNotification").is_none());
            } else {
                assert_eq!(path, format!("/api/bots/{name}"));
                assert!(payload == body);
            }
        }
        for bad in [
            json!({"endpoint":"rename","body":{"threadId":"a","name":"x","persona":"other"}}),
            json!({"endpoint":"../update","body":{"threadId":"a"}}),
            json!({"endpoint":"delete","body":{}}),
        ] {
            assert!(serde_json::from_value::<Call>(bad).is_err());
        }
    }

    #[test]
    fn command_tail_preserves_utf8_and_never_forwards_errors() {
        let v=command_output(&json!({"kind":"replace","text":format!("😊{}","a".repeat(262143)),"running":true,"truncated":false,"extra":"omit"})).unwrap();
        assert!(v["running"] == true && v["truncated"] == true && v["text"].as_str().unwrap().len() == 262143);
        assert!(v.get("extra").is_none());
        assert!(command_output(&json!({"message":"sensitive"})).is_err());
    }
}
