//! Push-to-talk dictation: record the default microphone into memory, then transcribe it.

use std::{
    io::Read,
    process::{Child, ChildStdout, Command, Stdio},
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant, SystemTime},
};
use ureq::Agent;

const RATE: u32 = 16_000;
/// Five minutes of 16-bit mono audio. A longer hold is transcribed up to here.
const LIMIT: usize = RATE as usize * 2 * 300;
/// A hold shorter than a quarter second is a slip, not speech.
const SHORTEST: usize = RATE as usize / 2;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Failure {
    Recorder,
    Microphone,
    Unreachable,
    Rejected,
    Silence,
    Moved,
    /// Too short to be speech. Nothing to say about it.
    Slip,
}

impl Failure {
    pub fn message(self) -> Option<&'static str> {
        Some(match self {
            Self::Recorder => "Dictation needs pw-record",
            Self::Microphone => "Microphone unavailable",
            Self::Unreachable => "Transcription service unreachable",
            Self::Rejected => "Transcription failed",
            Self::Silence => "No speech recognized",
            Self::Moved => "Dictation discarded after focus moved",
            Self::Slip => return None,
        })
    }
}

/// The transcription transport. Today an OpenAI-compatible endpoint; later the hub.
pub trait Transcriber: Send {
    fn transcribe(&self, wav: &[u8]) -> Result<String, Failure>;
}

/// An HTTPS URL, or HTTP on loopback, so audio never crosses a network in the clear.
pub fn endpoint(raw: &str) -> Option<String> {
    let url = url::Url::parse(raw.trim()).ok()?;
    crate::hub::origin(&url.origin().ascii_serialization())?;
    (url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
        && url.path() != "/")
        .then(|| url.to_string())
}

/// A transcript is a few kilobytes even for the longest hold.
const REPLY: u64 = 64 << 10;

pub struct Endpoint {
    url: String,
    agent: Agent,
}

impl Endpoint {
    pub fn new(raw: &str) -> Option<Self> {
        Self::within(raw, Duration::from_secs(60))
    }

    fn within(raw: &str, time: Duration) -> Option<Self> {
        let agent = Agent::config_builder()
            .proxy(None)
            .max_redirects(0)
            .http_status_as_error(false)
            .timeout_connect(Some(Duration::from_secs(5).min(time)))
            .timeout_global(Some(time))
            .build()
            .into();
        Some(Self { url: endpoint(raw)?, agent })
    }
}

/// Unicode format characters (category Cf): bidi controls, joiners, invisible operators, tags.
fn format(c: char) -> bool {
    matches!(c as u32,
        0xAD | 0x600..=0x605 | 0x61C | 0x6DD | 0x70F | 0x890..=0x891 | 0x8E2 | 0x180E | 0x200B..=0x200F
        | 0x202A..=0x202E | 0x2060..=0x2064 | 0x2066..=0x206F | 0xFEFF | 0xFFF9..=0xFFFB | 0x110BD | 0x110CD
        | 0x13430..=0x1343F | 0x1BCA0..=0x1BCA3 | 0x1D173..=0x1D17A | 0xE0001 | 0xE0020..=0xE007F)
}

/// Text a field may receive: no control characters except newline and tab, no format characters.
pub(crate) fn clean(text: &str) -> String {
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    text.chars()
        .filter(|&c| !(format(c) || c.is_control() && !matches!(c, '\n' | '\t')))
        .collect::<String>()
        .trim()
        .into()
}

/// Dictation continues the text before the caret: a space after a word, none at the start of a
/// field, after whitespace, or after an opening bracket or quote.
pub(crate) fn spaced(before: Option<char>, text: String) -> String {
    match before {
        Some(c) if !c.is_whitespace() && !"([{<\"'`«‹„‚“‘".contains(c) => format!(" {text}"),
        _ => text,
    }
}

/// For a field of one line.
pub(crate) fn one_line(text: &str) -> String {
    text.replace(['\n', '\t'], " ")
}

fn boundary(audio: &[u8]) -> String {
    static COUNT: AtomicU64 = AtomicU64::new(0);
    loop {
        let nanos = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_nanos();
        let mark = format!("superlab-{nanos:x}-{:x}", COUNT.fetch_add(1, Ordering::Relaxed));
        if !audio.windows(mark.len()).any(|w| w == mark.as_bytes()) {
            return mark;
        }
    }
}

/// The multipart body of an OpenAI `audio/transcriptions` request.
pub(crate) fn form(wav: &[u8]) -> (String, Vec<u8>) {
    let mark = boundary(wav);
    let mut body = Vec::with_capacity(wav.len() + 512);
    for (name, value) in [("model", "whisper-1"), ("response_format", "json")] {
        body.extend(format!("--{mark}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n").bytes());
    }
    body.extend(
        format!(
            "--{mark}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"dictation.wav\"\r\nContent-Type: audio/wav\r\n\r\n"
        )
        .bytes(),
    );
    body.extend_from_slice(wav);
    body.extend(format!("\r\n--{mark}--\r\n").bytes());
    (format!("multipart/form-data; boundary={mark}"), body)
}

impl Transcriber for Endpoint {
    fn transcribe(&self, wav: &[u8]) -> Result<String, Failure> {
        let (kind, body) = form(wav);
        let mut response = self
            .agent
            .post(&self.url)
            .header("Content-Type", kind)
            .header("Accept", "application/json")
            .send(&body[..])
            .map_err(|_| Failure::Unreachable)?;
        if !response.status().is_success() {
            return Err(Failure::Rejected);
        }
        let bytes = response.body_mut().with_config().limit(REPLY).read_to_vec().map_err(|e| match e {
            ureq::Error::Timeout(_) => Failure::Unreachable,
            _ => Failure::Rejected,
        })?;
        let body = std::str::from_utf8(&bytes).map_err(|_| Failure::Rejected)?;
        let reply: serde_json::Value = serde_json::from_str(body).map_err(|_| Failure::Rejected)?;
        let text = clean(reply["text"].as_str().ok_or(Failure::Rejected)?);
        if text.is_empty() { Err(Failure::Silence) } else { Ok(text) }
    }
}

pub struct Recorder {
    program: String,
    args: Vec<String>,
    /// The longest hold, by the clock. A recorder that stalls is stopped here too.
    limit: Duration,
}

impl Default for Recorder {
    /// PipeWire's own recorder writes 16 kHz mono PCM to stdout and never touches the disk.
    fn default() -> Self {
        let args = ["--rate", "16000", "--channels", "1", "--format", "s16", "-"];
        Self { program: "pw-record".into(), args: args.map(String::from).to_vec(), limit: Duration::from_secs(300) }
    }
}

pub struct Recording {
    child: Child,
    audio: mpsc::Receiver<Vec<u8>>,
    started: Instant,
    deadline: Instant,
    /// EOF may reach the capture thread before the child becomes waitable.
    early_audio: Option<Vec<u8>>,
    failed: bool,
}

fn capture(mut stdout: ChildStdout) -> Vec<u8> {
    let mut audio = Vec::new();
    let mut chunk = [0; 8192];
    while audio.len() < LIMIT {
        let room = chunk.len().min(LIMIT - audio.len());
        match stdout.read(&mut chunk[..room]) {
            Ok(0) | Err(_) => break,
            Ok(n) => audio.extend_from_slice(&chunk[..n]),
        }
    }
    audio
}

impl Recorder {
    #[cfg(test)]
    pub fn new(program: &str, args: &[&str]) -> Self {
        Self { program: program.into(), args: args.iter().map(|&a| a.into()).collect(), ..Self::default() }
    }

    #[cfg(test)]
    pub fn limit(mut self, limit: Duration) -> Self {
        self.limit = limit;
        self
    }

    /// `ended` runs once the recorder stops writing: after `stop`, at the length limit, or on its own failure.
    pub fn start(&self, ended: impl FnOnce() + Send + 'static) -> Result<Recording, Failure> {
        use std::os::unix::process::CommandExt;
        // SAFETY: getpid has no preconditions.
        let parent = unsafe { libc::getpid() };
        let mut command = Command::new(&self.program);
        command.args(&self.args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).process_group(0);
        // SAFETY: only async-signal-safe calls between fork and exec. The recorder dies with the app,
        // even when the app is killed, and never outlives a parent that died before this ran.
        unsafe {
            command.pre_exec(move || {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 || libc::getppid() != parent {
                    libc::_exit(1);
                }
                Ok(())
            });
        }
        let mut child = command.spawn().map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound { Failure::Recorder } else { Failure::Microphone }
        })?;
        let stdout = child.stdout.take().ok_or(Failure::Microphone)?;
        let (tx, audio) = mpsc::channel();
        thread::spawn(move || {
            let _ = tx.send(capture(stdout));
            ended();
        });
        let started = Instant::now();
        Ok(Recording { child, audio, started, deadline: started + self.limit, early_audio: None, failed: false })
    }
}

impl Recording {
    /// When the recording must end, held or not.
    pub fn deadline(&self) -> Instant {
        self.deadline
    }

    fn signal(&self, signal: libc::c_int) {
        // SAFETY: the recorder leads its own process group, which still exists until it is reaped.
        unsafe { libc::kill(-(self.child.id() as libc::pid_t), signal) };
    }

    /// Asks the recorder to finish. Never waits, so the window keeps drawing.
    pub fn interrupt(&mut self) {
        self.early_audio = self.audio.try_recv().ok();
        let exited = self.child.try_wait().ok().flatten().is_some();
        self.failed = exited || self.early_audio.is_some();
        if !exited {
            self.signal(libc::SIGINT);
        }
    }

    /// The recording as a WAV file, or None when it was too short to hold speech. Waits up to
    /// half a second for the recorder after `interrupt`, so call it off the UI thread.
    pub fn finish(mut self) -> Result<Option<Vec<u8>>, Failure> {
        let until = Instant::now() + Duration::from_millis(500);
        while self.child.try_wait().ok().flatten().is_none() && Instant::now() < until {
            thread::sleep(Duration::from_millis(5));
        }
        self.signal(libc::SIGKILL);
        let audio = match self.early_audio.take() {
            Some(audio) => audio,
            None => self.audio.recv_timeout(Duration::from_secs(1)).map_err(|_| Failure::Microphone)?,
        };
        // A recorder that ended early, wrote garbage, or heard nothing for a second has no microphone.
        let pcm = pcm(&audio).filter(|pcm| !pcm.is_empty() || self.started.elapsed() < Duration::from_secs(1));
        match pcm {
            Some(pcm) if !self.failed || audio.len() >= LIMIT => Ok((pcm.len() >= SHORTEST).then(|| wav(pcm))),
            _ => Err(Failure::Microphone),
        }
    }

    #[cfg(test)]
    pub fn stop(mut self) -> Result<Option<Vec<u8>>, Failure> {
        self.interrupt();
        self.finish()
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        self.signal(libc::SIGKILL);
        let _ = self.child.wait();
    }
}

/// Recorders write raw PCM, or a WAV whose header could not be finished on a pipe.
fn pcm(audio: &[u8]) -> Option<&[u8]> {
    let pcm = if audio.starts_with(b"RIFF") && audio.get(8..12) == Some(b"WAVE") {
        let mut at = 12;
        loop {
            let id = audio.get(at..at + 4)?;
            let size = u32::from_le_bytes(audio.get(at + 4..at + 8)?.try_into().ok()?) as usize;
            if id == b"data" {
                break &audio[at + 8..];
            }
            at = at.checked_add(8 + size + size % 2)?;
        }
    } else {
        audio
    };
    Some(&pcm[..pcm.len() & !1])
}

fn wav(pcm: &[u8]) -> Vec<u8> {
    let size = pcm.len() as u32;
    let mut out = Vec::with_capacity(44 + pcm.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + size).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&RATE.to_le_bytes());
    out.extend_from_slice(&(RATE * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&size.to_le_bytes());
    out.extend_from_slice(pcm);
    out
}

#[cfg(test)]
pub(crate) mod tests;
