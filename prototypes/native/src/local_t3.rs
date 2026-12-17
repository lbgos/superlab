//! Linux only. The desktop owns this coordinator. A page, link or renderer message
//! must never be able to call enter. Cancel on leaving Code or changing its origin.
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    env,
    fs::{self, File, OpenOptions},
    io::{self, BufRead, BufReader, Read, Write},
    os::unix::{
        fs::{MetadataExt, OpenOptionsExt},
        io::{AsRawFd, OwnedFd},
        net::UnixStream,
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
    thread,
    time::{Duration, Instant},
};

pub const LOCAL_T3_ORIGIN: &str = "http://127.0.0.1:3773";
const CHECK_TIMEOUT: Duration = Duration::from_secs(10);
const MINT_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_OUTPUT: usize = 64 * 1024;

pub enum Trigger {
    CodeEntry,
    Retry,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Outcome {
    Offline,
    SessionTimeout,
    Unverified,
    NotT3,
    SignedIn,
    Unsupported,
    SignedOut,
    Declined,
    MintFailed,
    Error,
}

pub enum Event {
    /// GET /api/auth/session and /.well-known/t3/environment in the exact
    /// local partition with cookies, no redirects, no cache and 5s per request.
    Probe {
        id: u64,
    },
    /// Show native confirmation after sign-out or revocation.
    Confirm {
        id: u64,
    },
    /// Immediately load in a fresh private local Code page, blocking redirects.
    Pair(PairUrl),
    Finished(Outcome),
}

// Intentionally neither Debug, Display, Serialize nor Clone.
pub struct PairUrl(String);

impl PairUrl {
    pub fn into_string(self) -> String {
        self.0
    }
}

pub struct LocalT3 {
    record: PathBuf,
    proc: PathBuf,
    id: u64,
    phase: Phase,
    manual: bool,
    asked: bool,
    failures: u8,
    attempt: Option<String>,
}

enum Phase {
    Idle,
    Checking(Work<Listener>),
    Probing(Result<Listener, Outcome>, Instant),
    Asking(Listener, String),
    Minting(Work<PairUrl>),
    Finished(Outcome),
}

impl LocalT3 {
    pub fn new(record_file: PathBuf) -> Self {
        Self {
            record: record_file,
            proc: "/proc".into(),
            id: 0,
            phase: Phase::Idle,
            manual: false,
            asked: false,
            failures: 0,
            attempt: None,
        }
    }

    pub fn pending(&self) -> bool {
        !matches!(self.phase, Phase::Idle)
    }

    pub fn cancel(&mut self) {
        self.phase = Phase::Idle;
    }

    pub fn interrupted(&self) -> bool {
        self.attempt.is_some() && !self.pending()
    }

    pub fn can_retry(&self) -> bool {
        self.failures < 2
    }

    pub fn manual_pair(&mut self) {
        self.cancel();
        self.attempt = None;
        self.manual = true;
    }

    pub fn signed_out(&mut self) {
        self.manual_pair();
        let _ = remember(&self.record, None);
    }

    pub fn enter(&mut self, origin: &str, trigger: Trigger) {
        if origin != LOCAL_T3_ORIGIN {
            self.cancel();
            return;
        }
        if self.pending() || !self.can_retry() || (self.interrupted() && matches!(trigger, Trigger::CodeEntry)) {
            return;
        }
        self.id += 1;
        let proc = self.proc.clone();
        self.phase = Phase::Checking(Work::start(CHECK_TIMEOUT, move |stop| listener(&proc, stop)));
    }

    pub fn poll(&mut self) -> Option<Event> {
        let result = match &mut self.phase {
            Phase::Asking(..) if !self.asked => {
                self.asked = true;
                return Some(Event::Confirm { id: self.id });
            }
            Phase::Idle | Phase::Asking(..) => return None,
            Phase::Checking(work) => {
                // A user-installed server can serve an existing browser session
                // without being a trusted executable for automatic pairing.
                let listener = work.ready()?;
                self.phase = Phase::Probing(listener, Instant::now());
                return Some(Event::Probe { id: self.id });
            }
            Phase::Probing(_, start) if start.elapsed() < CHECK_TIMEOUT => return None,
            Phase::Probing(..) => Event::Finished(Outcome::SessionTimeout),
            Phase::Minting(work) => match work.ready()? {
                Err(outcome) => Event::Finished(outcome),
                Ok(url) => Event::Pair(url),
            },
            Phase::Finished(outcome) => Event::Finished(*outcome),
        };
        self.cancel();
        Some(result)
    }

    /// Accept only the reduced response from the pending private session probe.
    pub fn probe(&mut self, id: u64, authenticated: bool, one_time_token: bool, environment_id: &str) {
        if self.id != id || !matches!(self.phase, Phase::Probing(..)) {
            return;
        }
        let Phase::Probing(server, start) = std::mem::replace(&mut self.phase, Phase::Idle) else { unreachable!() };
        if start.elapsed() >= CHECK_TIMEOUT {
            self.phase = Phase::Finished(Outcome::SessionTimeout);
            return;
        }
        if !valid_id(environment_id) {
            self.phase = Phase::Finished(Outcome::NotT3);
            return;
        }
        let server = match server {
            Ok(server) => server,
            Err(reason) => {
                // Never change the trusted sign-in record or mint a grant on
                // the strength of an unverified server's response.
                let outcome = if authenticated && self.attempt.is_none() {
                    crate::code_timing::log(&format!(
                        "Code browser session active; pairing helper unavailable ({reason:?})"
                    ));
                    Outcome::SignedIn
                } else {
                    reason
                };
                self.phase = Phase::Finished(outcome);
                return;
            }
        };
        let outcome = if authenticated {
            self.signed_in(environment_id)
        } else if !one_time_token {
            Outcome::Unsupported
        } else if self.attempt.as_deref() != Some(environment_id)
            && (self.manual || signed_in_before(&self.record, environment_id))
        {
            if !self.asked {
                self.phase = Phase::Asking(server, environment_id.into());
                return;
            }
            Outcome::SignedOut
        } else {
            self.mint(server, environment_id.into());
            return;
        };
        self.phase = Phase::Finished(outcome);
    }

    pub fn redeemed(&mut self, environment: Option<&str>) -> bool {
        let Some(environment) = environment else { return false };
        self.attempt.as_deref() == Some(environment) && self.signed_in(environment) == Outcome::SignedIn
    }

    fn signed_in(&mut self, environment: &str) -> Outcome {
        if remember(&self.record, Some(environment)).is_err() {
            return Outcome::Error;
        }
        if self.attempt.take().is_some() {
            self.failures -= 1;
        }
        self.manual = false;
        self.asked = false;
        Outcome::SignedIn
    }

    pub fn confirm(&mut self, id: u64, allowed: bool) {
        if self.id != id || !self.asked || !matches!(self.phase, Phase::Asking(..)) {
            return;
        }
        let Phase::Asking(server, environment) = std::mem::replace(&mut self.phase, Phase::Idle) else {
            unreachable!()
        };
        if allowed {
            self.mint(server, environment);
        } else {
            self.phase = Phase::Finished(Outcome::Declined);
        }
    }

    fn mint(&mut self, server: Listener, environment: String) {
        // Count an interrupted mint against the budget too. The CLI may already have issued a grant.
        self.failures += 1;
        let proc = self.proc.clone();
        let work = Work::start(MINT_TIMEOUT + 2 * CHECK_TIMEOUT, move |stop| {
            server.recheck(&proc, stop)?;
            let url = run_cli(server.command()?, stop, MINT_TIMEOUT).ok_or(Outcome::MintFailed)?;
            server.recheck(&proc, stop)?;
            Ok(url)
        });
        self.attempt = Some(environment);
        self.phase = Phase::Minting(work);
    }
}

fn valid_id(id: &str) -> bool {
    (1..=200).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_graphic())
}

fn signed_in_before(path: &Path, environment: &str) -> bool {
    let file = match OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path) {
        Ok(file) => file,
        Err(e) => return e.kind() != io::ErrorKind::NotFound,
    };
    // Only a valid record for another environment permits a new automatic grant.
    if !file.metadata().is_ok_and(|m| m.is_file() && m.len() <= 4096) {
        return true;
    }
    let Ok(record) = serde_json::from_reader::<_, Value>(file.take(4096)) else { return true };
    record["version"] != 1 || !record["environmentId"].as_str().is_some_and(|id| valid_id(id) && id != environment)
}

fn remember(path: &Path, environment: Option<&str>) -> io::Result<()> {
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    let mut file = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
    let record = json!({"version": 1, "environmentId": environment});
    let result = writeln!(file, "{record}").and_then(|_| fs::rename(&tmp, path));
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

// Each operation has a private channel. Dropping it also cancels a running CLI.
struct Work<T> {
    done: Receiver<Result<T, Outcome>>,
    stop: Arc<AtomicBool>,
    deadline: Instant,
}

impl<T: Send + 'static> Work<T> {
    fn start(timeout: Duration, run: impl FnOnce(&AtomicBool) -> Result<T, Outcome> + Send + 'static) -> Self {
        let (tx, done) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = stop.clone();
        let _ = thread::Builder::new().spawn(move || {
            let _ = tx.send(run(&worker_stop));
        });
        Self { done, stop, deadline: Instant::now() + timeout }
    }

    fn ready(&self) -> Option<Result<T, Outcome>> {
        if Instant::now() >= self.deadline {
            return Some(Err(Outcome::Error));
        }
        match self.done.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err(Outcome::Error)),
        }
    }
}

impl<T> Drop for Work<T> {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

type Sockets = BTreeSet<PathBuf>;

// /proc/net/tcp{,6} uses native byte order per 32-bit word. Include wildcard
// and IPv4-mapped sockets, since they too may answer IPv4 loopback requests.
fn sockets(proc: &Path, uid: u32) -> Result<Sockets, Outcome> {
    let loopback = format!("{:08X}", u32::from_ne_bytes([127, 0, 0, 1]));
    let mapped = format!("0000000000000000{:08X}", u32::from_ne_bytes([0, 0, 255, 255]));
    let addresses = [
        loopback.clone(),
        "00000000".into(),
        "0".repeat(32),
        format!("{mapped}{loopback}"),
        format!("{mapped}00000000"),
    ];
    let mut wanted = Sockets::new();
    for table in ["net/tcp", "net/tcp6"] {
        let file = match File::open(proc.join(table)) {
            Ok(file) => file,
            Err(e) if table == "net/tcp6" && e.kind() == io::ErrorKind::NotFound => continue,
            Err(_) => return Err(Outcome::Unverified),
        };
        for row in BufReader::new(file).lines().skip(1) {
            let row = row.map_err(|_| Outcome::Unverified)?;
            let mut fields = row.split_ascii_whitespace();
            let Some((address, "0EBD")) = fields.nth(1).and_then(|local| local.split_once(':')) else { continue };
            if fields.nth(1) != Some("0A") || !addresses.iter().any(|a| a == address) {
                continue;
            }
            let owner = fields.nth(3).and_then(|s| s.parse::<u32>().ok());
            let inode = fields.nth(1).and_then(|s| s.parse::<u64>().ok()).filter(|&n| n != 0);
            if owner != Some(uid) {
                return Err(Outcome::Unverified);
            }
            wanted.insert(format!("socket:[{}]", inode.ok_or(Outcome::Unverified)?).into());
        }
    }
    if wanted.is_empty() { Err(Outcome::Offline) } else { Ok(wanted) }
}

#[derive(PartialEq)]
struct Identity {
    sockets: Sockets,
    pids: BTreeSet<u32>,
    exe: PathBuf,
    binary: (u64, u64),
    archive: Option<(u64, u64)>,
}

struct Listener {
    identity: Identity,
    binary: File,
}

fn listener(proc: &Path, stop: &AtomicBool) -> Result<Listener, Outcome> {
    // SAFETY: getuid and geteuid have no preconditions.
    let (uid, effective) = unsafe { (libc::getuid(), libc::geteuid()) };
    if uid != effective {
        return Err(Outcome::Unverified);
    }
    let wanted = sockets(proc, uid)?;
    let mut held = Sockets::new();
    let mut found: Option<Listener> = None;
    for dir in fs::read_dir(proc).map_err(|_| Outcome::Unverified)? {
        let dir = dir.map_err(|_| Outcome::Unverified)?;
        if stop.load(Ordering::Acquire) {
            return Err(Outcome::Error);
        }
        let Ok(pid) = dir.file_name().to_string_lossy().parse::<u32>() else { continue };
        let Ok(fds) = fs::read_dir(dir.path().join("fd")) else { continue };
        let mut owner = false;
        for fd in fds.flatten() {
            if let Ok(link) = fs::read_link(fd.path())
                && wanted.contains(&link)
            {
                held.insert(link);
                owner = true;
            }
        }
        if !owner {
            continue;
        }
        let server = verified_server(&dir.path(), uid).ok_or(Outcome::Unverified)?;
        if let Some(current) = &found
            && (current.identity.binary != server.identity.binary || current.identity.exe != server.identity.exe)
        {
            return Err(Outcome::Unverified);
        }
        found.get_or_insert(server).identity.pids.insert(pid);
    }
    if held != wanted || sockets(proc, uid)? != wanted {
        return Err(Outcome::Unverified);
    }
    let mut server = found.ok_or(Outcome::Unverified)?;
    server.identity.sockets = wanted;
    Ok(server)
}

const ENTRY: &str = "resources/app.asar/apps/server/dist/bin.mjs";

fn same_executable(path: &Path, key: (u64, u64)) -> bool {
    fs::metadata(path).is_ok_and(|m| (m.dev(), m.ino()) == key)
}

fn trusted(info: &fs::Metadata, uid: u32) -> bool {
    (info.uid() == 0 || info.uid() == uid) && info.mode() & 0o022 == 0
}

// Electron resolves the server entry *inside* a regular ASAR file. Its index is
// a Chromium Pickle containing a length-prefixed JSON string. Only read the index.
fn server_archive(path: &Path, uid: u32) -> Option<(u64, u64)> {
    let mut file = OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path).ok()?;
    let info = file.metadata().ok()?;
    if !info.is_file() || !trusted(&info, uid) {
        return None;
    }
    let mut word = || {
        let mut bytes = [0; 4];
        file.read_exact(&mut bytes).ok()?;
        Some(u32::from_le_bytes(bytes) as u64)
    };
    let (prefix, header, payload, len) = (word()?, word()?, word()?, word()?);
    if prefix != 4 || header != payload + 4 || payload != 4 + len.next_multiple_of(4) || len > 16 * 1024 * 1024 {
        return None;
    }
    let mut bytes = vec![0; len as usize];
    file.read_exact(&mut bytes).ok()?;
    let index: Value = serde_json::from_slice(&bytes).ok()?;
    let entry = index.pointer("/files/apps/files/server/files/dist/files/bin.mjs")?;
    let size = entry["size"].as_u64()?;
    let start = entry["offset"].as_str()?.parse::<u64>().ok()?;
    if size == 0 || start.checked_add(size)?.checked_add(8 + header)? > info.len() {
        return None;
    }
    Some((info.dev(), info.ino()))
}

fn verified_server(process: &Path, uid: u32) -> Option<Listener> {
    if fs::metadata(process).ok()?.uid() != uid {
        return None;
    }
    let link = process.join("exe");
    let exe = fs::read_link(&link).ok()?;
    if !exe.is_absolute() {
        return None;
    }
    let binary = File::open(&link).ok()?;
    let info = binary.metadata().ok()?;
    let key = (info.dev(), info.ino());
    if !info.is_file()
        || info.mode() & 0o111 == 0
        || info.mode() & 0o6000 != 0
        || !trusted(&info, uid)
        || !same_executable(&exe, key)
    {
        return None;
    }
    let root = exe.parent()?;
    let archive = match exe.file_name()?.to_str()? {
        // A standalone CLI must come from a protected system installation.
        "t3" if matches!(exe.to_str()?, "/usr/bin/t3" | "/usr/local/bin/t3")
            && info.uid() == 0
            && root.ancestors().all(|p| fs::metadata(p).is_ok_and(|m| trusted(&m, 0))) =>
        {
            None
        }
        "t3code" => {
            let resources = root.join("resources");
            for dir in [root, &resources] {
                let metadata = fs::symlink_metadata(dir).ok()?;
                if !metadata.is_dir() || !trusted(&metadata, uid) {
                    return None;
                }
            }
            Some(server_archive(&resources.join("app.asar"), uid)?)
        }
        _ => return None,
    };
    let identity = Identity { sockets: Sockets::new(), pids: BTreeSet::new(), exe, binary: key, archive };
    Some(Listener { identity, binary })
}

impl Listener {
    fn recheck(&self, proc: &Path, stop: &AtomicBool) -> Result<(), Outcome> {
        match listener(proc, stop) {
            Ok(other) if other.identity == self.identity => Ok(()),
            _ => Err(Outcome::Unverified),
        }
    }

    fn command(&self) -> Result<Command, Outcome> {
        let home = env::home_dir().filter(|h| h.is_absolute()).ok_or(Outcome::MintFailed)?;
        // Pin the actual listening executable across exec, even on a mount change.
        let mut cmd = Command::new(format!("/proc/self/fd/{}", self.binary.as_raw_fd()));
        cmd.arg0(&self.identity.exe).current_dir(&home).env_clear().env("HOME", home);
        for key in [
            "USER",
            "LOGNAME",
            "PATH",
            "LANG",
            "LC_ALL",
            "TMPDIR",
            "XDG_CONFIG_HOME",
            "XDG_DATA_HOME",
            "XDG_STATE_HOME",
            "XDG_CACHE_HOME",
            "XDG_RUNTIME_DIR",
            "T3CODE_HOME",
        ] {
            if let Some(value) = env::var_os(key).filter(|s| !s.is_empty()) {
                cmd.env(key, value);
            }
        }
        if self.identity.archive.is_some() {
            cmd.env("ELECTRON_RUN_AS_NODE", "1")
                .arg(self.identity.exe.parent().ok_or(Outcome::Unverified)?.join(ENTRY));
        }
        cmd.args(["auth", "pairing", "create", "--json", "--ttl", "2m", "--label", "Superlab"]);
        Ok(cmd)
    }
}

fn run_cli(mut cmd: Command, stop: &AtomicBool, timeout: Duration) -> Option<PairUrl> {
    let deadline = Instant::now() + timeout;
    // Nonblocking reads bound both output and runtime, even if a descendant
    // inherits stdout and holds it open after the CLI has exited.
    let (mut reader, writer) = UnixStream::pair().ok()?;
    reader.set_nonblocking(true).ok()?;
    cmd.stdin(Stdio::null()).stdout(OwnedFd::from(writer)).stderr(Stdio::null());
    if stop.load(Ordering::Acquire) {
        return None;
    }
    let mut child = cmd.spawn().ok()?;
    drop(cmd);
    let mut output = Vec::new();
    let mut chunk = [0; 4096];
    while !stop.load(Ordering::Acquire) && Instant::now() < deadline {
        match reader.read(&mut chunk) {
            Ok(0) => match child.try_wait() {
                Ok(Some(status)) => return if status.success() { pairing_url(&output) } else { None },
                Ok(None) => (),
                Err(_) => break,
            },
            Ok(n) if output.len() + n <= MAX_OUTPUT => {
                output.extend_from_slice(&chunk[..n]);
                continue;
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => (),
            _ => break,
        }
        thread::sleep(Duration::from_millis(20));
    }
    let _ = child.kill();
    let _ = child.wait();
    None
}

fn pairing_url(output: &[u8]) -> Option<PairUrl> {
    let start = if output.starts_with(b"{") { 0 } else { output.windows(2).rposition(|line| line == b"\n{")? + 1 };
    let value: Value = serde_json::from_slice(&output[start..]).ok()?;
    let token = value["credential"].as_str()?;
    if !(8..=256).contains(&token.len()) || !token.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return None;
    }
    Some(PairUrl(format!("{LOCAL_T3_ORIGIN}/pair#token={token}")))
}

#[cfg(test)]
#[path = "local_t3/tests.rs"]
mod tests;
