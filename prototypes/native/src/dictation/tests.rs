use super::*;
use std::{
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    sync::mpsc,
};

/// One second of speech-shaped PCM from a recorder that then waits to be stopped.
pub(crate) const SPEECH: &str = "head -c 32000 /dev/zero | tr '\\0' '\\1'; exec sleep 30";

pub(crate) struct Fake {
    pub url: String,
    pub requests: mpsc::Receiver<(String, Vec<u8>)>,
}

/// An OpenAI-shaped transcription endpoint on loopback that answers each request in turn.
pub(crate) fn serve(replies: Vec<(u16, &'static str)>) -> Fake {
    serve_raw(
        replies.into_iter().map(|(status, body)| (status, body.as_bytes().to_vec(), "", Duration::ZERO)).collect(),
    )
}

/// Each reply with its status, raw body, extra header lines and a delay before answering.
fn serve_raw(replies: Vec<(u16, Vec<u8>, &'static str, Duration)>) -> Fake {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1/audio/transcriptions", listener.local_addr().unwrap());
    let (tx, requests) = mpsc::channel();
    thread::spawn(move || {
        for (status, body, extra, delay) in replies {
            let Ok((stream, _)) = listener.accept() else { return };
            let mut reader = BufReader::new(stream);
            let mut head = String::new();
            while reader.read_line(&mut head).is_ok_and(|n| n > 2) {}
            let length = head
                .lines()
                .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().to_owned()))
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
            let mut payload = vec![0; length];
            reader.read_exact(&mut payload).unwrap();
            let _ = tx.send((head, payload));
            thread::sleep(delay);
            let kind = if body.starts_with(b"{") { "application/json" } else { "text/plain" };
            let head = format!(
                "HTTP/1.1 {status} X\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n{extra}Connection: close\r\n\r\n",
                body.len()
            );
            let _ = reader.get_mut().write_all(&[head.as_bytes(), &body].concat());
        }
    });
    Fake { url, requests }
}

fn watch() -> (impl FnOnce() + Send + 'static, mpsc::Receiver<()>) {
    let (tx, rx) = mpsc::channel();
    (
        move || {
            let _ = tx.send(());
        },
        rx,
    )
}

fn sh(script: &str) -> Recorder {
    Recorder::new("sh", &["-c", script])
}

fn alive(pid: u32) -> bool {
    // SAFETY: signal 0 only checks that the process exists.
    unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
}

#[test]
fn a_held_recording_stops_into_one_wav_and_a_cancel_kills_the_recorder() {
    let (done, ended) = watch();
    let recording = sh(SPEECH).start(done).unwrap();
    thread::sleep(Duration::from_millis(300));
    assert!(ended.try_recv().is_err(), "the recorder ended before it was stopped");
    let wav = recording.stop().unwrap().unwrap();
    ended.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(wav.len(), 44 + 32000);
    assert_eq!(&wav[..4], b"RIFF");
    assert_eq!(&wav[8..16], b"WAVEfmt ");
    assert_eq!(u16::from_le_bytes([wav[22], wav[23]]), 1, "mono");
    assert_eq!(u32::from_le_bytes(wav[24..28].try_into().unwrap()), 16_000);
    assert_eq!(u16::from_le_bytes([wav[34], wav[35]]), 16, "16-bit");
    assert_eq!(&wav[36..40], b"data");
    assert_eq!(u32::from_le_bytes(wav[40..44].try_into().unwrap()), 32000);
    assert!(wav[44..].iter().all(|&b| b == 1));

    let (done, ended) = watch();
    let recording = sh(SPEECH).start(done).unwrap();
    let pid = recording.child.id();
    assert!(alive(pid));
    drop(recording);
    assert!(!alive(pid), "a cancelled recorder kept running");
    ended.recv_timeout(Duration::from_secs(2)).unwrap();

    // A slip of the key sends nothing.
    let recording = sh("head -c 3000 /dev/zero; exec sleep 30").start(|| {}).unwrap();
    thread::sleep(Duration::from_millis(200));
    assert_eq!(recording.stop(), Ok(None));
}

#[test]
fn a_missing_busy_or_silent_microphone_fails_without_audio() {
    let missing = Recorder::new("/nonexistent/pw-record", &[]).start(|| {});
    assert_eq!(missing.err(), Some(Failure::Recorder));
    assert_eq!(Recorder::new("superlab-missing-recorder", &[]).start(|| {}).err(), Some(Failure::Recorder));

    for script in ["echo 'device busy' >&2; exit 1", "head -c 32000 /dev/zero; exit 1"] {
        let (done, ended) = watch();
        let recording = sh(script).start(done).unwrap();
        ended.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(recording.stop(), Err(Failure::Microphone), "{script}");
    }

    // Reproduce the interval between EOF and process exit without a scheduler race.
    let (done, ended) = watch();
    let mut recording = sh("exec 1>&-; exec sleep 30").start(done).unwrap();
    ended.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(recording.child.try_wait().unwrap().is_none());
    assert_eq!(recording.stop(), Err(Failure::Microphone));

    // PipeWire with no source linked: the recorder runs but never writes.
    let mut recording = sh("exec sleep 30").start(|| {}).unwrap();
    recording.started -= Duration::from_secs(2);
    assert_eq!(recording.stop(), Err(Failure::Microphone));

    // A recorder that writes past the limit is cut off there and still transcribed.
    let (done, ended) = watch();
    let recording = sh("exec cat /dev/zero").start(done).unwrap();
    ended.recv_timeout(Duration::from_secs(10)).unwrap();
    let wav = recording.stop().unwrap().unwrap();
    assert_eq!(wav.len(), LIMIT + 44, "the recording overshot its cap");
    assert_eq!(u32::from_le_bytes(wav[40..44].try_into().unwrap()) as usize, LIMIT);
}

#[test]
fn a_stalled_recorder_has_a_deadline_and_dies_with_its_children() {
    let recording = sh("exec sleep 30").limit(Duration::from_millis(300)).start(|| {}).unwrap();
    let left = recording.deadline().saturating_duration_since(Instant::now());
    assert!(left <= Duration::from_millis(300) && left > Duration::ZERO);
    // A recorder that forks still goes away entirely, so its pipe closes and nothing waits on it.
    let (done, ended) = watch();
    // The background child does not hold the pipe, so only the group check sees it if it survives.
    let file = std::env::temp_dir().join(format!("superlab-forked-{}", std::process::id()));
    let _ = std::fs::remove_file(&file);
    let script = "sleep 30 >/dev/null & echo $! > \"$0\"; sleep 30; wait";
    let mut recording = Recorder::new("sh", &["-c", script, file.to_str().unwrap()]).start(done).unwrap();
    let group = recording.child.id();
    let started = Instant::now();
    while std::fs::read_to_string(&file).ok().and_then(|s| s.trim().parse::<u32>().ok()).is_none() {
        assert!(started.elapsed() < Duration::from_secs(10), "the recorder never forked");
        thread::sleep(Duration::from_millis(5));
    }
    std::fs::remove_file(&file).unwrap();
    let started = Instant::now();
    recording.interrupt();
    assert!(started.elapsed() < Duration::from_millis(50), "asking the recorder to stop waited");
    // The shell ignores SIGINT for its background child, so only the kill ends this one.
    assert_eq!(recording.finish(), Ok(None));
    ended.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(running(group), Vec::<u32>::new(), "a recorder child survived");
}

/// Members of a process group that still run. A killed child stays a zombie until init reaps it,
/// which the app cannot do or wait for, so zombies and processes already exiting do not count.
fn running(group: u32) -> Vec<u32> {
    const PF_EXITING: u64 = 0x4;
    let mut running = Vec::new();
    for entry in std::fs::read_dir("/proc").unwrap().flatten() {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else { continue };
        let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else { continue };
        // Fields after the command name: state, ppid, pgrp, session, tty, tpgid, flags.
        let fields: Vec<&str> = stat[stat.rfind(')').unwrap() + 2..].split(' ').collect();
        let flags: u64 = fields[6].parse().unwrap();
        if fields[2] == group.to_string() && !matches!(fields[0], "Z" | "X") && flags & PF_EXITING == 0 {
            running.push(pid);
        }
    }
    running
}

const ORPHAN: &str = "SUPERLAB_DICTATION_ORPHAN";

/// In a child copy of the test binary: start a recorder that never writes, note its pid, and wait to be killed.
#[test]
fn orphan_helper() {
    let Some(file) = std::env::var_os(ORPHAN) else { return };
    let _recording =
        Recorder::new("sh", &["-c", "echo $$ > \"$0\"; exec sleep 60", file.to_str().unwrap()]).start(|| {}).unwrap();
    thread::sleep(Duration::from_secs(60));
}

#[test]
fn the_recorder_dies_with_the_app_even_when_the_app_is_killed() {
    for round in 0..5 {
        let file = std::env::temp_dir().join(format!("superlab-orphan-{}-{round}", std::process::id()));
        let _ = std::fs::remove_file(&file);
        let mut app = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "dictation::tests::orphan_helper", "--nocapture", "--test-threads=1"])
            .env(ORPHAN, &file)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let started = Instant::now();
        let pid = loop {
            if let Some(pid) = std::fs::read_to_string(&file).ok().and_then(|s| s.trim().parse::<u32>().ok()) {
                break pid;
            }
            assert!(started.elapsed() < Duration::from_secs(10), "the helper never started its recorder");
            thread::sleep(Duration::from_millis(10));
        };
        assert!(alive(pid));
        app.kill().unwrap();
        app.wait().unwrap();
        let killed = Instant::now();
        while alive(pid) && killed.elapsed() < Duration::from_secs(2) {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(!alive(pid), "round {round}: the recorder outlived the app by 2 s");
        let _ = std::fs::remove_file(&file);
    }
}

#[test]
fn transcripts_lose_control_and_format_characters() {
    let dirty = "\u{202E}ask\u{200B} not\u{0007}\r\nwhat\tyour\u{FEFF} \u{2066}country\u{2069}\u{E0041}\u{1B}[31m ";
    assert_eq!(clean(dirty), "ask not\nwhat\tyour country[31m");
    assert_eq!(one_line(&clean(dirty)), "ask not what your country[31m");
    assert_eq!(clean("Привіт, світе 👋🏽"), "Привіт, світе 👋🏽");
}

#[test]
fn oversized_slow_broken_and_redirected_replies_are_refused() {
    let audio = wav(&[1; 32000]);
    let huge = format!(r#"{{"text":"{}"}}"#, "a".repeat(80 << 10)).into_bytes();
    let fake = serve_raw(vec![
        (200, huge, "", Duration::ZERO),
        (200, b"{\"text\":\"ask \xff\xfe not\"}".to_vec(), "", Duration::ZERO),
        (302, Vec::new(), "Location: /v1/audio/elsewhere\r\n", Duration::ZERO),
        (200, br#"{"text":"late"}"#.to_vec(), "", Duration::from_secs(3)),
    ]);
    let endpoint = Endpoint::new(&fake.url).unwrap();
    assert_eq!(endpoint.transcribe(&audio), Err(Failure::Rejected), "oversized");
    assert_eq!(endpoint.transcribe(&audio), Err(Failure::Rejected), "not UTF-8");
    assert_eq!(endpoint.transcribe(&audio), Err(Failure::Rejected), "redirect");
    let slow = Endpoint::within(&fake.url, Duration::from_secs(1)).unwrap();
    let started = Instant::now();
    assert_eq!(slow.transcribe(&audio), Err(Failure::Unreachable), "slow");
    assert!(started.elapsed() < Duration::from_secs(2));
    let paths: Vec<_> = fake.requests.try_iter().map(|(head, _)| head.lines().next().unwrap().to_owned()).collect();
    assert_eq!(paths, ["POST /v1/audio/transcriptions HTTP/1.1"; 4], "a redirect was followed");
}

#[test]
fn raw_and_unfinished_wav_streams_become_one_valid_wav() {
    assert_eq!(pcm(&[1, 2, 3]), Some(&[1, 2][..]));
    let mut stream = b"RIFF\xff\xff\xff\xffWAVEfmt \x10\0\0\0".to_vec();
    stream.extend([0; 16]);
    stream.extend(b"LIST\x03\0\0\0abc\0");
    stream.extend(b"data\xff\xff\xff\xff");
    stream.extend([7, 8, 9, 10, 11]);
    assert_eq!(pcm(&stream), Some(&[7, 8, 9, 10][..]));
    assert_eq!(pcm(b"RIFF\0\0\0\0WAVEjunk\xff\xff\xff\x7f"), None);
    assert_eq!(wav(&[7, 8]).len(), 46);
}

#[test]
fn only_https_or_loopback_http_endpoints_are_used() {
    for good in [
        "http://127.0.0.1:8765/v1/audio/transcriptions",
        "https://stt.example/v1/audio/transcriptions",
        "http://[::1]:1/x",
    ] {
        assert_eq!(endpoint(good).as_deref(), Some(good));
    }
    for bad in [
        "",
        "http://192.168.1.10:8090/v1/audio/transcriptions",
        "http://localhost.example/v1/audio/transcriptions",
        "https://user:pw@stt.example/v1/audio/transcriptions",
        "https://stt.example/v1/audio/transcriptions?key=1",
        "https://stt.example/",
        "ftp://stt.example/x",
        "127.0.0.1:8765/v1/audio/transcriptions",
    ] {
        assert_eq!(endpoint(bad), None, "{bad}");
    }
}

#[test]
fn a_transcription_is_one_openai_multipart_request() {
    let fake = serve(vec![(200, r#"{"text":"  And so, my fellow Americans.\n"}"#)]);
    let audio = wav(&[1; 32000]);
    let text = Endpoint::new(&fake.url).unwrap().transcribe(&audio).unwrap();
    assert_eq!(text, "And so, my fellow Americans.");
    let (head, body) = fake.requests.recv_timeout(Duration::from_secs(2)).unwrap();
    let head = head.to_ascii_lowercase();
    assert!(head.starts_with("post /v1/audio/transcriptions http/1.1\r\n"), "{head}");
    assert!(!head.contains("authorization") && !head.contains("cookie"), "{head}");
    let mark = head.split("content-type: multipart/form-data; boundary=").nth(1).unwrap().lines().next().unwrap();
    let parts: Vec<&[u8]> = split(&body, format!("--{mark}").as_bytes());
    assert_eq!(parts.len(), 5, "preamble, three parts and the closing marker");
    assert!(parts[0].is_empty() && parts[4] == b"--\r\n");
    let field = |part: &[u8]| String::from_utf8_lossy(part).into_owned();
    assert_eq!(field(parts[1]), "\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nwhisper-1\r\n");
    assert_eq!(field(parts[2]), "\r\nContent-Disposition: form-data; name=\"response_format\"\r\n\r\njson\r\n");
    let file = b"\r\nContent-Disposition: form-data; name=\"file\"; filename=\"dictation.wav\"\r\nContent-Type: audio/wav\r\n\r\n";
    assert!(parts[3].starts_with(file));
    assert_eq!(&parts[3][file.len()..], [&audio[..], b"\r\n"].concat());
}

fn split<'a>(body: &'a [u8], mark: &[u8]) -> Vec<&'a [u8]> {
    let mut parts = vec![];
    let mut rest = body;
    while let Some(i) = rest.windows(mark.len()).position(|w| w == mark) {
        parts.push(&rest[..i]);
        rest = &rest[i + mark.len()..];
    }
    parts.push(rest);
    parts
}

#[test]
fn endpoint_failures_become_one_short_reason() {
    let fake = serve(vec![
        (500, r#"{"error":"busy"}"#),
        (200, r#"{"text":"   "}"#),
        (200, "And so"),
        (302, ""),
        (200, r#"{"segments":[]}"#),
    ]);
    let endpoint = Endpoint::new(&fake.url).unwrap();
    let audio = wav(&[1; 32000]);
    for expected in [Failure::Rejected, Failure::Silence, Failure::Rejected, Failure::Rejected, Failure::Rejected] {
        assert_eq!(endpoint.transcribe(&audio), Err(expected));
    }
    let closed = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
    let url = format!("http://{closed}/v1/audio/transcriptions");
    assert_eq!(Endpoint::new(&url).unwrap().transcribe(&audio), Err(Failure::Unreachable));
    assert!(Endpoint::new("http://10.0.0.1/v1/audio/transcriptions").is_none());
}
