use super::*;
use std::{
    os::unix::fs::{PermissionsExt, symlink},
    sync::atomic::AtomicUsize,
};

static NEXT: AtomicUsize = AtomicUsize::new(0);
const FAKE: &str = "SYNTHETIC_CANARY";

struct Fixture(PathBuf);

fn row(address: &str, uid: u32, inode: u64) -> String {
    format!("0: {address}:0EBD 00000000:0000 0A 0:0 00:00000000 00000000 {uid} 0 {inode}\n")
}

fn archive(name: &str) -> Vec<u8> {
    let mut index = json!({"size": 1, "offset": "0"});
    for part in [name, "dist", "server", "apps"] {
        index = json!({"files": {part: index}});
    }
    let text = index.to_string();
    let size = text.len() as u32;
    let padded = size.next_multiple_of(4);
    let mut bytes = [4, padded + 8, padded + 4, size].into_iter().flat_map(u32::to_le_bytes).collect::<Vec<_>>();
    bytes.extend(text.bytes());
    bytes.resize(16 + padded as usize + 1, 0);
    bytes
}

impl Fixture {
    fn new() -> Self {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let root = env::current_dir().unwrap().join(format!("target/local-t3-{}-{id}", std::process::id()));
        fs::create_dir_all(root.parent().unwrap()).unwrap();
        fs::create_dir(&root).unwrap();
        let f = Self(root);
        fs::create_dir_all(f.path("proc/net")).unwrap();
        fs::create_dir_all(f.path("proc/42/fd")).unwrap();
        fs::create_dir_all(f.path(".mount_T3/resources")).unwrap();
        for dir in [".mount_T3", ".mount_T3/resources"] {
            fs::set_permissions(f.path(dir), fs::Permissions::from_mode(0o755)).unwrap();
        }
        // A harmless ELF exercises pinned exec and the nonzero exit path.
        fs::copy("/bin/false", f.path(".mount_T3/t3code")).unwrap();
        fs::write(f.path(".mount_T3/resources/app.asar"), archive("bin.mjs")).unwrap();
        fs::set_permissions(f.path(".mount_T3/resources/app.asar"), fs::Permissions::from_mode(0o644)).unwrap();
        fs::write(f.path("proc/net/tcp"), format!("header\n{}", row("00000000", f.uid(), 123))).unwrap();
        fs::write(f.path("proc/net/tcp6"), "header\n").unwrap();
        symlink(f.path(".mount_T3/t3code"), f.path("proc/42/exe")).unwrap();
        symlink("socket:[123]", f.path("proc/42/fd/3")).unwrap();
        f
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn uid(&self) -> u32 {
        fs::metadata(&self.0).unwrap().uid()
    }

    fn server(&self) -> Result<Listener, Outcome> {
        listener(&self.path("proc"), &AtomicBool::new(false))
    }

    fn local(&self) -> LocalT3 {
        let mut local = LocalT3::new(self.path("local-t3.json"));
        local.proc = self.path("proc");
        local
    }

    fn script(&self, text: &str) -> Command {
        let path = self.path("fake.sh");
        fs::write(&path, text).unwrap();
        let mut cmd = Command::new("/bin/sh");
        cmd.arg(path).env_clear().current_dir(&self.0);
        cmd
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn event(local: &mut LocalT3) -> Event {
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline && local.pending() {
        if let Some(event) = local.poll() {
            return event;
        }
        thread::sleep(Duration::from_millis(2));
    }
    panic!("missing event")
}

fn enter(local: &mut LocalT3, trigger: Trigger) -> u64 {
    local.enter(LOCAL_T3_ORIGIN, trigger);
    let Event::Probe { id } = event(local) else { panic!("missing probe") };
    id
}

#[test]
fn verifies_every_reachable_socket_and_owner() {
    let f = Fixture::new();
    let uid = f.uid();
    let tcp6 = f.path("proc/net/tcp6");
    let mapped = format!(
        "0000000000000000{:08X}{:08X}",
        u32::from_ne_bytes([0, 0, 255, 255]),
        u32::from_ne_bytes([127, 0, 0, 1])
    );
    for addr in [mapped.as_str(), "00000000000000000000000000000000"] {
        fs::write(&tcp6, format!("header\n{}", row(addr, uid + 1, 124))).unwrap();
        assert!(matches!(f.server(), Err(Outcome::Unverified)));
    }
    fs::write(&tcp6, format!("header\n{}", row(&mapped, uid, 124))).unwrap();
    assert!(matches!(f.server(), Err(Outcome::Unverified)));
    symlink("socket:[124]", f.path("proc/42/fd/4")).unwrap();
    assert_eq!(f.server().unwrap().identity.sockets.len(), 2);
    fs::create_dir_all(f.path("proc/51/fd")).unwrap();
    symlink("socket:[123]", f.path("proc/51/fd/4")).unwrap();
    symlink("/bin/false", f.path("proc/51/exe")).unwrap();
    assert!(matches!(f.server(), Err(Outcome::Unverified)));
    fs::write(tcp6, "header\n").unwrap();
    fs::write(f.path("proc/net/tcp"), format!("header\n{}", row("0200007F", uid, 123))).unwrap();
    assert!(matches!(f.server(), Err(Outcome::Offline)));
}

#[test]
fn checks_real_asar_index_and_restricts_electron_command() {
    let f = Fixture::new();
    let server = f.server().unwrap();
    let mut cmd = server.command().unwrap();
    assert!(cmd.get_program().to_str().unwrap().starts_with("/proc/self/fd/"));
    let mut args = cmd.get_args();
    assert_eq!(args.next().unwrap(), f.path(".mount_T3").join(ENTRY));
    assert!(args.eq(["auth", "pairing", "create", "--json", "--ttl", "2m", "--label", "Superlab"]));
    assert!(cmd.get_envs().any(|(k, v)| k == "ELECTRON_RUN_AS_NODE" && v == Some("1".as_ref())));
    assert!(!cmd.get_envs().any(|(k, _)| k == "NODE_OPTIONS" || k == "LD_PRELOAD"));
    assert_eq!(cmd.current_dir(&f.0).env_clear().status().unwrap().code(), Some(1));
    let asar = f.path(".mount_T3/resources/app.asar");
    for invalid in [b"unrelated".to_vec(), archive("other.mjs"), archive("bin.mjs")[..16].to_vec()] {
        fs::write(&asar, invalid).unwrap();
        assert!(matches!(f.server(), Err(Outcome::Unverified)));
    }
    fs::write(&asar, archive("bin.mjs")).unwrap();
    fs::set_permissions(&asar, fs::Permissions::from_mode(0o666)).unwrap();
    assert!(matches!(f.server(), Err(Outcome::Unverified)));
    let fake = f.path("t3");
    fs::copy("/bin/false", &fake).unwrap();
    fs::remove_file(f.path("proc/42/exe")).unwrap();
    symlink(fake, f.path("proc/42/exe")).unwrap();
    assert!(matches!(f.server(), Err(Outcome::Unverified)));
}

#[test]
fn parses_only_successful_bounded_cli_output_and_stops_on_timeout_or_cancel() {
    let f = Fixture::new();
    let stop = AtomicBool::new(false);
    let limit = Duration::from_secs(1);
    let script = format!("printf 'ready\\n{{\"credential\":\"{FAKE}\"}}\\n'");
    let url = run_cli(f.script(&script), &stop, limit).unwrap();
    assert!(url.into_string() == format!("{LOCAL_T3_ORIGIN}/pair#token={FAKE}"));
    for bad in ["short", "with spaces", "redirect&x", &"x".repeat(257)] {
        assert!(pairing_url(json!({"credential":bad}).to_string().as_bytes()).is_none());
    }
    assert!(run_cli(f.script(&format!("{script}; exit 1")), &stop, limit).is_none());
    assert!(run_cli(f.script("printf '%070000d' 1"), &stop, limit).is_none());
    let start = Instant::now();
    assert!(run_cli(f.script("exec /bin/sleep 5"), &stop, Duration::from_millis(80)).is_none());
    assert!(start.elapsed() < limit);
    thread::scope(|scope| {
        let cmd = f.script("exec /bin/sleep 5");
        let start = Instant::now();
        let worker = scope.spawn(|| run_cli(cmd, &stop, MINT_TIMEOUT));
        thread::sleep(Duration::from_millis(40));
        stop.store(true, Ordering::Release);
        assert!(worker.join().unwrap().is_none());
        assert!(start.elapsed() < limit);
    });
}

#[test]
fn an_existing_browser_session_does_not_require_a_trusted_pairing_cli() {
    let f = Fixture::new();
    fs::remove_file(f.path(".mount_T3/resources/app.asar")).unwrap();
    let mut local = f.local();
    remember(&local.record, Some("previous")).unwrap();
    let record = fs::read(&local.record).unwrap();

    let id = enter(&mut local, Trigger::CodeEntry);
    local.probe(id, true, false, "current");
    assert!(matches!(event(&mut local), Event::Finished(Outcome::SignedIn)));
    assert_eq!(fs::read(&local.record).unwrap(), record);

    let id = enter(&mut local, Trigger::CodeEntry);
    local.probe(id, false, true, "current");
    assert!(matches!(event(&mut local), Event::Finished(Outcome::Unverified)));
    assert!(local.attempt.is_none());
    assert_eq!(fs::read(&local.record).unwrap(), record);
}

#[test]
fn session_and_revocation_require_fresh_native_confirmation_once() {
    let f = Fixture::new();
    let mut local = f.local();
    let id = enter(&mut local, Trigger::CodeEntry);
    local.probe(id, true, false, "abc");
    assert!(matches!(event(&mut local), Event::Finished(Outcome::SignedIn)));
    let mut restarted = f.local();
    let id = enter(&mut restarted, Trigger::CodeEntry);
    restarted.probe(id, false, true, "abc");
    restarted.confirm(id, true); // No dialog has been shown yet.
    assert!(matches!(event(&mut restarted),Event::Confirm { id: n } if n==id));
    restarted.confirm(id, false);
    assert!(matches!(event(&mut restarted), Event::Finished(Outcome::Declined)));
    let id = enter(&mut restarted, Trigger::Retry);
    restarted.probe(id, false, true, "abc");
    assert!(matches!(event(&mut restarted), Event::Finished(Outcome::SignedOut)));
    restarted.signed_out();
    let mut after = f.local();
    let id = enter(&mut after, Trigger::CodeEntry);
    after.probe(id, false, true, "different");
    assert!(matches!(event(&mut after), Event::Confirm { .. }));
    after.confirm(id, true);
    assert!(matches!(event(&mut after), Event::Finished(Outcome::MintFailed)));
}

#[test]
fn ignores_nonlocal_origins_and_stale_callbacks() {
    let f = Fixture::new();
    let mut local = f.local();
    for origin in
        ["http://localhost:3773", "http://127.0.0.1:3774", "https://example.org", "http://127.0.0.1:3773/pair"]
    {
        local.enter(origin, Trigger::CodeEntry);
        assert!(!local.pending());
    }
    let stale = enter(&mut local, Trigger::CodeEntry);
    local.enter("https://example.org", Trigger::CodeEntry);
    local.probe(stale, false, true, "abc");
    assert!(!local.pending());
    let id = enter(&mut local, Trigger::CodeEntry);
    local.probe(stale, true, false, "abc");
    assert!(local.poll().is_none() && !local.record.exists());
    local.manual_pair();
    local.probe(id, false, true, "abc");
    assert!(!local.pending());
    let id = enter(&mut local, Trigger::Retry);
    local.probe(id, false, true, "abc");
    assert!(matches!(event(&mut local), Event::Confirm { .. }));
    local.cancel();
    local.confirm(id, true);
    assert!(!local.pending() && !local.record.exists());
}

#[test]
fn rejects_invalid_or_expired_probe_and_listener_replacement() {
    let f = Fixture::new();
    let mut local = f.local();
    let id = enter(&mut local, Trigger::CodeEntry);
    local.probe(id, false, true, "bad id");
    assert!(matches!(event(&mut local), Event::Finished(Outcome::NotT3)));
    let id = enter(&mut local, Trigger::CodeEntry);
    local.probe(id, false, false, "abc");
    assert!(matches!(event(&mut local), Event::Finished(Outcome::Unsupported)));
    let id = enter(&mut local, Trigger::CodeEntry);
    let Phase::Probing(_, start) = &mut local.phase else { unreachable!() };
    *start -= CHECK_TIMEOUT;
    local.probe(id, false, true, "abc");
    assert!(matches!(event(&mut local), Event::Finished(Outcome::SessionTimeout)));
    let id = enter(&mut local, Trigger::CodeEntry);
    fs::rename(f.path("proc/42"), f.path("proc/43")).unwrap();
    local.probe(id, false, true, "abc");
    assert!(matches!(event(&mut local), Event::Finished(Outcome::Unverified)));
    assert!(!local.record.exists());
}

#[test]
fn one_explicit_retry_after_failure() {
    let f = Fixture::new();
    let mut local = f.local();
    for trigger in [Trigger::CodeEntry, Trigger::Retry] {
        let id = enter(&mut local, trigger);
        local.probe(id, false, true, "abc");
        assert!(matches!(event(&mut local), Event::Finished(Outcome::MintFailed)));
        local.enter(LOCAL_T3_ORIGIN, Trigger::CodeEntry);
        assert!(!local.pending());
    }
    local.enter(LOCAL_T3_ORIGIN, Trigger::Retry);
    assert!(!local.pending() && !local.record.exists());
}

fn handoff(local: &mut LocalT3) {
    local.failures += 1;
    local.attempt = Some("abc".into());
    local.phase = Phase::Minting(Work::start(MINT_TIMEOUT, |_| {
        Ok(pairing_url(json!({"credential":FAKE}).to_string().as_bytes()).unwrap())
    }));
    let Event::Pair(url) = event(local) else { panic!("missing handoff") };
    assert!(url.into_string() == format!("{LOCAL_T3_ORIGIN}/pair#token={FAKE}"));
}

#[test]
fn handoff_requires_a_fresh_authenticated_session_in_the_same_environment() {
    let f = Fixture::new();
    let mut local = f.local();
    handoff(&mut local);
    assert!(!local.redeemed(None) && !local.redeemed(Some("other")));
    assert!(!local.record.exists());
    assert!(local.redeemed(Some("abc")));
    assert!(!local.interrupted());
    assert_eq!(fs::metadata(&local.record).unwrap().mode() & 0o777, 0o600);
    let record: Value = serde_json::from_slice(&fs::read(&local.record).unwrap()).unwrap();
    assert!(record == json!({"version":1,"environmentId":"abc"}));
    assert!(!signed_in_before(&local.record, "other"));
    fs::write(&local.record, "broken").unwrap();
    assert!(signed_in_before(&local.record, "other"));
}

#[test]
fn cancellation_and_failed_redemption_require_a_bounded_explicit_retry() {
    let f = Fixture::new();
    for cancel in [true, false] {
        let mut local = f.local();
        if cancel {
            let id = enter(&mut local, Trigger::CodeEntry);
            local.probe(id, false, true, "abc");
            local.cancel();
        } else {
            handoff(&mut local);
        }
        local.enter(LOCAL_T3_ORIGIN, Trigger::CodeEntry);
        assert!(local.interrupted() && local.can_retry() && !local.record.exists());
        let id = enter(&mut local, Trigger::Retry);
        local.probe(id, false, true, "abc");
        assert!(matches!(event(&mut local), Event::Finished(Outcome::MintFailed)));
        assert!(!local.can_retry());
    }
}
