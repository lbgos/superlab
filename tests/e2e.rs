//! Drives the real binary against disposable fixtures: a temp data dir, a temp
//! notes vault and a fake `ssh` on PATH that fails or hangs.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use std::{fs, thread};
use superlab::mcp::SEARCH_TOOL;

use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_superlab");

struct Fixture {
    dir: PathBuf,
    env: Vec<(&'static str, PathBuf)>,
}

impl Fixture {
    fn new(name: &str) -> Self {
        static N: AtomicUsize = AtomicUsize::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("superlab-e2e-{name}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("bin")).unwrap();
        // Fake ssh: `slow-*` aliases hang, everything else fails like an unreachable host.
        write_exec(&dir.join("bin/ssh"), "#!/bin/sh\ncase \"$*\" in *slow-*) exec sleep 60;; esac\nexit 255\n");
        Self { dir, env: Vec::new() }
    }

    fn data(&self) -> PathBuf {
        self.dir.join("data")
    }

    fn status_config(&self, v: Value) -> PathBuf {
        let p = self.dir.join("status.json");
        fs::write(&p, v.to_string()).unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o600)).unwrap();
        p
    }

    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new(BIN);
        let path = format!("{}:{}", self.dir.join("bin").display(), std::env::var("PATH").unwrap_or_default());
        c.args(args).arg("--data-dir").arg(self.data()).env("PATH", path).env_remove("RUST_LOG");
        c.envs(self.env.iter().map(|(k, v)| (k, v)));
        c
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn write_exec(path: &Path, body: &str) {
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

struct Proc(Child);

impl Drop for Proc {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Server {
    _proc: Proc,
    addr: String,
    cookie: String,
    csrf: String,
}

impl Server {
    fn start(fx: &Fixture, extra: &[&str]) -> Self {
        let mut args = vec!["serve", "--bind", "127.0.0.1:0"];
        args.extend_from_slice(extra);
        let mut child = fx.cmd(&args).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap();
        let stderr = child.stderr.take().unwrap();
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                if let Some(rest) = line.split("listening on http://").nth(1) {
                    let addr: String =
                        rest.chars().take_while(|c| c.is_ascii_digit() || *c == '.' || *c == ':').collect();
                    let _ = tx.send(addr);
                }
            }
        });
        let proc = Proc(child);
        let addr = rx.recv_timeout(Duration::from_secs(20)).expect("server did not start");
        let token = fs::read_to_string(fx.data().join("admin-token")).unwrap();
        let body = json!({ "token": token.trim() }).to_string();
        let (code, headers, body) = http(&addr, "POST", "/api/auth/login", &[], Some(&body));
        assert_eq!(code, 200, "{body}");
        let cookie = headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("set-cookie"))
            .map(|(_, v)| v.split(';').next().unwrap().to_string())
            .unwrap();
        let csrf = serde_json::from_str::<Value>(&body).unwrap()["csrf_token"].as_str().unwrap().to_string();
        Self { _proc: proc, addr, cookie, csrf }
    }

    fn get(&self, path: &str) -> (u16, Value) {
        let (code, _, body) = http(&self.addr, "GET", path, &[("Cookie", &self.cookie)], None);
        (code, serde_json::from_str(&body).unwrap_or(Value::Null))
    }

    fn post(&self, path: &str, body: Value, csrf: bool) -> (u16, Value) {
        let mut headers = vec![("Cookie", self.cookie.as_str())];
        if csrf {
            headers.push(("x-csrf-token", &self.csrf));
        }
        let (code, _, body) = http(&self.addr, "POST", path, &headers, Some(&body.to_string()));
        (code, serde_json::from_str(&body).unwrap_or(Value::Null))
    }

    /// GET /api/status, asserting it answers quickly.
    fn status(&self) -> Value {
        let started = Instant::now();
        let (code, v) = self.get("/api/status");
        let took = started.elapsed();
        assert_eq!(code, 200, "{v}");
        assert!(took < Duration::from_millis(500), "status took {took:?}");
        v
    }
}

fn http(
    addr: &str,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&str>,
) -> (u16, Vec<(String, String)>, String) {
    let mut s = TcpStream::connect(addr).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let body = body.unwrap_or("");
    let mut req =
        format!("{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nContent-Length: {}\r\n", body.len());
    if !body.is_empty() {
        req.push_str("Content-Type: application/json\r\n");
    }
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    req.push_str(body);
    s.write_all(req.as_bytes()).unwrap();
    let mut raw = String::new();
    s.read_to_string(&mut raw).unwrap();
    let (head, body) = raw.split_once("\r\n\r\n").unwrap();
    let mut lines = head.lines();
    let code = lines.next().unwrap().split_whitespace().nth(1).unwrap().parse().unwrap();
    let headers = lines.filter_map(|l| l.split_once(": ")).map(|(k, v)| (k.to_string(), v.to_string())).collect();
    (code, headers, body.to_string())
}

fn host<'a>(status: &'a Value, id: &str) -> &'a Value {
    status["hosts"].as_array().unwrap().iter().find(|h| h["id"] == id).unwrap()
}

fn wait_for(server: &Server, what: &str, done: impl Fn(&Value) -> bool) -> (Value, Duration) {
    let started = Instant::now();
    loop {
        let v = server.status();
        if done(&v) {
            return (v, started.elapsed());
        }
        assert!(started.elapsed() < Duration::from_secs(20), "timed out waiting for {what}: {v}");
        thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn ssh_round_spaces_hosts_and_both_queries_and_recovers_from_resets() {
    let fx = Fixture::new("ssh-round");
    write_exec(
        &fx.dir.join("bin/ssh"),
        r#"#!/bin/sh
cd "${0%/*}" || exit 1
date +%s%3N >> starts
case "$*" in
    *laptop*) source=laptop ;;
    *clickhouse-client*)
        case "$(cat)" in *"AS k,"*) source=traffic ;; *) source=usage ;; esac ;;
    *) exit 1 ;;
esac
echo "$source" >> attempts
if [ "$source" != traffic ] && mkdir "$source"; then
    echo 'kex_exchange_identification: read: Connection reset by peer' >&2
    echo 'Connection reset by UNKNOWN port 65535' >&2
    exit 255
fi
case "$source" in
    laptop) printf '@@begin stat1\ncpu 1 2 3 4\n@@end stat1 0\n' ;;
    usage) echo '{"model":"test","requests":5,"input_tokens":4,"output_tokens":3}' ;;
    traffic) for p in 24h 7d 30d 90d; do
        echo '{"k":"s","p":"'"$p"'","r":5,"ok":5,"f":0,"nr":0,"tin":4,"tout":3,"tcr":0,"tcw":0,"trs":0,"priced":"3","units":"1520000","models":1,"providers":1,"oldest":1,"newest":2}'
    done ;;
esac
"#,
    );
    let cfg = fx.status_config(json!({
        "hosts": [{"id":"laptop","kind":"linux","target":{"type":"ssh","alias":"laptop"}}],
        "usage_ssh": {"ssh_alias":"metrics","ctid":101},
        "host_timeout_secs": 5
    }));
    let server = Server::start(&fx, &["--status-config", cfg.to_str().unwrap()]);
    let (v, _) = wait_for(&server, "first round", |v| v["collector"]["last_round"].is_object());
    assert_eq!(host(&v, "laptop")["stale"], false);
    assert_eq!(v["usage"]["stale"], false);
    assert_eq!(v["usage"]["data"][0]["requests"], 5);
    let (code, traffic) = server.get("/api/cliproxy");
    assert_eq!(code, 200);
    assert_eq!(traffic["stale"], false);
    assert_eq!(traffic["data"]["periods"][0]["requests"], 5);
    for period in traffic["data"]["periods"].as_array().unwrap() {
        assert_eq!(period["cost"], json!({"estimated_usd": 0.000152, "priced_requests": 3}));
    }
    let attempts = fs::read_to_string(fx.dir.join("bin/attempts")).unwrap();
    let mut calls: Vec<_> = attempts.lines().collect();
    calls.sort_unstable();
    assert_eq!(calls, ["laptop", "laptop", "traffic", "usage", "usage"]);
    let starts = fs::read_to_string(fx.dir.join("bin/starts")).unwrap();
    let ms: Vec<u64> = starts.lines().map(|s| s.parse().unwrap()).collect();
    assert_eq!(ms.len(), 5);
    assert!(ms.windows(2).all(|w| w[1] >= w[0] + 250), "{ms:?}");
}

fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs()
}

fn wait_quotas(server: &Server, what: &str, done: impl Fn(&Value) -> bool) -> Value {
    let started = Instant::now();
    loop {
        let (code, v) = server.get("/api/quotas");
        assert_eq!(code, 200, "{v}");
        if done(&v) {
            return v;
        }
        assert!(started.elapsed() < Duration::from_secs(20), "timed out waiting for {what}: {v}");
        thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn quotas_read_the_publisher_snapshot_and_request_paced_refreshes() {
    const A: &str = "0123456789abcdef01234567";
    const B: &str = "fedcba9876543210fedcba98";
    let fx = Fixture::new("quotas");
    // Fake ssh: serves the synthetic snapshot and records each refresh datagram's stdin.
    write_exec(
        &fx.dir.join("bin/ssh"),
        r#"#!/bin/sh
cd "${0%/*}" || exit 1
case "$*" in
    *refresh.sock*) printf '%s\n' "$*" > send-argv; n=$(ls | grep -c '^sent\.'); cat > "sent.$n"; exit 0 ;;
    *snapshot.json*) printf '%s\n' "$*" > read-argv; echo read >> reads; exec cat snapshot.json ;;
esac
exit 255
"#,
    );
    let snapshot = |b_status: &str, at: u64| {
        let v = json!({
            "accounts": [
                {"id": A, "provider": "claude", "label": "Claude 012345", "plan": "Max", "status": "ok", "updated_at": at - 120,
                 "email": "secret@example.com", "windows": [{"label": "5 hours", "remaining_pct": 42.5, "resets_at": at + 3600}],
                 "can_refresh": true, "can_reset": true},
                {"id": B, "provider": "codex", "label": "Codex fedcba", "status": b_status, "error": "raw upstream sk-SECRET",
                 "windows": [], "can_refresh": true, "can_reset": false}
            ],
            "updated_at": at, "stale": false, "can_refresh_all": true
        });
        fs::write(fx.dir.join("bin/snapshot.json"), v.to_string()).unwrap();
    };
    let at = unix_now();
    snapshot("error", at);
    let reads = || fs::read_to_string(fx.dir.join("bin/reads")).map_or(0, |s| s.lines().count());

    let off = Server::start(&fx, &[]);
    assert_eq!(off.get("/api/quotas").0, 404);
    assert_eq!(off.post("/api/quotas/refresh", json!({}), true).0, 404);
    drop(off);

    let cfg = fx.status_config(json!({
        "hosts": [{"id": "here", "kind": "linux", "target": {"type": "local"}}],
        "quotas": {"ssh_alias": "hvx1", "ctid": 105},
        "interval_secs": 30,
        "host_timeout_secs": 5
    }));
    let server = Server::start(&fx, &["--status-config", cfg.to_str().unwrap()]);
    assert_eq!(http(&server.addr, "GET", "/api/quotas", &[], None).0, 401);
    let v = wait_quotas(&server, "first snapshot", |v| v["updated_at"].is_u64());
    let (_, headers, body) = http(&server.addr, "GET", "/api/quotas", &[("Cookie", &server.cookie)], None);
    assert!(headers.iter().any(|(k, v)| k.eq_ignore_ascii_case("cache-control") && v == "no-store"), "{headers:?}");
    for leak in ["secret", "SECRET", "upstream", "email"] {
        assert!(!body.contains(leak), "{leak} in {body}");
    }
    assert_eq!((v["updated_at"].as_u64(), &v["stale"], &v["can_refresh_all"]), (Some(at), &json!(false), &json!(true)));
    let accounts = v["accounts"].as_array().unwrap();
    assert_eq!(accounts[0]["label"], "Claude 012345");
    assert_eq!(accounts[0]["windows"], json!([{"label": "5 hours", "remaining_pct": 42.5, "resets_at": at + 3600}]));
    assert_eq!((&accounts[0]["can_refresh"], &accounts[0]["can_reset"]), (&json!(true), &json!(false)));
    assert_eq!((&accounts[1]["status"], &accounts[1]["error"]), (&json!("error"), &json!("Quota unavailable")));
    let read_argv = fs::read_to_string(fx.dir.join("bin/read-argv")).unwrap();
    assert!(read_argv.contains("-- hvx1 pct exec 105 -- sh -c '"), "{read_argv}");

    // Session, CSRF and a strict body.
    assert_eq!(http(&server.addr, "POST", "/api/quotas/refresh", &[], Some("{}")).0, 401);
    assert_eq!(server.post("/api/quotas/refresh", json!({}), false).0, 403);
    assert_eq!(server.post("/api/quotas/refresh", json!({"id": "all"}), true).0, 400);
    assert_eq!(server.post("/api/quotas/refresh", json!({"id": A.to_uppercase()}), true).0, 400);
    assert_eq!(server.post("/api/quotas/refresh", json!({"reset": true}), true).0, 400);
    assert_eq!(server.post("/api/quotas/refresh", json!({"id": "aaaaaaaaaaaaaaaaaaaaaaaa"}), true).0, 404);
    assert!(!fx.dir.join("bin/sent.0").exists());

    let before = reads();
    let (code, body) = server.post("/api/quotas/refresh", json!({"id": B}), true);
    assert_eq!((code, body), (202, json!({"status": "requested"})));
    assert_eq!(fs::read(fx.dir.join("bin/sent.0")).unwrap(), B.as_bytes());
    let send_argv = fs::read_to_string(fx.dir.join("bin/send-argv")).unwrap();
    assert!(send_argv.contains("-- hvx1 pct exec 105 -- python3 -I -c '") && !send_argv.contains(B), "{send_argv}");
    assert_eq!(server.post("/api/quotas/refresh", json!({"id": B}), true).0, 429);
    let v = server.get("/api/quotas").1;
    assert_eq!((&v["accounts"][0]["can_refresh"], &v["accounts"][1]["can_refresh"]), (&json!(true), &json!(false)));

    // The publisher finishes; the follow-up read shows it well before the next 30 s round.
    snapshot("ok", at + 1);
    let v = wait_quotas(&server, "follow-up read", |v| v["accounts"][1]["status"] == "ok");
    assert!(reads() > before && v["accounts"][1].get("error").is_none());

    let (code, _) = server.post("/api/quotas/refresh", json!({}), true);
    assert_eq!(code, 202);
    assert_eq!(fs::read(fx.dir.join("bin/sent.1")).unwrap(), b"all");
    assert_eq!(server.post("/api/quotas/refresh", json!({}), true).0, 429);
    assert_eq!(server.post("/api/quotas/refresh", json!({"id": A}), true).0, 429);
    let v = server.get("/api/quotas").1;
    assert_eq!(v["can_refresh_all"], false);
    assert!(v["accounts"].as_array().unwrap().iter().all(|a| a["can_refresh"] == false), "{v}");
    assert!(!fx.dir.join("bin/sent.2").exists());
}

#[test]
fn status_is_fast_partial_and_persisted() {
    let fx = Fixture::new("status");
    let cfg = fx.status_config(json!({
        "hosts": [
            {"id": "here", "kind": "linux", "target": {"type": "local"}},
            {"id": "down", "kind": "linux", "target": {"type": "ssh", "alias": "down-host"}},
            {"id": "slow", "kind": "proxmox", "target": {"type": "ssh", "alias": "slow-host"}}
        ],
        "interval_secs": 10,
        "host_timeout_secs": 3,
        "expected_backups": ["notes"]
    }));
    let cfg = cfg.to_str().unwrap();
    let server = Server::start(&fx, &["--status-config", cfg]);

    assert_eq!(http(&server.addr, "GET", "/api/status", &[], None).0, 401);

    // Answers at once, before any host has reported.
    let first = server.status();
    assert_eq!(first["hosts"].as_array().unwrap().len(), 3);
    assert_eq!(host(&first, "slow")["report"], Value::Null);

    // Local and failing hosts land while the slow one still hangs.
    let (v, t_partial) = wait_for(&server, "local and down hosts", |v| {
        host(v, "here")["ok_at"].is_u64() && host(v, "down")["attempt_at"].is_u64()
    });
    let here = host(&v, "here");
    assert_eq!(here["stale"], false);
    assert!(here["report"]["cpu"]["busy_pct"].is_number(), "{here}");
    assert!(here["report"]["memory"]["total_bytes"].as_u64().unwrap() > 0);
    assert!(v["storage"].as_array().unwrap().iter().any(|p| p["host"] == "here"));
    let down = host(&v, "down");
    assert_eq!((down["stale"].clone(), down["report"].clone()), (json!(true), Value::Null));
    assert!(down["error"].as_str().unwrap().contains("ssh connection failed"), "{down}");
    assert!(v["alerts"].as_array().unwrap().iter().any(|a| a["subject"] == "down" && a["severity"] == "critical"));
    assert!(v["alerts"].as_array().unwrap().iter().any(|a| a["subject"] == "notes" && a["kind"] == "backup"));
    assert!(v["agents"]["data"].is_array());
    assert!(v["usage"].is_null(), "usage is opt-in");

    let (v, t_slow) = wait_for(&server, "slow host timeout", |v| host(v, "slow")["attempt_at"].is_u64());
    let slow = host(&v, "slow");
    assert!(slow["error"].as_str().unwrap().contains("timed out after 3s"), "{slow}");
    assert!(v["collector"]["last_round"]["duration_ms"].as_u64().unwrap() < 5_000);
    eprintln!("timings: partial hosts after {t_partial:?}, slow host timed out after {t_slow:?}");

    // Heartbeats need the CSRF token; a failed backup turns into an alert.
    let hb = json!({"kind": "backup", "id": "notes", "state": "failed"});
    assert_eq!(server.post("/api/heartbeats", hb.clone(), false).0, 403);
    assert_eq!(
        server.post("/api/heartbeats", json!({"kind": "backup", "id": "notes", "state": "ok", "prompt": "x"}), true).0,
        422
    );
    let (code, saved) = server.post("/api/heartbeats", hb, true);
    assert_eq!((code, saved["id"].clone()), (200, json!("notes")));
    let (code, err) =
        server.post("/api/heartbeats", json!({"kind": "session", "id": "t3-a", "state": "running"}), true);
    assert_eq!((code, err["error"].clone()), (400, json!("session tracking is off")));
    let v = server.status();
    let notes = v["alerts"].as_array().unwrap().iter().find(|a| a["subject"] == "notes").unwrap();
    assert_eq!(notes["message"], "backup reported failed");
    assert_eq!(v["backups"]["heartbeats"][0]["state"], "failed");
    drop(server);

    // The CLI reads the persisted cache without contacting any host.
    let started = Instant::now();
    let out = fx.cmd(&["status", "--status-config", cfg]).output().unwrap();
    let t_cli = started.elapsed();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(host(&v, "here")["report"]["cpu"].is_object());
    assert!(host(&v, "down")["error"].as_str().unwrap().contains("ssh connection failed"));
    assert!(t_cli < Duration::from_secs(2), "cli status took {t_cli:?}");

    let out = fx
        .cmd(&["heartbeat", "--kind", "inference", "--id", "vllm", "--state", "up", "--metric", "tok_s=41.5"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let out = fx.cmd(&["triage", "--status-config", cfg, "--max-bytes", "4096"]).output().unwrap();
    assert!(out.status.success());
    assert!(out.stdout.len() <= 4097);
    let t: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(t["schema"], "superlab.triage.v1");
    assert_eq!(t["heartbeats"]["inference:up"], 1);
    eprintln!("timings: cli status {t_cli:?}");

    // A world-readable status config is refused.
    fs::set_permissions(cfg, fs::Permissions::from_mode(0o644)).unwrap();
    let out = fx.cmd(&["status", "--status-config", cfg]).output().unwrap();
    assert!(!out.status.success() && String::from_utf8_lossy(&out.stderr).contains("owner-only"));
}

struct Mcp {
    _proc: Proc,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl Mcp {
    fn start(fx: &Fixture, args: &[&str]) -> Self {
        let mut child =
            fx.cmd(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        Self { _proc: Proc(child), stdin, stdout, next_id: 0 }
    }

    fn send(&mut self, msg: Value) {
        writeln!(self.stdin, "{msg}").unwrap();
        self.stdin.flush().unwrap();
    }

    /// Every stdout line must be one JSON-RPC message.
    fn recv(&mut self) -> Value {
        let mut line = String::new();
        self.stdout.read_line(&mut line).unwrap();
        let v: Value = serde_json::from_str(&line).unwrap_or_else(|e| panic!("non-JSON on stdout: {line:?}: {e}"));
        assert_eq!(v["jsonrpc"], "2.0");
        v
    }

    fn rpc(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        let v = self.recv();
        assert_eq!(v["id"], id);
        v
    }

    fn tool(&mut self, name: &str, args: Value) -> Value {
        self.rpc("tools/call", json!({"name": name, "arguments": args}))["result"].clone()
    }
}

#[test]
fn mcp_stdio_with_activity_log() {
    let fx = Fixture::new("mcp");
    let notes = fx.dir.join("notes");
    fs::create_dir_all(notes.join("ops")).unwrap();
    fs::create_dir_all(notes.join("private")).unwrap();
    fs::write(notes.join("ops/disk.md"), "# Disk runbook\n\nRoot filled by journald logs; vacuum them.\n").unwrap();
    fs::write(notes.join("private/plans.md"), "# Plans\n\nDisk upgrade budget.\n").unwrap();
    let notes = notes.to_str().unwrap();
    let cfg = fx.status_config(json!({"hosts": [{"id": "lab", "kind": "linux", "target": {"type": "local"}}]}));
    let cfg = cfg.to_str().unwrap();
    let out = fx.cmd(&["status", "--collect", "--status-config", cfg]).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));

    // Reopen a pre-upgrade database with a pending note. Its key stays reserved until the
    // hub starts and writes the note under it.
    let db = rusqlite::Connection::open(fx.data().join("superlab.db")).unwrap();
    db.execute_batch(
        r#"DROP TABLE note_appends;
           INSERT INTO proposals(kind,payload,payload_sha,idem_key,submitter,status,created)
           VALUES('note_append','{"path":"Inbox.md","text":"legacy"}','old','old-note','mcp','pending',1);"#,
    )
    .unwrap();
    let started = Instant::now();
    let mut mcp = Mcp::start(
        &fx,
        &["mcp", "--notes-root", notes, "--notes-scope", "ops", "--notes-scope", "Inbox.md", "--status-config", cfg],
    );
    let init = mcp.rpc(
        "initialize",
        json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "e2e", "version": "0"}}),
    );
    assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(init["result"]["serverInfo"]["name"], "superlab");
    assert!(init["result"]["instructions"].as_str().unwrap().contains("Inbox.md"));
    mcp.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    let tools: Vec<_> = mcp.rpc("tools/list", json!({}))["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(tools, ["lookup", "read", "request", SEARCH_TOOL]);
    eprintln!("timings: mcp handshake {:?}", started.elapsed());

    // Notes: only the shared prefix is visible.
    let hits = mcp.tool("lookup", json!({"query": "disk", "scope": "notes"}));
    let ids: Vec<_> = hits["structuredContent"]["items"].as_array().unwrap().iter().map(|i| i["id"].clone()).collect();
    assert_eq!(ids, [json!("notes:ops/disk.md")]);
    let doc = mcp.tool("read", json!({"id": "notes:ops/disk.md"}));
    assert!(doc["structuredContent"]["text"].as_str().unwrap().contains("journald"));
    assert_eq!(mcp.tool("read", json!({"id": "notes:private/plans.md"}))["isError"], true);
    assert_eq!(mcp.tool("lookup", json!({"query": "x", "scope": "shell"}))["isError"], true);

    // Ranked search: a hit opens at its line through read; the host it names comes along.
    let found = mcp.tool(SEARCH_TOOL, json!({"query": "lab journald"}));
    let hit = found["structuredContent"]["hits"][0].clone();
    assert_eq!(hit["id"], "notes:ops/disk.md");
    let page = mcp.tool("read", json!({"id": hit["id"], "cursor": hit["cursor"]}));
    assert!(page["structuredContent"]["text"].as_str().unwrap().starts_with("Root filled by journald"));
    assert_eq!(found["structuredContent"]["fleet"][0]["id"], "fleet:host:lab");
    let none = mcp.tool(SEARCH_TOOL, json!({"query": "budget"}));
    assert_eq!(none["structuredContent"]["hits"], json!([]));

    // Fleet: typed host and storage records from the persisted cache.
    let hits = mcp.tool("lookup", json!({"query": "lab", "scope": "fleet"}));
    let items = hits["structuredContent"]["items"].as_array().unwrap().clone();
    assert_eq!(items[0]["id"], "fleet:host:lab");
    assert!(items.iter().any(|i| i["id"].as_str().unwrap().starts_with("fleet:storage:lab:")));
    let doc = mcp.tool("read", json!({"id": "fleet:host:lab"}));
    let body: Value = serde_json::from_str(doc["structuredContent"]["text"].as_str().unwrap()).unwrap();
    assert_eq!((body["meta"]["host"].clone(), body["meta"]["stale"].clone()), (json!("lab"), json!(false)));
    assert!(body["report"]["memory"]["total_bytes"].as_u64().unwrap() > 0);

    // Notes are written immediately. Search sees the append despite a warm index.
    let append = |key: &str, text: &str| json!({"kind":"note_append","payload":{"path":"Inbox.md","text":text},"idempotency_key":key});
    let old = mcp.tool("request", append("old-note", "legacy"));
    assert_eq!(old["structuredContent"]["status"], "conflict");
    assert_eq!(old["isError"], true);
    assert_eq!(mcp.tool("read", json!({"id":"proposal:1"}))["structuredContent"]["status"], "archived");
    let note = append("new-note", "checkCT792");
    let saved = mcp.tool("request", note.clone());
    assert_eq!(saved["structuredContent"]["status"], "written");
    assert!(saved["structuredContent"].get("id").is_none());
    assert_eq!(mcp.tool("request", note)["structuredContent"]["status"], "duplicate");
    let found = mcp.tool(SEARCH_TOOL, json!({"query":"checkCT792"}));
    assert_eq!(found["structuredContent"]["hits"][0]["id"], "notes:Inbox.md");
    assert_eq!(fs::read_to_string(Path::new(notes).join("Inbox.md")).unwrap(), "checkCT792\n");

    // Operational requests are recorded in the activity log and run nothing; nothing can approve them.
    let req = json!({"kind": "maintenance", "payload": {"target": "lab", "action": "vacuum-journal", "reason": "root at 91%"}, "idempotency_key": "e2e-0001"});
    let filed = mcp.tool("request", req.clone());
    assert_eq!(filed["structuredContent"], json!({"id": "proposal:2", "status": "recorded", "replayed": false}));
    assert_eq!(mcp.tool("request", req)["structuredContent"]["replayed"], true);
    let bad =
        mcp.tool("request", json!({"kind": "shell", "payload": {"cmd": "rm -rf /"}, "idempotency_key": "e2e-0002"}));
    assert_eq!(bad["isError"], true);
    assert_eq!(
        mcp.rpc("tools/call", json!({"name": "approve", "arguments": {"id": "proposal:2"}}))["error"]["code"],
        -32602
    );
    assert_eq!(mcp.rpc("proposals/approve", json!({"id": 2}))["error"]["code"], -32601);

    // The hub writes the pending legacy note once at start and marks it written.
    let server = Server::start(&fx, &["--status-config", cfg, "--notes-root", notes, "--mcp-notes-scope", "Inbox.md"]);
    assert_eq!(fs::read_to_string(Path::new(notes).join("Inbox.md")).unwrap(), "checkCT792\nlegacy\n");
    assert_eq!(mcp.tool("request", append("old-note", "legacy"))["structuredContent"]["status"], "duplicate");
    let legacy = mcp.tool("read", json!({"id":"proposal:1"}))["structuredContent"].clone();
    assert_eq!(
        (legacy["status"].as_str(), legacy["review_note"].as_str()),
        (Some("approved"), Some("written to Inbox.md"))
    );

    // Nothing waits for review: today's clients poll an empty queue, the status report has
    // no proposals, and the decision route is gone without touching any row.
    assert_eq!(server.get("/api/proposals?status=pending&limit=500"), (200, json!([])));
    assert_eq!(server.get("/api/proposals?status=approved&limit=100"), (200, json!([])));
    assert_eq!(server.get("/api/proposals"), (200, json!([])));
    assert!(server.status().get("proposals").is_none());
    for decision in [json!({"decision": "approve", "note": "ok"}), json!({"decision": "reject"})] {
        for id in [1, 2] {
            let (code, body) = server.post(&format!("/api/proposals/{id}/decision"), decision.clone(), true);
            assert_eq!((code, body["error"].as_str()), (404, Some("no such endpoint")));
        }
    }
    let intact: i64 = db
        .query_row(
            "SELECT count(*) FROM proposals WHERE (id=1 AND status='approved' AND reviewer='hub'
               AND idem_key='old-note' AND payload=?1)
               OR (id=2 AND status='pending' AND reviewer IS NULL AND reviewed IS NULL)",
            [r#"{"path":"Inbox.md","text":"legacy"}"#],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(intact, 2);
    let token = fs::read_to_string(fx.data().join("admin-token")).unwrap();
    assert_eq!(server.post("/api/auth/reauth", json!({"token": "wrong"}), true).0, 403);
    assert_eq!(server.post("/api/auth/reauth", json!({"token": token.trim()}), false).0, 403);
    assert_eq!(server.post("/api/auth/reauth", json!({"token": token.trim()}), true).0, 200);
    let st = mcp.tool("read", json!({"id": "proposal:2"}));
    assert_eq!(st["structuredContent"], json!({"id": "proposal:2", "kind": "maintenance", "status": "recorded"}));

    // The activity log: everything agents did, newest first, in pages. The self-reported
    // label is kept; the note the hub wrote at start has none. Note text is never listed.
    let (code, first) = server.get("/api/activity?limit=2");
    assert_eq!(code, 200, "{first}");
    let next = first["next"].as_str().unwrap().to_string();
    let (_, rest) = server.get(&format!("/api/activity?limit=2&before={next}"));
    assert_eq!(rest["next"], Value::Null);
    let mut entries: Vec<Value> =
        first["entries"].as_array().unwrap().iter().chain(rest["entries"].as_array().unwrap()).cloned().collect();
    assert!(entries.windows(2).all(|w| w[0]["at"].as_i64() >= w[1]["at"].as_i64()));
    assert!(!serde_json::to_string(&entries).unwrap().contains("checkCT792"));
    entries.sort_by_key(|e| e["id"].as_str().unwrap().to_string());
    for e in &mut entries {
        assert!(e["at"].as_i64().unwrap() > 1_700_000_000, "{e}");
        e.as_object_mut().unwrap().remove("at");
    }
    assert_eq!(
        entries,
        [
            json!({"id": "inbox:1", "kind": "note_append", "summary": "Inbox.md, 11 bytes", "result": "written", "agent": "e2e 0", "offset": 0}),
            json!({"id": "inbox:2", "kind": "note_append", "summary": "Inbox.md, 7 bytes", "result": "written", "agent": "agent", "offset": 11}),
            json!({"id": "proposal:2", "kind": "maintenance", "summary": "vacuum-journal lab: root at 91%", "result": "recorded", "agent": "e2e 0", "offset": null}),
        ]
    );
    // The offset opens Inbox.md at the appended entry.
    let inbox = fs::read(Path::new(notes).join("Inbox.md")).unwrap();
    assert_eq!(&inbox[11..], b"legacy\n");
    assert_eq!(server.get("/api/activity?before=x").0, 400);
    assert_eq!(server.get("/api/activity?limit=0").0, 400);
    let (code, _, _) = http(&server.addr, "GET", "/api/activity", &[], None);
    assert_eq!(code, 401);

    // EOF ends the session cleanly.
    let Mcp { _proc: mut proc, stdin, .. } = mcp;
    drop(stdin);
    let status = proc.0.wait().unwrap();
    assert!(status.success());
}

fn power_fixture() -> (Fixture, PathBuf, PathBuf) {
    let fx = Fixture::new("power");
    let probe = [
        ("hostname", "node-a.lan".to_string()),
        ("sessions", String::new()),
        (
            "pve_guests",
            json!([
                {"type": "lxc", "vmid": 107, "name": "media", "status": "running", "node": "node-a"},
                {"type": "lxc", "vmid": 727, "name": "demo-wiki", "status": "running", "node": "node-a"}
            ])
            .to_string(),
        ),
        ("pve_active", "[]".to_string()),
    ]
    .iter()
    .map(|(name, body)| format!("@@begin {name}\n{body}\n\n@@end {name} 0\n"))
    .collect::<String>();
    fs::write(fx.dir.join("bin/probe.out"), probe).unwrap();
    write_exec(
        &fx.dir.join("bin/ssh"),
        r#"#!/bin/sh
cd "${0%/*}" || exit 1
for last; do :; done
printf '%s\n' "$*" >> ssh.log
if [ "$last" = "sh -s" ]; then
    cat > current.in
    if grep -q pve_active current.in; then
        cp current.in script.in
        state=running
    else
        state=stopped
    fi
    cat probe.out
    printf '%s\n' '@@begin pve_lxc' '[{"vmid":107,"name":"media","status":"'"$state"'"}]' '' '@@end pve_lxc 0'
    exit 0
fi
if [ -e pause ]; then
    touch sent
    for i in $(seq 1 100); do
        [ -e pause ] || break
        sleep 0.1
    done
fi
exit 0
"#,
    );
    let status = fx.status_config(json!({
        "hosts": [
            {"id": "ct726", "kind": "linux", "target": {"type": "local"}},
            {"id": "hvx1", "kind": "proxmox", "target": {"type": "ssh", "alias": "hvx1"}}
        ],
        "interval_secs": 3600
    }));
    let power = fx.dir.join("power.json");
    fs::write(
        &power,
        json!({
            "protected": {"hosts": ["hvx1", "hvx2"], "guests": ["hvx2/726", "hvx1/727"]},
            "guest_nodes": [{"host": "hvx1", "hostname": "node-a"}],
            "targets": [{"kind": "container", "host": "hvx1", "vmid": 107, "name": "media", "timeout_secs": 120}]
        })
        .to_string(),
    )
    .unwrap();
    fs::set_permissions(&power, fs::Permissions::from_mode(0o600)).unwrap();

    (fx, status, power)
}

#[test]
fn interrupted_power_survives_two_real_hub_restarts_without_replay() {
    let (mut fx, status, power) = power_fixture();
    fx.env.push(("SUPERLAB_POWER_CONFIG", power));
    let start = || Server::start(&fx, &["--status-config", status.to_str().unwrap()]);
    let server = start();
    let target = "hvx1/107";
    let (_, plan) = server.post("/api/power/preview", json!({"target": target}), true);
    let pause = fx.dir.join("bin/pause");
    fs::write(&pause, "").unwrap();
    let body = json!({"preview_id": plan["preview_id"], "target":target, "confirm":target});
    let (code, reply) = server.post("/api/power/execute", body, true);
    assert_eq!(code, 202, "{reply}");
    let op = &reply["operation"];
    let started = Instant::now();
    while !fx.dir.join("bin/sent").exists() {
        assert!(started.elapsed() < Duration::from_secs(6), "fake ssh never started");
        thread::sleep(Duration::from_millis(10));
    }
    drop(server);
    for _ in 0..2 {
        let server = start();
        let (_, status) = server.get("/api/power/targets");
        let hold = &status["interrupted"][0];
        assert_eq!(hold["id"], op["id"]);
        assert_eq!(hold["deadline_us"], op["deadline_us"]);
        assert!(hold["finished_us"].is_u64());
        assert_eq!(hold["state"], "unknown");
        for action in ["force_stop", "restart"] {
            let body = json!({"target":target, "action":action});
            assert_eq!(server.post("/api/power/preview", body, true).0, 409);
        }
    }
    fs::remove_file(pause).unwrap();
    let log = fs::read_to_string(fx.dir.join("bin/ssh.log")).unwrap();
    assert_eq!(log.lines().filter(|line| !line.ends_with("sh -s")).count(), 1);
}

/// The real ssh transport against a fake `ssh` that logs its argv: one fresh probe for the
/// preview, one for execute, then exactly one fixed graceful command, never replayed.
#[test]
fn power_sends_one_fixed_graceful_command_over_the_fleet_ssh_route() {
    let (mut fx, status, power) = power_fixture();
    let plain = Server::start(&fx, &["--status-config", status.to_str().unwrap()]);
    assert_eq!(plain.get("/api/power/targets").0, 404, "power is opt-in");
    drop(plain);

    fx.env.push(("SUPERLAB_POWER_CONFIG", power));
    let server = Server::start(&fx, &["--status-config", status.to_str().unwrap()]);
    let (code, targets) = server.get("/api/power/targets");
    assert_eq!(code, 200, "{targets}");
    assert_eq!(targets["targets"][0]["id"], "hvx1/107");

    let (code, preview) = server.post("/api/power/preview", json!({"target": "hvx1/107"}), true);
    assert_eq!(code, 200, "{preview}");
    assert_eq!(preview["blockers"], json!([]));
    let id = preview["preview_id"].as_str().unwrap().to_string();
    let body = json!({"preview_id": id, "target": "hvx1/107", "confirm": "hvx1/107"});
    let (code, v) = server.post("/api/power/execute", body.clone(), true);
    assert_eq!(code, 202, "{v}");
    let op_id = v["operation"]["id"].as_i64().unwrap();
    let started = Instant::now();
    let op = loop {
        let (code, op) = server.get(&format!("/api/power/operations/{op_id}"));
        assert_eq!(code, 200, "{op}");
        if op["state"] != "running" {
            break op;
        }
        assert!(started.elapsed() < Duration::from_secs(20), "operation never settled: {op}");
        thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(op["state"], "accepted", "{op}");
    assert_eq!(op["guest_status"], "stopped");
    assert_eq!(op["action"], "shutdown");
    let (code, v) = server.post("/api/power/execute", body, true);
    assert_eq!((code, v["operation"]["id"].as_i64()), (409, Some(op_id)));

    let script = fs::read_to_string(fx.dir.join("bin/script.in")).unwrap();
    assert!(script.contains("pvesh get /cluster/resources --type vm") && !script.contains("107"), "{script}");
    let log = fs::read_to_string(fx.dir.join("bin/ssh.log")).unwrap();
    let writes: Vec<_> = log.lines().filter(|l| !l.ends_with("sh -s")).collect();
    assert_eq!(writes.len(), 1, "{log}");
    assert!(writes[0].ends_with("-- hvx1 /usr/sbin/pct shutdown 107 --timeout 120 --forceStop 0"), "{log}");
    for opt in ["BatchMode=yes", "StrictHostKeyChecking=yes", "ForwardAgent=no", "ClearAllForwardings=yes"] {
        assert!(writes[0].contains(opt), "{opt}");
    }
}

#[test]
fn bot_replies_need_the_console_session_csrf_and_same_origin() {
    let mut fx = Fixture::new("bots");
    let secret = |name: &str, body: &str| {
        let p = fx.dir.join(name);
        fs::write(&p, body).unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o600)).unwrap();
        p
    };
    let header = secret("read-header", "Authorization: Bearer read\n");
    let owner = secret("owner-header", "Authorization: Bearer owner\n");
    let thread = json!({
        "snapshotSequence": 3, "historyCursor": null, "hasMoreHistory": false, "latestLocalTurnOrdinal": null,
        "projection": { "thread": { "id": "thread-main_1" }, "visibleTurnItems": [] }
    });
    let list = json!([
        { "threadId": "thread-main_1", "name": "Main" },
        { "threadId": "t2", "name": "Paused", "stopped": true }
    ]);
    write_exec(
        &fx.dir.join("bin/curl"),
        &format!(
            r#"#!/bin/sh
cd "${{0%/*}}" || exit 1
for last; do :; done
cat > /dev/null
printf '%s\n' "$last" >> curl.log
case "$last" in
*/api/bots/list) printf '%s' '{list}';;
*/bounded) printf '%s' '{thread}';;
*/api/bots/*) printf '%s' '{{}}';;
*) exit 22;;
esac
"#
        ),
    );
    let config = secret(
        "bots.json",
        &json!({
            "curl": fx.dir.join("bin/curl"),
            "base_url": "http://127.0.0.1:9",
            "header_file": header,
            "owner_header_file": owner,
            "timeout_secs": 2
        })
        .to_string(),
    );
    fx.env.push(("SUPERLAB_BOTS_CONFIG", config));
    let server = Server::start(&fx, &[]);

    let (code, snap) = server.get("/api/bots?request=1");
    assert_eq!(code, 200, "{snap}");
    assert_eq!(snap["capabilities"]["send"], true);
    let (code, conv) = server.get("/api/bots/conversation?bot=thread-main_1&request=2");
    assert_eq!((code, &conv["sequence"], &conv["cursor"]), (200, &json!(3), &Value::Null), "{conv}");
    assert_eq!(server.get("/api/bots/conversation?request=3").0, 400);

    let send =
        |bot: &str| json!({ "bot": bot, "text": "hi", "clientMessageId": "0f8fad5b-d9cb-469f-a165-70867728950e" });
    let (code, body) = server.post("/api/bots/send?request=4", send("thread-main_1"), false);
    assert_eq!((code, body["error"].as_str()), (403, Some("missing or invalid CSRF token")));
    let headers =
        [("Cookie", server.cookie.as_str()), ("x-csrf-token", server.csrf.as_str()), ("Origin", "http://evil.example")];
    let (code, _, body) =
        http(&server.addr, "POST", "/api/bots/send", &headers, Some(&send("thread-main_1").to_string()));
    assert_eq!(code, 403, "{body}");
    let (code, _, _) = http(&server.addr, "POST", "/api/bots/send", &[], Some(&send("thread-main_1").to_string()));
    assert_eq!(code, 401);
    let (code, body) = server.post("/api/bots/send", json!({ "bot": "thread-main_1" }), true);
    assert_eq!((code, body["error"].as_str()), (400, Some("expected {bot, text, clientMessageId}")));
    let (code, body) = server.post("/api/bots/send?request=5", send("t-unknown"), true);
    assert_eq!((code, body["error"].as_str()), (404, Some("no such bot")));
    let (code, body) = server.post("/api/bots/send", send("t2"), true);
    assert_eq!((code, body["error"].as_str()), (409, Some("the bot is stopped")));
    let log = fs::read_to_string(fx.dir.join("bin/curl.log")).unwrap();
    assert!(!log.contains("websocket-ticket"), "no refused send reached the owner credential: {log}");

    // Past every check, nothing listens on the bots origin: the ticket fails, so nothing was sent.
    let (code, body) = server.post("/api/bots/send", send("thread-main_1"), true);
    assert_eq!((code, body["outcome"].as_str()), (502, Some("not_dispatched")), "{body}");
    let log = fs::read_to_string(fx.dir.join("bin/curl.log")).unwrap();
    assert_eq!(log.matches("http://127.0.0.1:9/api/auth/websocket-ticket/rpc").count(), 1, "{log}");
}

fn forge_config(fx: &Fixture, dir: &Path) -> Value {
    json!({"forge":{"config":{
        "data_dir":dir, "workspace_root":fx.dir.join("ws"), "lease_ms":1000,
        "min_free_disk_bytes":1, "min_free_ram_bytes":1, "max_output_bytes":65536, "max_snapshot_bytes":1024,
        "repos":[{"name":"app","recipes":["check"]}],
        "recipes":[{"name":"check","argv":["/bin/true"],"timeout_ms":6000,
                    "cpu_secs":1,"mem_bytes":67108864,"max_file_bytes":1024}]
    }, "share_diagnostics":true, "max_work_jobs":1}})
}

#[test]
fn forge_idle_probe_wakes_for_new_jobs_and_web_never_shares_raw_build_credentials() {
    let mut fx = Fixture::new("forge");
    let ops = fx.dir.join("ops.json");
    let dir = fx.dir.join("queue");
    let config = forge_config(&fx, &dir);
    fs::write(&ops, config.to_string()).unwrap();
    fs::set_permissions(&ops, fs::Permissions::from_mode(0o600)).unwrap();
    fx.env.push(("SUPERLAB_OPS_CONFIG", ops));
    let status = fx.status_config(json!({"hosts":[],"agents":[]}));
    let server = Server::start(&fx, &["--status-config", status.to_str().unwrap()]);
    let probe = "/api/jobs?limit=100&idle_after=0";
    assert_eq!(server.get(probe).0, 204);
    let db = rusqlite::Connection::open(dir.join("forge.db")).unwrap();
    let output = format!(
        "\x1b[31merror E7391 buffer exhausted\x1b[0m\nerror: postgres://app:fixture@db.invalid\nDB_PASS=fixture\n{}\nsha256:{}\nsec\x1b[0mret=fixture\npassword=\nerror: fixture\n[output truncated]\ncafe1234",
        "cafe".repeat(16),
        "abcd".repeat(16)
    );
    db.execute(
        "INSERT INTO forge_jobs(idem_key,req_hash,repo,recipe,snapshot,origin,retry_safe,state,output,created_ms,updated_ms)
         VALUES('one','hash','app','check','digest','web',0,'failed',?1,1,2)", [output],
    ).unwrap();
    let (code, history) = server.get(probe);
    assert_eq!(code, 200);
    let (code, job) = server.get("/api/jobs/1");
    assert_eq!(code, 200);
    for row in [&history[0], &job] {
        assert_eq!(row["diagnostic"], "error E7391 buffer exhausted");
        assert!(row["output"].is_null() && !row.to_string().contains("fixture") && !row.to_string().contains("cafe"));
    }
    assert!(job["log"].as_str().unwrap().contains(&format!("sha256:{}", "abcd".repeat(16))));
    assert_eq!(server.get("/api/jobs?limit=100&idle_after=1").0, 204);
}

#[test]
fn forge_idle_list_recovers_late_success_without_a_detail_lookup() {
    let mut fx = Fixture::new("late-forge");
    let ops = fx.dir.join("ops.json");
    let dir = fx.dir.join("queue");
    let mut config = forge_config(&fx, &dir);
    config["forge"]["workers"] = json!([{"id":"guest","trusted_worker":"guest",
        "offload":{"ssh_host":"guest","remote_argv":["/bin/receive"]},"rpc_argv":["/bin/rpc"]}]);
    fs::write(&ops, config.to_string()).unwrap();
    fs::set_permissions(&ops, fs::Permissions::from_mode(0o600)).unwrap();
    fx.env.push(("SUPERLAB_OPS_CONFIG", ops));
    let status = fx.status_config(json!({"hosts":[],"agents":[]}));
    let server = Server::start(&fx, &["--status-config", status.to_str().unwrap()]);
    let id = 1_000_000_000_000_i64;
    let job = json!({"id":id,"repo":"app","recipe":"check","snapshot":"digest","origin":"web",
        "worker":"guest","state":"queued","attempts":0,"cancel_requested":false,
        "created_ms":1,"updated_ms":1,"deadline_ms":2});
    let db = rusqlite::Connection::open(dir.join("forge-routes.db")).unwrap();
    db.execute(
        "INSERT INTO routes(id,request,fingerprint,run,worker,worker_key,data,pending,active)
            VALUES(?1,'one','hash',?1,'guest','fixture',?2,0,1)",
        rusqlite::params![id, job.to_string()],
    )
    .unwrap();
    assert_eq!(server.get("/api/jobs").1[0]["state"], "unknown");
    let mut receipt = job;
    receipt["id"] = json!(7);
    receipt["state"] = json!("succeeded");
    receipt["exit_code"] = json!(0);
    let ssh = fx.dir.join("bin/ssh");
    write_exec(
        &ssh,
        &format!(
            "#!/bin/sh\ncase \"$*\" in *lookup*) echo '{}' ;; *) exit 255 ;; esac\n",
            json!({"lookup":{"fixture":receipt}})
        ),
    );
    let probe = format!("/api/jobs?limit=100&idle_after={id}");
    let (code, list) = server.get(&probe);
    assert_eq!(code, 200);
    assert_eq!(list[0]["state"], "succeeded");
    write_exec(&ssh, "#!/bin/sh\nexit 255\n");
    assert_eq!(server.get(&probe).0, 204);
    assert_eq!(server.get("/api/jobs").1[0]["state"], "succeeded");
    assert_eq!(server.get(&format!("/api/jobs/{id}")).1["state"], "succeeded");
}
