mod paste;
use paste::Content;

use crate::{
    dictation::{self, Endpoint, Recording, Transcriber},
    hub::{Failure, Fleet, Hub},
    settings::Address,
};
use arboard::Clipboard;
use serde_json::Value;
use std::{
    io::{self, IsTerminal, Read},
    path::PathBuf,
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
};

/// Only the shell can mint a selection. Keep the descriptor, never reopen the path.
pub struct SelectedFile {
    file: std::fs::File,
    name: String,
    meta: std::fs::Metadata,
}

impl SelectedFile {
    pub(super) fn open(path: &std::path::Path) -> Result<Arc<Self>, &'static str> {
        use std::os::unix::fs::OpenOptionsExt;
        let error = "Cannot open file";
        let name = path.file_name().and_then(|s| s.to_str()).ok_or(error)?;
        if !path.is_absolute() || name.contains(['/', '\\']) || name.contains(char::is_control) {
            return Err(error);
        }
        let file = std::fs::File::options()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY)
            .open(path)
            .map_err(|_| error)?;
        let meta = file.metadata().map_err(|_| error)?;
        if !meta.is_file() {
            return Err(error);
        }
        Ok(Arc::new(Self { file, name: name.into(), meta }))
    }

    #[cfg(test)]
    pub(crate) fn fixture(name: &str, size: u64) -> Arc<Self> {
        let dir =
            std::env::temp_dir().join(format!("selection-{}-{:?}", std::process::id(), std::thread::current().id()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join(name);
        std::fs::File::create(&path).unwrap().set_len(size).unwrap();
        let selection = Self::open(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
        selection
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn size(&self) -> u64 {
        self.meta.len()
    }
}

impl crate::ui::Upload {
    pub(crate) const CHUNK_BYTES: usize = 1 << 20;

    fn encode(&mut self) -> Option<()> {
        use base64::{Engine, engine::general_purpose::STANDARD};
        use std::os::unix::fs::FileExt;

        let selected = self.file.upgrade()?;
        if !(1..=Self::CHUNK_BYTES).contains(&self.len) || self.offset.checked_add(self.len as u64)? > selected.size() {
            return None;
        }
        let mut bytes = vec![0; self.len];
        selected.file.read_exact_at(&mut bytes, self.offset).ok()?;
        let now = selected.file.metadata().ok()?;
        if now.len() != selected.size() || now.modified().ok()? != selected.meta.modified().ok()? {
            return None;
        }
        self.body.as_object_mut()?.insert("data".into(), Value::String(STANDARD.encode(bytes)));
        Some(())
    }
}

fn download_name(raw: &str) -> String {
    let mut s: String = raw
        .chars()
        .filter(|c| {
            !c.is_control() && !matches!(c, '/' | '\\' | ':' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .collect();
    s.truncate(s.floor_char_boundary(220));
    let s = s.trim_matches(|c: char| c == '.' || c.is_whitespace());
    let stem = s.split('.').next().unwrap_or_default().trim_end().to_ascii_uppercase();
    if s.is_empty()
        || matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
        || ["COM", "LPT"]
            .iter()
            .any(|p| stem.strip_prefix(p).is_some_and(|n| n.chars().count() == 1 && "0123456789¹²³".contains(n)))
    {
        "download".into()
    } else {
        s.into()
    }
}

fn downloads() -> io::Result<PathBuf> {
    let home =
        std::env::var_os("HOME").map(PathBuf::from).filter(|p| p.is_absolute()).ok_or(io::ErrorKind::NotFound)?;
    let xdg = std::process::Command::new("xdg-user-dir")
        .arg("DOWNLOAD")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| PathBuf::from(s.trim_end_matches('\n')))
        .filter(|p| p.is_absolute());
    let dir = xdg
        .or_else(|| {
            let config = std::env::var_os("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .unwrap_or_else(|| home.join(".config"));
            let dirs = std::fs::read_to_string(config.join("user-dirs.dirs")).ok()?;
            let value = dirs.lines().find_map(|s| s.trim().strip_prefix("XDG_DOWNLOAD_DIR=\"")?.strip_suffix('"'))?;
            Some(match value.strip_prefix("$HOME/") {
                Some(path) if !path.starts_with('/') => home.join(path),
                _ => PathBuf::from(value),
            })
        })
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join("Downloads"));
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

const MAX_DOWNLOAD: u64 = 300 << 20;

pub(crate) struct Saving {
    pub(super) request: crate::ui::Download,
    pub(super) bytes: u64,
    temp: Option<(std::fs::File, PathBuf)>,
    anonymous: bool,
    size: Option<u64>,
}

impl Drop for Saving {
    fn drop(&mut self) {
        if !self.anonymous
            && let Some((_, path)) = self.temp.take()
        {
            let _ = std::fs::remove_file(path);
        }
    }
}

impl Saving {
    pub fn new(request: crate::ui::Download) -> Self {
        Self { request, bytes: 0, temp: None, anonymous: false, size: None }
    }

    fn start(&mut self, dir: PathBuf) -> io::Result<()> {
        use std::os::unix::fs::OpenOptionsExt;
        let mut id = [0; 16];
        std::fs::File::open("/dev/urandom")?.read_exact(&mut id)?;
        let path = dir.join(format!(".{:032x}.part", u128::from_ne_bytes(id)));
        // Anonymous partials also disappear on process exit where the filesystem supports them.
        let file = match std::fs::File::options().write(true).mode(0o600).custom_flags(libc::O_TMPFILE).open(dir) {
            Ok(file) => {
                self.anonymous = true;
                file
            }
            Err(_) => std::fs::File::options().write(true).create_new(true).mode(0o600).open(&path)?,
        };
        self.temp = Some((file, path));
        Ok(())
    }

    fn finish(&mut self, ticket: &Weak<()>) -> io::Result<PathBuf> {
        use std::os::unix::ffi::OsStrExt;
        let (file, temp) = self.temp.as_ref().ok_or(io::ErrorKind::InvalidData)?;
        use std::os::{fd::AsRawFd, unix::fs::PermissionsExt};
        file.sync_all()?;
        if file.metadata()?.permissions().mode() & 0o111 != 0 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        if self.anonymous {
            let fd = format!("/proc/self/fd/{}", file.as_raw_fd());
            let src = std::ffi::CString::new(fd)?;
            let dst = std::ffi::CString::new(temp.as_os_str().as_bytes())?;
            // SAFETY: file and both paths stay live until the complete inode has a temporary name.
            if unsafe {
                libc::linkat(libc::AT_FDCWD, src.as_ptr(), libc::AT_FDCWD, dst.as_ptr(), libc::AT_SYMLINK_FOLLOW)
            } != 0
            {
                return Err(io::Error::last_os_error());
            }
            self.anonymous = false;
        }
        let name = download_name(&self.request.name);
        let (stem, suffix) = name.rfind('.').map_or((name.as_str(), ""), |i| name.split_at(i));
        let stem = stem.trim_end();
        let src = std::ffi::CString::new(temp.as_os_str().as_bytes())?;
        for n in 1..=10000 {
            let path = temp.with_file_name(if n == 1 { name.clone() } else { format!("{stem} ({n}){suffix}") });
            let dst = std::ffi::CString::new(path.as_os_str().as_bytes())?;
            if ticket.strong_count() == 0 || self.request.owner.strong_count() == 0 {
                return Err(io::ErrorKind::Interrupted.into());
            }
            // SAFETY: both strings live through the syscall. NOREPLACE arbitrates concurrent saves.
            if unsafe {
                libc::renameat2(libc::AT_FDCWD, src.as_ptr(), libc::AT_FDCWD, dst.as_ptr(), libc::RENAME_NOREPLACE)
            } == 0
            {
                self.temp = None;
                return Ok(path);
            }
            let err = io::Error::last_os_error();
            if err.kind() != io::ErrorKind::AlreadyExists {
                return Err(err);
            }
        }
        Err(io::ErrorKind::AlreadyExists.into())
    }

    // One authenticated range per turn on the network queue. Never follow a URL from the document.
    fn step(
        &mut self,
        ticket: &Weak<()>,
        post: impl FnOnce(&str, Value) -> (u16, Value),
    ) -> Result<Option<PathBuf>, u16> {
        use base64::{Engine, engine::general_purpose::STANDARD};
        use std::io::Write;
        if self.request.owner.strong_count() == 0 || requires_proof(&self.request.path) {
            return Err(0);
        }
        let (status, body) = post(&self.request.path, self.request.body.clone());
        if status != 200 || ticket.strong_count() == 0 || self.request.owner.strong_count() == 0 {
            return Err(if status == 401 { 401 } else { 0 });
        }
        if self.temp.is_none() {
            let route = self.request.path.split('?').next().unwrap_or_default();
            if body["url"] != route || !body["download"].is_string() {
                return Err(0);
            }
            self.request.body = serde_json::json!({"download":body["download"]});
            self.start(downloads().map_err(|_| 0u16)?).map_err(|_| 0u16)?;
            return Ok(None);
        }
        let size = body["size"].as_u64().filter(|s| *s <= MAX_DOWNLOAD).ok_or(0u16)?;
        let data = body["data"].as_str().ok_or(0u16)?;
        if body["offset"] != self.bytes
            || *self.size.get_or_insert(size) != size
            || data.len() > (1usize << 20).div_ceil(3) * 4
        {
            return Err(0);
        }
        let chunk = STANDARD.decode(data).map_err(|_| 0u16)?;
        if (chunk.is_empty() && size != 0) || self.bytes + chunk.len() as u64 > size {
            return Err(0);
        }
        self.temp.as_mut().unwrap().0.write_all(&chunk).map_err(|_| 0u16)?;
        self.bytes += chunk.len() as u64;
        if self.bytes == size {
            return self.finish(ticket).map(Some).map_err(|_| 0);
        }
        Ok(None)
    }
}

// A reply is valid only for the lifetime of the exact screen instance
// that issued it. Reopening the same route creates a new scope.
#[derive(Default)]
pub struct Scope(Arc<()>);

impl Scope {
    fn ticket(&self) -> Weak<()> {
        Arc::downgrade(&self.0)
    }
    pub fn owns(&self, ticket: &Weak<()>) -> bool {
        ticket.ptr_eq(&self.ticket())
    }
}

pub enum Job {
    Check(Arc<Address>),
    Resume(String),
    Login(String, String),
    Stdin(String),
    Logout,
    Cleanup(String, Value, mpsc::Sender<()>),
    Fleet(u32),
    Request(&'static str, String, Value),
    Retry(String, Value),
    Upload(crate::ui::Upload),
    Download(Box<Saving>),
    Paste(u64),
    PromptPaste(u64),
    GuestPaste(u64),
    Copy(String),
    CopyData(Vec<crate::ui::ClipboardData>),
    /// A stopping recording for the transcription URL. Neither audio nor text is ever logged.
    Transcribe(String, Recording),
}

pub enum Reply {
    Checked(Arc<Address>, Result<(), &'static str>),
    SignedIn(Result<Option<crate::hub::Binding>, Failure>),
    Fleet(u32, Box<Result<Fleet, Failure>>),
    Response(String, u16, Value),
    Saving(Box<Saving>),
    Proof(String, Value, Value),
    Paste(u64, String),
    GuestPaste(u64, String),
    GuestPastePng(u64, Vec<u8>),
    Picked(String, Result<Arc<SelectedFile>, &'static str>),
    ClipboardError,
    /// The recorder stopped writing.
    Recorded,
    Dictation(Result<String, dictation::Failure>),
}

pub enum Event {
    Expired,
    Update(crate::update::Status),
    Installed(Option<Arc<crate::update::restart::Candidate>>),
    RestartChecked(Arc<crate::update::restart::Candidate>, Option<Box<crate::update::restart::Launch>>),
    Guest,
    Worker(Weak<()>, Reply),
}

type Queue = mpsc::Sender<(Weak<()>, Job)>;

pub struct Worker {
    picking: Arc<AtomicBool>,
    expired: Arc<AtomicBool>,
    network: Queue,
    clipboard: Queue,
    dictation: Queue,
    notify: Notify,
}

// Keep a single selection owner alive across operations. On Linux arboard uses
// Wayland data-control when available, otherwise the X11 clipboard. Clipboard
// requests must stay ordered without waiting for a slow network request.
/// Hands a finished job back to the event loop. False once the loop is gone.
pub type Notify = std::sync::Arc<dyn Fn(Event) -> bool + Send + Sync>;

fn clipboard_worker(notify: Notify) -> Queue {
    let (tx, rx) = mpsc::channel::<(Weak<()>, Job)>();
    std::thread::spawn(move || {
        let mut clipboard = None;
        for (ticket, job) in rx {
            if ticket.strong_count() == 0 {
                continue;
            }
            if clipboard.is_none() {
                clipboard = Clipboard::new().ok();
            }
            let reply = match (clipboard.as_mut(), job) {
                // The compositor must keep dispatching while Chromium writes the pipes.
                (Some(c), Job::CopyData(data)) => {
                    if ticket.strong_count() > 0 && paste::write(c, data) {
                        continue;
                    }
                    Reply::ClipboardError
                }
                (Some(c), Job::Copy(text)) => {
                    if c.set_text(text).is_ok() {
                        continue;
                    }
                    Reply::ClipboardError
                }
                (Some(c), Job::PromptPaste(id)) => match paste::read(c, paste::Target::Prompt) {
                    Some(Content::Text(text)) => Reply::Paste(id, text),
                    _ => Reply::ClipboardError,
                },
                (Some(c), Job::Paste(id)) => match paste::read(c, paste::Target::Field) {
                    Some(Content::Text(text)) => Reply::Paste(id, text),
                    _ => Reply::ClipboardError,
                },
                (Some(c), Job::GuestPaste(target)) => match paste::read(c, paste::Target::Guest) {
                    Some(Content::Text(text)) => Reply::GuestPaste(target, text),
                    Some(Content::Png(png)) => Reply::GuestPastePng(target, png),
                    None => Reply::ClipboardError,
                },
                _ => Reply::ClipboardError,
            };
            if ticket.strong_count() > 0 && !notify(Event::Worker(ticket, reply)) {
                break;
            }
        }
    });
    tx
}

// Transcriptions queue behind each other, never behind the hub.
fn dictation_worker(notify: Notify) -> Queue {
    let (tx, rx) = mpsc::channel::<(Weak<()>, Job)>();
    std::thread::spawn(move || {
        for (ticket, job) in rx {
            let Job::Transcribe(url, recording) = job else { continue };
            if ticket.strong_count() == 0 {
                continue;
            }
            let result = recording.finish().and_then(|wav| {
                let wav = wav.ok_or(dictation::Failure::Slip)?;
                if ticket.strong_count() == 0 {
                    return Err(dictation::Failure::Slip);
                }
                Endpoint::new(&url).ok_or(dictation::Failure::Rejected)?.transcribe(&wav)
            });
            if ticket.strong_count() > 0 && !notify(Event::Worker(ticket, Reply::Dictation(result))) {
                break;
            }
        }
    });
    tx
}

fn requires_proof(path: &str) -> bool {
    path == "/api/maintenance/apply"
}

fn read_token() -> Result<String, Failure> {
    let stdin = io::stdin();
    if stdin.is_terminal() {
        return Err(Failure::Login);
    }
    let mut token = String::new();
    stdin.take(4097).read_to_string(&mut token).map_err(|_| Failure::Login)?;
    if token.trim().is_empty() || token.len() > 4096 {
        return Err(Failure::Login);
    }
    Ok(token)
}

fn pick() -> Option<Result<Arc<SelectedFile>, &'static str>> {
    use std::process::{Command, Stdio};

    for (program, arg) in [("zenity", "--file-selection"), ("kdialog", "--getopenfilename")] {
        let Ok(output) = Command::new(program).arg(arg).stderr(Stdio::null()).output() else { continue };
        if output.status.code() == Some(1) {
            return None;
        }
        if output.status.success() {
            // One selection. Never split a filename on a newline or a dialog separator.
            let path = output.stdout.strip_suffix(b"\n").unwrap_or(&output.stdout);
            let Ok(path) = std::str::from_utf8(path) else { return Some(Err("Cannot open file")) };
            return Some(SelectedFile::open(path.as_ref()));
        }
    }
    Some(Err("No file picker; drop a file here"))
}

impl Worker {
    pub fn pick_file(&self, scope: &Scope, target: String) {
        if self.picking.swap(true, Ordering::AcqRel) {
            return;
        }
        let (picking, ticket, notify) = (self.picking.clone(), scope.ticket(), self.notify.clone());
        std::thread::spawn(move || {
            let file = pick();
            picking.store(false, Ordering::Release);
            if let Some(file) = file
                && ticket.strong_count() > 0
            {
                notify(Event::Worker(ticket, Reply::Picked(target, file)));
            }
        });
    }

    pub fn start(notify: Notify, root: std::path::PathBuf) -> Self {
        let clipboard = clipboard_worker(notify.clone());
        let expired = Arc::new(AtomicBool::new(false));
        let revoked = expired.clone();
        let dictation = dictation_worker(notify.clone());
        let replies = notify.clone();
        let (tx, rx) = mpsc::channel::<(Weak<()>, Job)>();
        std::thread::spawn(move || {
            let mut hub = None::<Hub>;
            let mut delivering = true;
            for (ticket, job) in rx {
                if let Job::Cleanup(path, body, done) = job {
                    if let Some(h) = &hub {
                        h.request("POST", &path, body);
                    }
                    let _ = done.send(());
                    continue;
                }
                if matches!(job, Job::Logout) {
                    if let Some(h) = hub.take() {
                        h.logout();
                    }
                    continue;
                }
                // The window can close before a pending reply. Still drain queued cleanup posts.
                if !delivering || ticket.strong_count() == 0 {
                    continue;
                }
                let reply = match job {
                    Job::Check(candidate) => {
                        let result = candidate.verify();
                        Reply::Checked(candidate, result)
                    }
                    Job::Resume(_) | Job::Login(..) | Job::Stdin(_) => {
                        let result = match job {
                            Job::Resume(base) => Hub::resume(base),
                            Job::Login(base, token) => Hub::login(base.clone(), token).inspect(|_| {
                                let _ = super::config::save_origin(&root, &base);
                            }),
                            Job::Stdin(base) => read_token().and_then(|token| Hub::login(base, token)),
                            _ => unreachable!(),
                        };
                        Reply::SignedIn(result.map(|session| {
                            let binding = session.binding();
                            hub = Some(session);
                            binding
                        }))
                    }
                    Job::Fleet(minutes) => {
                        let result = hub.as_ref().ok_or(Failure::Unreachable).and_then(|h| h.load(minutes));
                        Reply::Fleet(minutes, Box::new(result))
                    }
                    Job::Request(method, path, body) => {
                        let guarded = method == "POST" && requires_proof(&path);
                        let retry = guarded.then(|| body.clone());
                        let (status, response) =
                            hub.as_ref().map_or((0, Value::Null), |h| h.request(method, &path, body));
                        if let Some(payload) = retry
                            && status == 403
                            && response["error"] == "re-authentication required"
                        {
                            Reply::Proof(path, payload, response)
                        } else {
                            Reply::Response(path, status, response)
                        }
                    }
                    Job::Download(mut save) => match hub
                        .as_ref()
                        .ok_or(0u16)
                        .and_then(|h| save.step(&ticket, |path, body| h.download(path, body)))
                    {
                        Ok(None) => Reply::Saving(save),
                        Ok(Some(path)) => Reply::Response(
                            save.request.path.clone(),
                            200,
                            Value::from(path.to_string_lossy().into_owned()),
                        ),
                        Err(status) => Reply::Response(save.request.path.clone(), status, Value::Null),
                    },
                    Job::Upload(mut chunk) => {
                        let (status, response) = if let Some(h) = &hub
                            && !requires_proof(&chunk.path)
                            && chunk.encode().is_some()
                            && ticket.strong_count() > 0
                            && chunk.file.strong_count() > 0
                        {
                            h.upload(&chunk.path, chunk.body)
                        } else {
                            (0, Value::Null)
                        };
                        Reply::Response(chunk.path, status, response)
                    }
                    Job::Retry(path, body) => {
                        let (status, response) =
                            hub.as_ref().map_or((0, Value::Null), |h| h.request("POST", &path, body));
                        Reply::Response(path, status, response)
                    }
                    Job::Paste(_)
                    | Job::PromptPaste(_)
                    | Job::GuestPaste(_)
                    | Job::Copy(_)
                    | Job::CopyData(_)
                    | Job::Transcribe(..)
                    | Job::Cleanup(..)
                    | Job::Logout => {
                        unreachable!()
                    }
                };
                // Expiry applies to the whole session, even if the page which
                // requested the report has already been closed.
                if matches!(reply, Reply::Response(_, 401, _))
                    || matches!(&reply, Reply::Fleet(_, data) if matches!(**data, Err(Failure::Expired)))
                {
                    revoked.store(true, Ordering::Release);
                    delivering = notify(Event::Expired);
                } else {
                    if matches!(reply, Reply::SignedIn(Err(Failure::Expired))) {
                        revoked.store(true, Ordering::Release);
                    } else if matches!(reply, Reply::SignedIn(Ok(_))) {
                        revoked.store(false, Ordering::Release);
                    }
                    if ticket.strong_count() > 0 {
                        delivering = notify(Event::Worker(ticket, reply));
                    }
                }
            }
        });
        Self { network: tx, clipboard, expired, dictation, notify: replies, picking: Arc::default() }
    }

    pub fn expired(&self) -> bool {
        self.expired.swap(false, Ordering::AcqRel)
    }

    /// Tells the shell when the recorder ends, for as long as `scope` lives.
    pub fn recorded(&self, scope: &Scope) -> impl FnOnce() + Send + 'static {
        let (ticket, notify) = (scope.ticket(), self.notify.clone());
        move || {
            if ticket.strong_count() > 0 {
                notify(Event::Worker(ticket, Reply::Recorded));
            }
        }
    }

    // Closing a page outlives its route, even if the owner immediately quits.
    pub fn cleanup(&self, path: String, body: Value) -> mpsc::Receiver<()> {
        let (done, wait) = mpsc::channel();
        let _ = self.network.send((Weak::new(), Job::Cleanup(path, body, done)));
        wait
    }

    pub fn send(&self, scope: &Scope, job: Job) {
        let queue = match job {
            Job::Paste(_) | Job::PromptPaste(_) | Job::GuestPaste(_) | Job::Copy(_) | Job::CopyData(_) => {
                &self.clipboard
            }
            Job::Transcribe(..) => &self.dictation,
            _ => &self.network,
        };
        let _ = queue.send((scope.ticket(), job));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closing_the_event_loop_does_not_cancel_queued_cleanup() {
        let (done, closed) = mpsc::channel();
        let worker = Worker::start(
            Arc::new(move |_| {
                done.send(()).unwrap();
                false
            }),
            PathBuf::new(),
        );
        let scope = Scope::default();
        worker.send(&scope, Job::Request("GET", "/api/status".into(), Value::Null));
        closed.recv().unwrap();
        worker.cleanup("/api/close".into(), Value::Null).recv().unwrap();
    }

    #[test]
    fn download_names_are_plain_bounded_and_never_devices() {
        assert_eq!(download_name("../..\\.file\n\0.txt"), "file.txt");
        for name in ["...", " . .", "con.txt", "NuL", "LPT1.txt", "COM9  .pdf"] {
            assert_eq!(download_name(name), "download");
        }
        assert_eq!(download_name(&"東".repeat(200)).len(), 219);
    }

    fn save(owner: &Scope) -> Saving {
        Saving::new(crate::ui::Download {
            path: "/api/file?request=1".into(),
            body: Value::Null,
            name: "../report.txt".into(),
            owner: owner.ticket(),
        })
    }

    #[test]
    fn download_rejects_cross_host_redirect_and_foreign_ticket_url() {
        let scope = Scope::default();
        for status in [200, 302, 307] {
            let mut s = save(&scope);
            let result = s.step(&scope.ticket(), |_, _| {
                (status, serde_json::json!({"url":"https://other.example/api/file","download":"a"}))
            });
            assert!(result.is_err() && s.temp.is_none());
        }
    }

    #[test]
    fn download_collision_cancellation_and_enospc_leave_only_complete_files() {
        use std::fs;
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("downloads-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("report.txt"), b"old").unwrap();
        let scope = Scope::default();
        let ticket = scope.ticket();
        let data = |_: &str, _| (200, serde_json::json!({"size":3,"offset":0,"data":"YWJj"}));
        let mut complete = save(&scope);
        complete.start(dir.clone()).unwrap();
        let path = complete.step(&ticket, data).unwrap().unwrap();
        assert_eq!(path, dir.join("report (2).txt"));
        assert_eq!(fs::read(&path).unwrap(), b"abc");
        assert_eq!(fs::metadata(path).unwrap().permissions().mode() & 0o111, 0);
        assert_eq!(fs::read(dir.join("report.txt")).unwrap(), b"old");
        {
            let mut full = save(&scope);
            full.start(dir.clone()).unwrap();
            full.temp.as_mut().unwrap().0 = fs::OpenOptions::new().write(true).open("/dev/full").unwrap();
            assert!(full.step(&ticket, data).is_err());
        }
        {
            let owner = Scope::default();
            let mut cancel = save(&owner);
            cancel.start(dir.clone()).unwrap();
            assert_eq!(
                cancel.step(&ticket, |_, _| (200, serde_json::json!({"size":6,"offset":0,"data":"YWJj"}))).unwrap(),
                None
            );
            drop(owner);
            assert!(cancel.step(&ticket, |_, _| panic!("cancelled request")).is_err());
        }
        let mut large = save(&scope);
        large.start(dir.clone()).unwrap();
        assert!(
            large
                .step(&ticket, |_, _| (200, serde_json::json!({"size":MAX_DOWNLOAD+1,"offset":0,"data":"YWJj"})))
                .is_err()
        );
        drop(large);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);
        fs::write(dir.join("x y .txt"), b"old").unwrap();
        let mut spaced = save(&scope);
        spaced.request.name = "x y .txt".into();
        spaced.start(dir.clone()).unwrap();
        assert_eq!(spaced.step(&ticket, data).unwrap().unwrap(), dir.join("x y (2).txt"));
        assert_eq!(fs::read(dir.join("x y .txt")).unwrap(), b"old");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn uploads_only_read_the_original_selection_even_if_a_path_is_substituted() {
        use std::fs;
        let dir = std::env::temp_dir().join(format!("file-selection-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("picked");
        let other = dir.join("other");
        fs::write(&path, b"abc").unwrap();
        fs::write(&other, b"unselected").unwrap();
        let selected = SelectedFile::open(&path).unwrap();
        fs::rename(&other, &path).unwrap();
        std::os::unix::fs::symlink(&path, &other).unwrap();
        assert!(SelectedFile::open(&other).is_err());
        let mut upload = crate::ui::Upload {
            path: "/api/upload".into(),
            body: serde_json::json!({"path":other,"data":"untrusted"}),
            file: Arc::downgrade(&selected),
            offset: 1,
            len: 2,
        };
        upload.encode().unwrap();
        assert_eq!(upload.body["data"], "YmM=");
        upload.offset = u64::MAX;
        assert!(upload.encode().is_none());
        drop(selected);
        upload.offset = 0;
        assert!(upload.encode().is_none());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn old_replies_and_queued_operations_expire_even_on_same_route() {
        let mut route = Scope::default();
        let late = route.ticket();
        assert!(route.owns(&late));
        route = Scope::default();
        assert!(!route.owns(&late));
        assert_eq!(late.strong_count(), 0);
    }
}
