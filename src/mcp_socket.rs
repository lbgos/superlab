//! Daemon-owned MCP endpoint on a private Unix socket, and the stdio bridge agents run.
//!
//! Every session shares the daemon's notes index and its fixed note scopes; a client
//! cannot change them. Access control is the filesystem: the socket is 0600 inside a
//! directory only the daemon user can open. Root can connect to any socket; this is not
//! a sandbox against it.

use std::fs::{self, Permissions};
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::Shutdown;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use tokio::net::UnixStream as Client;
use tokio::time::timeout;

use crate::mcp::{Backend, MAX_LINE, Server};

pub const MAX_SESSIONS: usize = 64;
/// When every slot is taken, the least recently active session idle this long makes room.
/// Below the cap an idle session stays open as long as its client does.
const IDLE: Duration = if cfg!(test) { Duration::from_secs(1) } else { Duration::from_secs(600) };
/// A client that stops reading its replies for this long loses the session.
const WRITE_TIMEOUT: Duration = Duration::from_secs(30);

/// Listening socket. Dropping it stops accepting, closes open sessions and removes the
/// socket file if it is still the one this endpoint created.
pub struct Endpoint {
    path: PathBuf,
    inode: (u64, u64),
    accept: tokio::task::JoinHandle<()>,
    live: Registry,
}

type Registry = Arc<Mutex<Vec<Live>>>;

struct Live {
    id: u64,
    stream: UnixStream,
    last: Arc<AtomicU64>,
}

fn lock(r: &Registry) -> std::sync::MutexGuard<'_, Vec<Live>> {
    r.lock().unwrap_or_else(|p| p.into_inner())
}

/// Milliseconds on a monotonic clock.
fn tick() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

impl Endpoint {
    /// Binds `path` and serves each connection with a server from `open`, on its own thread.
    pub fn bind<B, F>(path: &Path, open: F) -> Result<Self>
    where
        B: Backend + Send + 'static,
        F: Fn() -> Result<Server<B>> + Send + Sync + 'static,
    {
        // SAFETY: geteuid has no preconditions.
        check_parent(path, unsafe { libc::geteuid() })?;
        clear_stale(path)?;
        let listener = tokio::net::UnixListener::bind(path).with_context(|| format!("bind {}", path.display()))?;
        let meta = fs::set_permissions(path, Permissions::from_mode(0o600)).and_then(|_| fs::symlink_metadata(path));
        let meta = match meta {
            Ok(m) => m,
            Err(e) => {
                let _ = fs::remove_file(path);
                return Err(e).context("secure MCP socket");
            }
        };
        let live = Registry::default();
        let accept = tokio::spawn(accept_loop(listener, Arc::new(open), live.clone()));
        Ok(Self { path: path.to_owned(), inode: (meta.dev(), meta.ino()), accept, live })
    }

    pub fn sessions(&self) -> usize {
        lock(&self.live).len()
    }
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        self.accept.abort();
        for s in lock(&self.live).drain(..) {
            let _ = s.stream.shutdown(Shutdown::Both);
        }
        if fs::symlink_metadata(&self.path).is_ok_and(|m| (m.dev(), m.ino()) == self.inode) {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Takes a slot for `stream`, evicting the stalest idle session when full. `None` refuses it.
fn admit(live: &Registry, stream: &UnixStream, id: u64) -> Option<Arc<AtomicU64>> {
    let mut l = lock(live);
    if l.len() >= MAX_SESSIONS {
        let (i, s) = l.iter().enumerate().min_by_key(|(_, s)| s.last.load(Ordering::Relaxed))?;
        if tick().saturating_sub(s.last.load(Ordering::Relaxed)) < IDLE.as_millis() as u64 {
            return None;
        }
        let _ = l.swap_remove(i).stream.shutdown(Shutdown::Both);
    }
    let last = Arc::new(AtomicU64::new(tick()));
    l.push(Live { id, stream: stream.try_clone().ok()?, last: last.clone() });
    Some(last)
}

/// Read side of a session that records when the client last sent anything.
struct Tracked {
    stream: UnixStream,
    last: Arc<AtomicU64>,
}

impl Read for Tracked {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.stream.read(buf)?;
        self.last.store(tick(), Ordering::Relaxed);
        Ok(n)
    }
}

async fn accept_loop<B, F>(listener: tokio::net::UnixListener, open: Arc<F>, live: Registry)
where
    B: Backend + Send + 'static,
    F: Fn() -> Result<Server<B>> + Send + Sync + 'static,
{
    for id in 0..u64::MAX {
        let stream = match listener.accept().await.and_then(|(s, _)| s.into_std()) {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!("mcp socket accept: {e}");
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let Some(last) = stream.set_nonblocking(false).ok().and_then(|_| admit(&live, &stream, id)) else {
            tracing::warn!("mcp socket: {MAX_SESSIONS} active sessions, refusing another");
            continue;
        };
        let (open, reg) = (open.clone(), live.clone());
        let started = stream.set_write_timeout(Some(WRITE_TIMEOUT)).and_then(|_| {
            std::thread::Builder::new().name("mcp-session".into()).spawn(move || {
                if let Err(e) = session(stream, last, &*open) {
                    tracing::debug!("mcp session ended: {e:#}");
                }
                lock(&reg).retain(|s| s.id != id);
            })
        });
        if let Err(e) = started {
            tracing::warn!("mcp socket session: {e}");
            lock(&live).retain(|s| s.id != id);
        }
    }
}

fn session<B: Backend>(stream: UnixStream, last: Arc<AtomicU64>, open: &dyn Fn() -> Result<Server<B>>) -> Result<()> {
    let mut server = open()?;
    server.serve(BufReader::new(Tracked { stream: stream.try_clone()?, last }), &stream)
}

/// The socket's directory must be a real directory owned by the daemon user and closed to others.
fn check_parent(path: &Path, uid: u32) -> Result<()> {
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let meta = fs::symlink_metadata(parent).with_context(|| format!("MCP socket directory {}", parent.display()))?;
    ensure!(
        meta.is_dir() && meta.uid() == uid && meta.mode() & 0o077 == 0,
        "MCP socket directory {} must be a directory owned by the daemon user with mode 0700",
        parent.display()
    );
    Ok(())
}

/// Removes a socket left by a dead server. Anything else at `path` is an error.
fn clear_stale(path: &Path) -> Result<()> {
    let meta = match fs::symlink_metadata(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        r => r?,
    };
    ensure!(meta.file_type().is_socket(), "{} exists and is not a socket", path.display());
    match UnixStream::connect(path) {
        Ok(_) => bail!("{} is in use by another server", path.display()),
        Err(e) if e.kind() == ErrorKind::ConnectionRefused => Ok(fs::remove_file(path)?),
        Err(e) => Err(e).with_context(|| format!("probe {}", path.display())),
    }
}

const RECONNECT: Duration = if cfg!(test) { Duration::from_millis(300) } else { Duration::from_secs(3) };

/// Root may bridge to another user's daemon. Pin its owner across replacements.
async fn connect(path: &Path, uid: u32) -> Result<Client> {
    check_parent(path, uid)?;
    let meta = fs::symlink_metadata(path)?;
    ensure!(meta.file_type().is_socket() && meta.uid() == uid && meta.mode() & 0o777 == 0o600, "unsafe MCP socket");
    let stream = Client::connect(path).await?;
    ensure!(stream.peer_cred()?.uid() == uid, "unexpected MCP peer");
    Ok(stream)
}

async fn write_chunk(stream: &Client, bytes: &[u8]) -> Result<usize> {
    loop {
        stream.writable().await?;
        match stream.try_write(bytes) {
            Err(e) if e.kind() == ErrorKind::WouldBlock => continue,
            Ok(0) => bail!("MCP socket closed"),
            n => return Ok(n?),
        }
    }
}

async fn send(stream: &Client, mut bytes: &[u8]) -> Result<()> {
    while !bytes.is_empty() {
        let n = write_chunk(stream, bytes).await?;
        bytes = &bytes[n..];
    }
    Ok(())
}

/// Never expose a partial reply on stdout. A response can include the entire request
/// ID as well as both text and structured tool output.
async fn receive(stream: &Client, id: &Value) -> Result<Value> {
    let mut line = Vec::new();
    let mut buf = [0; 8192];
    loop {
        stream.readable().await?;
        let n = match stream.try_read(&mut buf) {
            Err(e) if e.kind() == ErrorKind::WouldBlock => continue,
            Ok(0) => bail!("MCP socket closed"),
            n => n?,
        };
        line.extend_from_slice(&buf[..n]);
        ensure!(line.len() <= 8 * MAX_LINE, "oversized MCP response");
        if buf[..n].contains(&b'\n') {
            ensure!(line.last() == Some(&b'\n'), "invalid MCP framing");
            let reply: Value = serde_json::from_slice(&line)?;
            ensure!(
                reply["jsonrpc"] == "2.0"
                    && reply.get("id") == Some(id)
                    && (reply.get("result").is_some() ^ reply.get("error").is_some()),
                "unexpected MCP response"
            );
            return Ok(reply);
        }
    }
}

struct Handshake {
    request: Vec<u8>,
    reply: Value,
    initialized: bool,
}

async fn restore(path: &Path, uid: u32, handshake: Option<&Handshake>) -> Result<Client> {
    let stream = loop {
        match connect(path, uid).await {
            Ok(s) => break s,
            Err(e)
                if e.downcast_ref::<std::io::Error>().is_some_and(|e| {
                    matches!(e.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused | ErrorKind::WouldBlock)
                }) =>
            {
                tokio::time::sleep(Duration::from_millis(100)).await
            }
            Err(e) => return Err(e),
        }
    };
    if let Some(h) = handshake {
        send(&stream, &h.request).await?;
        let reply = receive(&stream, &h.reply["id"]).await?;
        let (old, new) = (&h.reply["result"], &reply["result"]);
        ensure!(
            old["protocolVersion"] == new["protocolVersion"]
                && old["capabilities"] == new["capabilities"]
                && old["serverInfo"]["name"] == new["serverInfo"]["name"],
            "incompatible MCP handshake"
        );
        if h.initialized {
            send(&stream, b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n").await?;
        }
    }
    Ok(stream)
}

/// Match Server::handle's no-reply cases. Malformed messages still receive protocol errors.
fn reply_id(msg: &Value) -> Option<&Value> {
    let id = msg.get("id");
    if msg["jsonrpc"] == "2.0" && id.is_none_or(|v| v.is_string() || v.is_number()) {
        if msg["method"].is_string() {
            if id.is_none() && matches!(msg["params"], Value::Null | Value::Array(_) | Value::Object(_)) {
                return None;
            }
        } else if msg.get("result").is_some() || msg.get("error").is_some() {
            return None;
        }
    }
    Some(id.filter(|v| v.is_string() || v.is_number()).unwrap_or(&Value::Null))
}

struct Bridge<'a> {
    path: &'a Path,
    uid: u32,
    live: Option<Client>,
    handshake: Option<Handshake>,
}

impl Bridge<'_> {
    async fn exchange(&mut self, line: &[u8], id: Option<&Value>) -> Result<Option<Value>> {
        // Only a failed first write proves that none of this frame was accepted.
        // Drop the socket on any later failure, including a timeout or partial reply.
        let (stream, sent) = match self.live.take() {
            Some(s) if let Ok(n) = write_chunk(&s, line).await => (s, n),
            _ => (timeout(RECONNECT, restore(self.path, self.uid, self.handshake.as_ref())).await??, 0),
        };
        send(&stream, &line[sent..]).await?;
        let reply = match id {
            Some(id) => Some(receive(&stream, id).await?),
            None => None,
        };
        self.live = Some(stream);
        Ok(reply)
    }

    async fn forward(&mut self, line: &[u8]) -> Option<Value> {
        let msg = serde_json::from_slice(line).unwrap_or(Value::Null);
        let id = reply_id(&msg);
        let result = timeout(WRITE_TIMEOUT, self.exchange(line, id)).await;
        if id.is_none()
            && msg["method"] == "notifications/initialized"
            && let Some(h) = &mut self.handshake
        {
            h.initialized = true;
        }
        let Ok(Ok(reply)) = result else {
            let id = id?;
            return Some(json!({"jsonrpc":"2.0","id":id,"error":{
                "code":-32000,"message":"MCP connection lost, request outcome unknown"
            }}));
        };
        let reply = reply?;
        if msg["method"] == "initialize" && reply["result"]["protocolVersion"].is_string() {
            self.handshake = Some(Handshake { request: line.to_vec(), reply: reply.clone(), initialized: false });
        }
        // Keep the daemon-issued capability only in the private handshake replay.
        // This includes reconnecting after a submit whose reply never reached us.
        if let Some(h) = &mut self.handshake
            && let Some(handle) = reply["result"]["_meta"]["forgeResume"]
                .as_str()
                .or_else(|| reply["result"]["structuredContent"]["resume"].as_str())
            && handle.len() == 32
            && handle.bytes().all(|b| b.is_ascii_hexdigit())
            && let Ok(mut init) = serde_json::from_slice::<Value>(&h.request)
            && (init["params"].is_null() || init["params"].is_object())
            && (init["params"]["_meta"].is_null() || init["params"]["_meta"].is_object())
        {
            init["params"]["_meta"]["forgeResume"] = json!(handle);
            h.request = serde_json::to_vec(&init).ok()?;
            h.request.push(b'\n');
        }
        Some(reply)
    }
}

/// The daemon processes each line serially and sends no unsolicited messages. Keep
/// one request in flight and reconnect lazily, so idle clients never poll or hold
/// a retry loop open after stdin closes.
pub fn bridge(socket: &Path, input: impl Read, mut output: impl Write) -> Result<()> {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let uid = fs::symlink_metadata(socket)?.uid();
    let live = rt.block_on(async { timeout(RECONNECT, connect(socket, uid)).await })??;
    let mut bridge = Bridge { path: socket, uid, live: Some(live), handshake: None };
    let mut input = BufReader::new(input);
    let mut line = Vec::new();
    loop {
        line.clear();
        if (&mut input).take(MAX_LINE as u64 + 1).read_until(b'\n', &mut line)? == 0 {
            return Ok(());
        }
        let reply = if line.len() > MAX_LINE && !line.ends_with(b"\n") {
            input.skip_until(b'\n')?;
            json!({"jsonrpc":"2.0","id":null,"error":{"code":-32600,"message":"message too large"}})
        } else {
            if std::str::from_utf8(&line).is_ok_and(|s| s.trim().is_empty()) {
                continue;
            }
            if !line.ends_with(b"\n") {
                line.push(b'\n');
            }
            let Some(reply) = rt.block_on(bridge.forward(&line)) else { continue };
            reply
        };
        writeln!(output, "{reply}")?;
        output.flush()?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::{Doc, Item, Submitter};
    use clap::Parser;
    use std::ffi::OsStr;

    struct Dir(PathBuf);

    impl Dir {
        fn new(mode: u32) -> Self {
            static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let n = N.fetch_add(1, Ordering::Relaxed);
            let d = std::env::temp_dir().join(format!("superlab-sock-{}-{n}", std::process::id()));
            fs::create_dir(&d).unwrap();
            fs::set_permissions(&d, Permissions::from_mode(mode)).unwrap();
            Self(d)
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    struct Fake;

    impl Backend for Fake {
        fn lookup(&self, q: &str, _: Option<&str>, _: usize) -> Result<Vec<Item>> {
            Ok(vec![Item { id: "notes:a.md".into(), title: q.into(), snippet: String::new() }])
        }
        fn read(&self, _: &str) -> Result<Option<Doc>> {
            Ok(None)
        }
    }

    fn endpoint(dir: &Dir) -> (Endpoint, PathBuf) {
        let sock = dir.0.join("mcp.sock");
        let db = dir.0.join("q.db");
        let ep =
            Endpoint::bind(&sock, move || Ok(Server::new(Fake, Submitter::new(rusqlite::Connection::open(&db)?)?)))
                .unwrap();
        (ep, sock)
    }

    async fn settle(ep: &Endpoint, n: usize) {
        for _ in 0..200 {
            if ep.sessions() == n {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("sessions stuck at {}", ep.sessions());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn bridge_forwards_stdio() {
        let dir = Dir::new(0o700);
        let (ep, sock) = endpoint(&dir);
        assert_eq!(fs::metadata(&sock).unwrap().mode() & 0o777, 0o600);
        let input = concat!(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"1"}}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"lookup","arguments":{"query":"pve"}}}"#,
            "\n",
        );
        let out = tokio::task::spawn_blocking(move || {
            let mut out = Vec::new();
            bridge(&sock, input.as_bytes(), &mut out).unwrap();
            out
        })
        .await
        .unwrap();
        let replies: Vec<Value> = out.as_slice().lines().map(|l| serde_json::from_str(&l.unwrap()).unwrap()).collect();
        assert_eq!(replies.len(), 2);
        assert_eq!(replies[0]["id"], 1);
        assert_eq!(replies[1]["result"]["structuredContent"]["items"][0]["title"], "pve");
        settle(&ep, 0).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn bridge_recovers_after_outage_without_advancing_the_handshake() {
        let dir = Dir::new(0o700);
        let (ep, path) = endpoint(&dir);
        let (mut stdin, input) = UnixStream::pair().unwrap();
        let (stdout, output) = UnixStream::pair().unwrap();
        stdout.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let mut lines = BufReader::new(stdout).lines();
        let mut rpc = |mut stdin: &UnixStream, msg: &Value| {
            writeln!(stdin, "{msg}").unwrap();
            let reply: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
            assert_eq!(reply["id"], msg["id"]);
            reply
        };
        let worker = tokio::task::spawn_blocking(move || bridge(&path, input, output));
        let init = json!({"jsonrpc":"2.0","id":"init","method":"initialize","params":{"protocolVersion":"2024-11-05"}});
        assert_eq!(rpc(&stdin, &init)["result"]["protocolVersion"], "2024-11-05");
        drop(ep);
        let list = json!({"jsonrpc":"2.0","id":1,"method":"tools/list"});
        assert_eq!(rpc(&stdin, &list)["error"]["code"], -32000);
        let (ep, sock) = endpoint(&dir);
        assert_eq!(rpc(&stdin, &list)["error"]["code"], -32002);
        writeln!(stdin, "{}", json!({"jsonrpc":"2.0","method":"notifications/initialized"})).unwrap();
        assert!(rpc(&stdin, &list)["result"]["tools"].is_array());
        drop(ep);

        // A replacement with loose permissions must never receive the cached initialize.
        let (ep, _) = endpoint(&dir);
        fs::set_permissions(&sock, Permissions::from_mode(0o666)).unwrap();
        assert_eq!(rpc(&stdin, &list)["error"]["code"], -32000);
        assert_eq!(ep.sessions(), 0);
        fs::set_permissions(&sock, Permissions::from_mode(0o600)).unwrap();
        assert!(rpc(&stdin, &list)["result"]["tools"].is_array());
        drop(ep);
        drop(stdin);
        worker.await.unwrap().unwrap();
        assert!(lines.next().is_none());
    }

    #[tokio::test]
    async fn lost_proposal_reply_is_reported_once_and_never_replayed() {
        let dir = Dir::new(0o700);
        let sock = dir.0.join("mcp.sock");
        let listener = tokio::net::UnixListener::bind(&sock).unwrap();
        fs::set_permissions(&sock, Permissions::from_mode(0o600)).unwrap();
        let db = dir.0.join("queue.db");
        let input = concat!(
            r#"{"jsonrpc":"2.0","id":"a","method":"initialize","params":{"protocolVersion":"2025-03-26"}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":"b","method":"tools/call","params":{"name":"request","arguments":{"kind":"job","payload":{"name":"example"},"idempotency_key":"example-1"}}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":"c","method":"tools/list"}"#,
            "\n",
        );
        let worker = std::thread::spawn(move || {
            let mut out = Vec::new();
            bridge(&sock, input.as_bytes(), &mut out).unwrap();
            out
        });
        for expected in ["b", "c"] {
            let (stream, _) = timeout(Duration::from_secs(3), listener.accept()).await.unwrap().unwrap();
            let mut stream = stream.into_std().unwrap();
            stream.set_nonblocking(false).unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            let queue = Submitter::new(rusqlite::Connection::open(&db).unwrap()).unwrap();
            let mut server = Server::new(Fake, queue);
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
            let mut next = || server.handle_line(&lines.next().unwrap().unwrap());
            let init = next().unwrap();
            assert_eq!(init["result"]["protocolVersion"], "2025-03-26");
            writeln!(stream, "{init}").unwrap();
            assert!(next().is_none());
            let reply = next().unwrap();
            assert_eq!(reply["id"], expected);
            if expected == "b" {
                assert_eq!(reply["result"]["structuredContent"]["replayed"], false);
                stream.write_all(br#"{"jsonrpc":"2.0","id":"b","#).unwrap();
            } else {
                assert!(reply["result"]["tools"].is_array());
                writeln!(stream, "{reply}").unwrap();
            }
        }
        let out = worker.join().unwrap();
        let replies: Vec<Value> = out.as_slice().lines().map(|l| serde_json::from_str(&l.unwrap()).unwrap()).collect();
        assert_eq!(replies.len(), 3);
        assert_eq!(replies[1]["id"], "b");
        assert_eq!(replies[1]["error"]["code"], -32000);
        assert_eq!(replies[2]["id"], "c");
        let conn = rusqlite::Connection::open(db).unwrap();
        assert_eq!(conn.query_row("SELECT count(*) FROM proposals", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
    }

    fn ping(s: &UnixStream) -> bool {
        let mut w = s;
        let mut line = String::new();
        w.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n").is_ok()
            && BufReader::new(s).read_line(&mut line).is_ok_and(|n| n > 0)
    }

    fn closed(mut s: &UnixStream) -> bool {
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        s.read(&mut [0u8; 1]).is_ok_and(|n| n == 0)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn full_endpoint_keeps_idle_sessions_until_it_needs_the_slot() {
        let dir = Dir::new(0o700);
        let (ep, sock) = endpoint(&dir);
        let held: Vec<UnixStream> = (0..MAX_SESSIONS).map(|_| UnixStream::connect(&sock).unwrap()).collect();
        assert!(held.iter().all(ping));
        assert!(closed(&UnixStream::connect(&sock).unwrap()), "busy endpoint refuses");

        // Idle past IDLE, every session still answers; only the stalest gives way to a newcomer.
        tokio::time::sleep(IDLE + Duration::from_millis(100)).await;
        assert!(held.iter().enumerate().filter(|(i, _)| *i != 5).all(|(_, s)| ping(s)));
        let extra = UnixStream::connect(&sock).unwrap();
        assert!(ping(&extra));
        assert!(closed(&held[5]), "stalest idle session evicted");
        settle(&ep, MAX_SESSIONS).await;

        // Shutdown closes the rest at once and removes the socket.
        let started = Instant::now();
        drop(ep);
        assert!(held.iter().enumerate().filter(|(i, _)| *i != 5).all(|(_, s)| closed(s)) && closed(&extra));
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(!sock.exists(), "socket removed on drop");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn disconnects_free_sessions() {
        let dir = Dir::new(0o700);
        let (ep, sock) = endpoint(&dir);
        let mut held: Vec<UnixStream> = (0..3).map(|_| UnixStream::connect(&sock).unwrap()).collect();
        settle(&ep, 3).await;
        // Abrupt disconnects, mid-message and after unread replies, end their sessions.
        held[0].write_all(br#"{"jsonrpc":"2.0","id":1,"#).unwrap();
        held[1].write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n").unwrap();
        held.clear();
        settle(&ep, 0).await;
    }

    fn bind_err(sock: &Path) -> String {
        format!("{:#}", Endpoint::bind(sock, || -> Result<Server<Fake>> { bail!("unused") }).err().unwrap())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn bind_is_conservative() {
        let open = Dir::new(0o755);
        assert!(bind_err(&open.0.join("mcp.sock")).contains("mode 0700"));

        let dir = Dir::new(0o700);
        let sock = dir.0.join("mcp.sock");
        fs::write(&sock, "x").unwrap();
        assert!(bind_err(&sock).contains("not a socket"));
        fs::remove_file(&sock).unwrap();

        // A stale socket from a dead server is replaced; a live one is not.
        drop(std::os::unix::net::UnixListener::bind(&sock).unwrap());
        let (old, _) = endpoint(&dir);
        assert!(bind_err(&sock).contains("in use"));

        // An endpoint only removes the socket file it created.
        fs::remove_file(&sock).unwrap();
        let (new, _) = endpoint(&dir);
        drop(old);
        assert!(sock.exists());
        drop(new);
        assert!(!sock.exists());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn connect_opens_no_data() {
        let dir = Dir::new(0o700);
        let data = dir.0.join("data");
        let sock = dir.0.join("none.sock");
        let cli = crate::config::Cli::try_parse_from([
            OsStr::new("superlab"),
            OsStr::new("--data-dir"),
            data.as_os_str(),
            OsStr::new("mcp-connect"),
            sock.as_os_str(),
        ])
        .unwrap();
        assert!(crate::run(cli).await.is_err());
        assert!(!data.exists(), "mcp-connect must not create the data directory");
    }
}
