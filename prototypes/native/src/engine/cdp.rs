use super::{Command, ExtensionRequest, Id, Result, Viewport};
use serde_json::{Value, json};
use std::{
    env,
    fs::{self, DirBuilder},
    io::{self, BufRead, BufReader, PipeWriter, Read, Write},
    os::unix::{
        fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
        io::AsRawFd,
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Child, Command as Process, Stdio},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

pub(super) enum Message {
    Dark(bool),
    Drawing(bool),
    Open(Id, String, Viewport, super::Opening),
    Command(Id, Command),
    Extension(ExtensionRequest),
    /// A copied extension, and the Web Store ID it was installed for.
    Unpacked(Option<String>, Result<super::extensions::Staging>),
    Packet(u64, Value),
    Disconnected(u64),
    Quit,
    Blocking(Option<Vec<String>>),
}

pub(super) struct Browser {
    child: Child,
    pub(super) blocker: Option<String>,
    pub(super) surface: Option<crate::guest_surface::Session>,
    gpu: Option<GpuMonitor>,
    writer: PipeWriter,
    batch: Option<Vec<u8>>,
    seq: u64,
    waiting: Arc<AtomicU64>,
    replies: mpsc::Receiver<Value>,
}

struct GpuMonitor {
    next: Instant,
    pending: Option<u64>,
    status: GpuStatus,
    vaapi_guard: Option<PathBuf>,
}

impl GpuMonitor {
    fn record(&mut self, app: bool) {
        self.status.log(app);
        if self.status.crashes.is_some_and(|n| n > 0)
            && let Some(path) = self.vaapi_guard.take()
        {
            match fs::OpenOptions::new().create_new(true).write(true).mode(0o600).open(path) {
                Err(e) if e.kind() != io::ErrorKind::AlreadyExists => {
                    crate::code_timing::log("Browser GPU crashed with NVIDIA VA-API, could not save opt-out");
                }
                _ => crate::code_timing::log(
                    "Browser GPU crashed with NVIDIA VA-API, disabling it on subsequent launches",
                ),
            }
        }
    }

    fn update(&mut self, gpu: &Value, app: bool) {
        if gpu["featureStatus"]["gpu_compositing"].is_string() {
            let status = GpuStatus::read(gpu);
            if status != self.status {
                self.status = status;
                self.record(app);
            }
        }
    }
}

fn nvidia_video(process: &mut Process, base: &Path, drivers: &[&str]) -> Option<PathBuf> {
    let guard = base.join("nvidia-vaapi-disabled");
    if !matches!(guard.try_exists(), Ok(false)) {
        crate::code_timing::log("Browser NVIDIA VA-API disabled by GPU crash guard");
        return None;
    }
    if !drivers.iter().any(|path| Path::new(path).join("nvidia_drv_video.so").is_file()) {
        return None;
    }
    // NVIDIA handles AV1 but its VA-API VP9 decoder can fail after accepting
    // the stream. Exclude those profiles before Chromium selects a decoder.
    process.args([
        "--enable-features=VaapiOnNvidiaGPUs",
        "--disable_accelerated_vp9_decode",
        "--disable_accelerated_vp9_profile2_decode",
    ]);
    crate::code_timing::log("Browser NVIDIA VA-API enabled, software VP9");
    Some(guard)
}

#[test]
fn nvidia_video_requires_a_driver_and_stays_off_after_a_gpu_crash() {
    let base = env::temp_dir().join(format!("superlab-vaapi-{}", std::process::id()));
    fs::create_dir(&base).unwrap();
    let drivers = [base.to_str().unwrap()];
    let mut process = Process::new("chromium");
    assert!(nvidia_video(&mut process, &base, &drivers).is_none());
    assert_eq!(process.get_args().len(), 0);
    fs::File::create(base.join("nvidia_drv_video.so")).unwrap();
    let vaapi_guard = nvidia_video(&mut process, &base, &drivers);
    assert_eq!(
        process.get_args().collect::<Vec<_>>(),
        [
            "--enable-features=VaapiOnNvidiaGPUs",
            "--disable_accelerated_vp9_decode",
            "--disable_accelerated_vp9_profile2_decode",
        ]
    );
    let mut monitor = GpuMonitor {
        next: Instant::now(),
        pending: None,
        vaapi_guard,
        status: GpuStatus { crashes: Some(0), accelerated: true },
    };
    monitor.record(false);
    assert!(!monitor.vaapi_guard.as_ref().unwrap().exists());
    monitor
        .update(&json!({"auxAttributes":{"processCrashCount":1},"featureStatus":{"gpu_compositing":"enabled"}}), false);
    let mut restart = Process::new("chromium");
    assert!(nvidia_video(&mut restart, &base, &drivers).is_none());
    assert_eq!(restart.get_args().len(), 0);
    fs::remove_dir_all(base).unwrap();
}

#[derive(Debug, PartialEq)]
struct GpuStatus {
    crashes: Option<u64>,
    accelerated: bool,
}

impl GpuStatus {
    fn read(gpu: &Value) -> Self {
        Self {
            crashes: gpu["auxAttributes"]["processCrashCount"].as_u64(),
            accelerated: gpu["featureStatus"]["gpu_compositing"]
                .as_str()
                .is_some_and(|mode| mode.starts_with("enabled")),
        }
    }

    fn log(&self, app: bool) {
        let page = if app { "Code" } else { "Browser" };
        let crashes = self.crashes.map_or_else(|| "unknown".to_owned(), |n| n.to_string());
        let mode = if self.accelerated { "GPU" } else { "software fallback" };
        crate::code_timing::log(&format!("{page} Chromium GPU process crashes={crashes}, compositing={mode}"));
    }
}

#[test]
fn gpu_restarts_and_software_fallback_are_distinct_status_changes() {
    let status = |n, mode: &str| {
        GpuStatus::read(&json!({
            "auxAttributes":{"processCrashCount":n}, "featureStatus":{"gpu_compositing":mode}
        }))
    };
    let restart = status(1, "enabled");
    assert_ne!(restart, status(0, "enabled"));
    assert!(restart.accelerated);
    let fallback = status(3, "disabled_software");
    assert_eq!(fallback.crashes, Some(3));
    assert!(!fallback.accelerated);
    assert_ne!(fallback, status(3, "enabled"));
}

const EXIT: &str = "Chromium stopped responding. Restart the page.";
const PRIVATE: &str = "Cannot create a private browser profile.";
const MISSING: &str = "Install Chromium or set SUPERLAB_CHROMIUM to the browser executable.";

fn executable() -> Result<PathBuf> {
    if let Some(path) = env::var_os("SUPERLAB_CHROMIUM").map(PathBuf::from) {
        return (path.is_absolute() && path.is_file()).then_some(path).ok_or(MISSING);
    }
    [
        "/usr/lib/chromium/chromium",
        "/usr/lib64/chromium-browser/chromium-browser",
        "/opt/google/chrome/chrome",
        "/usr/bin/chromium",
        "/usr/bin/chromium-browser",
        "/usr/bin/google-chrome-stable",
    ]
    .into_iter()
    .map(PathBuf::from)
    .find(|p| p.is_file())
    .ok_or(MISSING)
}

/// Chromium escapes page-controlled strings, such as request bodies, as UTF-16 and can emit
/// an unpaired surrogate. Replace those with U+FFFD instead of dropping the browser.
pub(super) fn parse(data: &mut [u8]) -> Option<Value> {
    if let Ok(packet) = serde_json::from_slice(data) {
        return Some(packet);
    }
    let hex = |b: &[u8]| std::str::from_utf8(b).ok().and_then(|s| u16::from_str_radix(s, 16).ok());
    let unit =
        |data: &[u8], i: usize| (data.get(i..i + 2) == Some(b"\\u")).then(|| hex(data.get(i + 2..i + 6)?)).flatten();
    let mut i = 0;
    while i < data.len() {
        if data[i] != b'\\' {
            i += 1;
            continue;
        }
        match unit(data, i) {
            Some(0xD800..=0xDBFF) if matches!(unit(data, i + 6), Some(0xDC00..=0xDFFF)) => i += 12,
            Some(0xD800..=0xDFFF) => {
                data[i + 2..i + 6].copy_from_slice(b"FFFD");
                i += 6;
            }
            // Any other escape, including an escaped backslash, is two bytes or a full \\uXXXX.
            Some(_) => i += 6,
            None => i += 2,
        }
    }
    serde_json::from_slice(data).ok()
}

pub(super) fn private(path: &Path) -> Result<()> {
    if !path.is_absolute() {
        return Err(PRIVATE);
    }
    DirBuilder::new().recursive(true).mode(0o700).create(path).map_err(|_| PRIVATE)?;
    let meta = fs::symlink_metadata(path).map_err(|_| PRIVATE)?;
    if !meta.is_dir() || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o077 != 0 {
        return Err(PRIVATE);
    }
    Ok(())
}

/// Chromium's autocomplete keeps what pages submit in text fields, T3's pairing codes included.
/// App profiles keep no form history. Chromium discards preferences it cannot parse.
pub(super) fn no_form_history(data: &Path) -> Result<()> {
    set_preferences(data, &[("autofill.profile_enabled", json!(false))])
}

pub(super) fn space_privacy(data: &Path) -> Result<()> {
    set_preferences(
        data,
        &[
            ("profile.cookie_controls_mode", json!(1)), // CookieControlsMode::kBlockThirdParty
            ("net.network_prediction_options", json!(2)), // NetworkPredictionOptions::kDisabled
            ("https_first_balanced_mode_enabled", json!(true)),
            ("webrtc.ip_handling_policy", json!("default_public_interface_only")),
            ("search.suggest_enabled", json!(false)),
            ("signin.allowed_on_next_startup", json!(false)),
        ],
    )
}

fn set_preferences(data: &Path, wanted: &[(&str, Value)]) -> Result<()> {
    let dir = data.join("Default");
    private(&dir)?;
    let path = dir.join("Preferences");
    let raw = match fs::read(&path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(_) => return Err(PRIVATE),
    };
    let mut prefs = serde_json::from_slice::<Value>(&raw).ok().filter(Value::is_object).unwrap_or_else(|| json!({}));
    let mut changed = false;
    for (key, value) in wanted {
        let mut slot = &mut prefs;
        for name in key.split('.') {
            if !slot.is_object() {
                *slot = json!({});
            }
            slot = &mut slot[name];
        }
        if *slot != *value {
            *slot = value.clone();
            changed = true;
        }
    }
    if !changed {
        return Ok(());
    }
    let next = dir.join("Preferences.superlab");
    fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&next)
        .and_then(|mut file| file.write_all(prefs.to_string().as_bytes()).and_then(|()| file.sync_all()))
        .and_then(|()| fs::rename(&next, &path))
        .map_err(|_| PRIVATE)
}

impl Browser {
    pub(super) fn launch(
        root: &Path,
        partition: &str,
        app: bool,
        exceptions: Option<&[String]>,
        serial: u64,
        tx: mpsc::Sender<Message>,
        direct: Option<(crate::guest_surface::Session, std::os::unix::net::UnixStream)>,
    ) -> Result<Self> {
        if unsafe { libc::geteuid() } == 0 {
            return Err("Chromium requires a non-root desktop user.");
        }
        let exe = executable()?;
        let base = root.join("chromium-v1");
        let home = base.join(partition);
        let data = home.join("profile");
        for path in [root, &base, &home, &data] {
            private(path)?;
        }
        let (input, writer) = io::pipe().map_err(|_| EXIT)?;
        let (reader, output) = io::pipe().map_err(|_| EXIT)?;
        let mut process = Process::new(exe);
        process
            .env_clear()
            .env("HOME", &home)
            .env("PATH", "/usr/bin:/bin")
            .env("LANG", "C.UTF-8")
            .env("TMPDIR", env::temp_dir())
            .current_dir(&home)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .args([
                "--remote-debugging-pipe",
                "--no-startup-window",
                "--no-first-run",
                "--no-default-browser-check",
                "--disable-background-networking",
                "--disable-sync",
                "--disable-component-update",
                "--disable-default-apps",
                "--disable-breakpad",
                "--disable-session-crashed-bubble",
                if app {
                    "--disable-features=MediaRouter,Prerender2,PreloadMediaEngagementData,MediaEngagementBypassAutoplayPolicies"
                } else {
                    "--disable-features=MediaRouter,Prerender2,OptimizationHints,OptimizationTargetPrediction,AutofillServerCommunication,Translate,NetworkTimeServiceQuerying,AimEnabled,AimServerEligibilityEnabled"
                },
                "--disk-cache-size=67108864",
                // Headless reports (hover: none) and (pointer: none), which hides every hover style
                // behind @media (hover: hover). The pages are driven by a desktop mouse.
                "--blink-settings=primaryHoverType=2,availableHoverTypes=2,primaryPointerType=4,availablePointerTypes=4",
                // The debugging pipe only embeds the browser. A person drives every page.
                "--disable-blink-features=AutomationControlled",
            ])
            .arg(format!("--user-data-dir={}", data.to_str().ok_or(PRIVATE)?));
        // libpulse normally finds PulseAudio / pipewire-pulse under XDG_RUNTIME_DIR.
        // Share just that endpoint. The guest keeps its private Wayland runtime
        // and does not inherit the desktop session bus or the user's Pulse config.
        if let Some(runtime) = env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).filter(|p| p.is_absolute()) {
            let mut server = std::ffi::OsString::from("unix:");
            server.push(runtime.join("pulse/native"));
            process.env("PULSE_SERVER", server);
        }
        let mut socket = None;
        let mut vaapi_guard = None;
        let surface = if let Some((surface, peer)) = direct {
            process
                .env("WAYLAND_SOCKET", "5")
                .env("WAYLAND_DISPLAY", surface.toolkit_display())
                .env("XDG_RUNTIME_DIR", &home)
                .args(["--ozone-platform=wayland", "--start-fullscreen", "--disable-infobars", "--noerrdialogs"]);
            #[cfg(feature = "code-bench")]
            if crate::shell::bench::diagnostic() && crate::trace::on() {
                process.stderr(Stdio::piped()).args([
                    "--enable-logging=stderr",
                    "--vmodule=wayland_connection=1,wayland_buffer_manager*=1,wayland_zwp_linux_dmabuf*=2,drm_render_node*=2,gpu_init=2,gl_factory=2,gl_display=2,gl_ozone*=2,gbm*=2",
                ]);
            }
            if let Some(node) = &surface.node {
                crate::code_timing::log(&format!("Requested render node {}", node.path.display()));
                node.configure(&mut process);
                if !app && node.nvidia() {
                    vaapi_guard = nvidia_video(
                        &mut process,
                        &base,
                        &[
                            "/usr/lib/dri",
                            "/usr/lib64/dri",
                            "/usr/lib/x86_64-linux-gnu/dri",
                            "/run/opengl-driver/lib/dri",
                        ],
                    );
                }
            }
            if surface.software {
                process.arg("--disable-gpu");
            }
            socket = Some(peer);
            Some(surface)
        } else {
            process.arg("--disable-gpu");
            if app {
                process.arg("--headless");
            } else {
                // Keep the desktop identity for offscreen Spaces. Ozone's
                // default 1x1 output clips extension action popups.
                process.args(["--ozone-platform=headless", "--ozone-override-screen-size=1920,1080"]);
            }
            None
        };
        // Spaces keep their extensions in the profile. Chromium itself verifies and loads them.
        if app {
            process.arg("--disable-extensions");
        } else {
            space_privacy(&data)?;
            process.args([
                "--disable-domain-reliability",
                "--disable-component-extensions-with-background-pages",
                "--metrics-recording-only",
                "--no-pings",
                "--enable-features=HttpsUpgrades",
            ]);
        }
        // A cacheable /pair?… response can persist its full request URL even
        // with CDP cache bypass. App cookies and storage stay in the profile.
        if app {
            // A previously used profile must not grant autoplay to a speculative tab.
            process.arg("--autoplay-policy=document-user-activation-required").arg("--disk-cache-dir=/dev/null");
            no_form_history(&data)?;
        }
        // Chromium expects NUL-delimited JSON on fds 3 and 4. Duplicate above both
        // destinations first. Only async-signal-safe syscalls run between fork and exec.
        let (rx, tx_fd) = (input.as_raw_fd(), output.as_raw_fd());
        let display = socket.as_ref().map(AsRawFd::as_raw_fd);
        unsafe {
            process.pre_exec(move || {
                let read = libc::fcntl(rx, libc::F_DUPFD_CLOEXEC, 6);
                let write = libc::fcntl(tx_fd, libc::F_DUPFD_CLOEXEC, 6);
                if let Some(fd) = display {
                    let copy = libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 6);
                    if copy < 0 || libc::dup2(copy, 5) < 0 {
                        return Err(io::Error::last_os_error());
                    }
                }
                if read < 0 || write < 0 || libc::dup2(read, 3) < 0 || libc::dup2(write, 4) < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = process.spawn().map_err(|e| {
            trace!("Code Chromium spawn failed {e}");
            MISSING
        })?;
        if let Some(session) = &surface {
            session.started(child.id());
        }
        drop((input, output, socket));
        if let Some(stderr) = child.stderr.take() {
            // Only the loopback benchmark build above opens this pipe. Never
            // collect Chromium's own log from a user's normal browsing session.
            thread::spawn(move || {
                for line in BufReader::new(stderr).lines().map_while(std::result::Result::ok) {
                    let lower = line.to_ascii_lowercase();
                    if [
                        "cookie",
                        "authorization",
                        "token",
                        "password",
                        "http://",
                        "https://",
                        "file://",
                        "/home/",
                        "console(",
                    ]
                    .iter()
                    .any(|k| lower.contains(k))
                    {
                        continue;
                    }
                    trace!(
                        "Code Chromium stderr {}",
                        line.chars().filter(|c| !c.is_control()).take(1024).collect::<String>()
                    );
                }
            });
        }
        let (reply, replies) = mpsc::channel();
        let waiting = Arc::new(AtomicU64::new(0));
        let expected = waiting.clone();
        thread::spawn(move || {
            let mut input = BufReader::new(reader);
            let mut data = Vec::new();
            loop {
                data.clear();
                if (&mut input).take(64 << 20).read_until(0, &mut data).is_err() || data.pop() != Some(0) {
                    break;
                }
                let Some(packet) = parse(&mut data) else { break };
                if packet["id"].as_u64() == Some(expected.load(Ordering::Acquire)) {
                    if reply.send(packet).is_err() {
                        break;
                    }
                } else if tx.send(Message::Packet(serial, packet)).is_err() {
                    break;
                }
            }
            let _ = tx.send(Message::Disconnected(serial));
        });
        let mut browser =
            Self { surface, child, blocker: None, gpu: None, writer, batch: None, seq: 0, waiting, replies };
        let mut renderer = String::from("software (--disable-gpu)");
        if browser.surface.as_ref().is_some_and(|s| !s.software) {
            trace!("Code querying GPU before first target");
            let info = browser.call("", "SystemInfo.getInfo", json!({}))?;
            let gpu = &info["gpu"];
            let mut monitor = GpuMonitor {
                next: Instant::now() + Duration::from_secs(5),
                pending: None,
                status: GpuStatus::read(gpu),
                vaapi_guard,
            };
            monitor.record(app);
            renderer = gpu["auxAttributes"]["glRenderer"].as_str().unwrap_or("unknown").to_owned();
            crate::code_timing::log(&format!(
                "Chromium GPU {}:{} {}",
                gpu["devices"][0]["vendorId"], gpu["devices"][0]["deviceId"], renderer
            ));
            if let Some(node) = browser.surface.as_ref().and_then(|s| s.node.as_ref())
                && !node.matches(gpu, &renderer)
            {
                return Err("Chromium GPU differs from compositor or cannot be verified");
            }
            trace!("Code GPU features {}", gpu["featureStatus"]);
            trace!("Code GPU devices {}", gpu["devices"]);
            for field in [
                "glVendor",
                "glRenderer",
                "glVersion",
                "glImplementationParts",
                "displayType",
                "sandboxed",
                "inProcessGpu",
                "passthroughCmdDecoder",
                "vulkanVersion",
                "isAsan",
            ] {
                if let Some(value) = gpu["auxAttributes"].get(field) {
                    trace!("Code GPU {field} {value}");
                }
            }
            if !monitor.status.accelerated {
                return Err("SystemInfo.getInfo did not report enabled GPU compositing");
            }
            browser.gpu = Some(monitor);
        }
        browser.call("", "Browser.setDownloadBehavior", json!({"behavior":"deny"}))?;
        if !app {
            browser.load_blocker(&home, exceptions).map_err(|_| super::blocking::ERROR)?;
        }
        let patterns = if app {
            json!([{}])
        } else {
            json!([{"resourceType":"Document"},{"resourceType":"XHR"},{"resourceType":"Fetch"}])
        };
        browser.call("", "Fetch.enable", json!({"patterns":patterns, "handleAuthRequests":!app}))?;
        // Extension popups start as an untyped target and become a page.
        let filter = if !app { json!([{"type":"page"},{"type":"other"}]) } else { json!([{"type":"page"}]) };
        browser.call("", "Target.setDiscoverTargets", json!({"discover":true,"filter":filter}))?;
        let mode = match browser.surface.as_ref() {
            None => "Chromium screencast",
            Some(s) if s.software => "Wayland shared memory",
            Some(_) => "Wayland DMA-BUF",
        };
        if app {
            crate::code_timing::display(
                mode,
                &renderer,
                browser.surface.as_ref().and_then(|s| s.node.as_ref()).and_then(|n| n.path.to_str()),
            );
            eprintln!("Code display {mode}");
        } else {
            crate::code_timing::log(&format!("Browser display {mode}, renderer {renderer}"));
            eprintln!("Browser display {mode}");
        }
        Ok(browser)
    }

    // Chromium can restart just the GPU process and silently change modes.
    // Keep these checks asynchronous so input and intercepted requests keep flowing.
    pub(super) fn gpu_deadline(&self) -> Option<Instant> {
        self.gpu.as_ref().map(|monitor| monitor.next)
    }

    pub(super) fn check_gpu(&mut self) {
        if self.gpu_deadline().is_some_and(|t| t <= Instant::now()) {
            let pending = self.send("", "SystemInfo.getInfo", json!({})).ok();
            if let Some(monitor) = &mut self.gpu {
                monitor.pending = pending;
                monitor.next = Instant::now() + Duration::from_secs(if monitor.vaapi_guard.is_some() { 5 } else { 15 });
            }
        }
    }

    pub(super) fn gpu_reply(&mut self, packet: &Value, app: bool) -> bool {
        let Some(monitor) = &mut self.gpu else { return false };
        if monitor.pending.is_none() || packet["id"].as_u64() != monitor.pending {
            return false;
        }
        monitor.pending = None;
        monitor.update(&packet["result"]["gpu"], app);
        true
    }

    pub(super) fn send(&mut self, session: &str, method: &str, params: Value) -> Result<u64> {
        self.seq += 1;
        let mut packet = json!({"id":self.seq, "method":method, "params":params});
        if !session.is_empty() {
            packet["sessionId"] = session.into();
        }
        let mut buf = serde_json::to_vec(&packet).map_err(|_| EXIT)?;
        buf.push(0);
        if let Some(batch) = &mut self.batch {
            batch.extend_from_slice(&buf);
        } else {
            self.writer.write_all(&buf).map_err(|_| EXIT)?;
        }
        Ok(self.seq)
    }

    // Serialize related asynchronous commands before waking Chromium. A
    // renderer can immediately reopen a native modal after a dismissal.
    pub(super) fn batch(&mut self, send: impl FnOnce(&mut Self) -> Result<()>) -> Result<()> {
        self.batch = Some(Vec::new());
        let result = send(self);
        let bytes = self.batch.take().unwrap();
        self.writer.write_all(&bytes).map_err(|_| EXIT)?;
        result
    }

    // Only for short browser setup/control operations. Never wait here for
    // navigation or network replies, which may need a Fetch decision from the actor.
    pub(super) fn call(&mut self, session: &str, method: &str, params: Value) -> Result<Value> {
        self.call_within(session, method, params, Duration::from_secs(8))
    }

    pub(super) fn call_within(&mut self, session: &str, method: &str, params: Value, wait: Duration) -> Result<Value> {
        self.waiting.store(self.seq + 1, Ordering::Release);
        let id = self.send(session, method, params).inspect_err(|_| {
            if self.surface.is_some() {
                trace!("Code CDP {method} send failed");
            }
        })?;
        let deadline = Instant::now() + wait;
        loop {
            let reply = self.replies.recv_timeout(deadline.saturating_duration_since(Instant::now()));
            if let Ok(ref packet) = reply
                && packet["id"] != id
            {
                continue;
            }
            self.waiting.store(0, Ordering::Release);
            if self.surface.is_some() {
                match &reply {
                    Err(error) => trace!("Code CDP {method} {error:?} (deadline {wait:?})"),
                    Ok(packet) if packet.get("result").is_none() => {
                        trace!("Code CDP {method} rejected code {}", packet["error"]["code"])
                    }
                    _ => {}
                }
            }
            return reply
                .map_err(|_| EXIT)?
                .get("result")
                .cloned()
                .ok_or("Chromium rejected a required browser command.");
        }
    }

    pub(super) fn close(&mut self, target: &str) {
        let _ = self.send("", "Target.closeTarget", json!({"targetId":target}));
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        if self.surface.is_some() {
            trace!("Code Chromium before close {:?}", self.child.try_wait());
        }
        // Catch a restart just before the last tab closed or while it was hidden.
        if self.gpu.as_ref().is_some_and(|m| m.vaapi_guard.is_some())
            && let Ok(info) = self.call_within("", "SystemInfo.getInfo", json!({}), Duration::from_millis(150))
            && let Some(monitor) = &mut self.gpu
        {
            monitor.update(&info["gpu"], false);
        }
        let _ = self.send("", "Browser.close", json!({}));
        let until = Instant::now() + Duration::from_secs(3);
        while Instant::now() < until {
            if let Ok(Some(status)) = self.child.try_wait() {
                if self.surface.is_some() {
                    trace!("Code Chromium exit {status}");
                }
                return;
            }
            thread::sleep(Duration::from_millis(20));
        }
        let _ = self.child.kill();
        let status = self.child.wait();
        if self.surface.is_some() {
            trace!("Code Chromium forced exit after 3s {status:?}");
        }
    }
}
