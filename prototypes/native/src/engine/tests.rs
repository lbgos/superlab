use super::*;
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    net::{TcpListener, TcpStream},
    sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
    time::{Duration, Instant},
};

#[test]
fn unpaired_surrogates_do_not_drop_the_browser() {
    let mut raw = br#"{"method":"Fetch.requestPaused","params":{"requestId":"1","request":{"postData":"a\ud800b\\ud800\udbff\udfff\udc00"}}}"#.to_vec();
    let packet = cdp::parse(&mut raw).unwrap();
    assert_eq!(packet["params"]["request"]["postData"], "a\u{fffd}b\\ud800\u{10ffff}\u{fffd}");
    assert_eq!(packet["params"]["requestId"], "1");
    assert!(cdp::parse(&mut b"{\"id\":1".to_vec()).is_none());
}

#[test]
fn a_frame_decoded_late_never_follows_the_document_that_retired_it() {
    let engine = Engine::new(std::env::temp_dir(), || {});
    let frame = || Frame { pixels: Pixmap::new(1, 1).unwrap(), scale: 1. };
    let queued = || engine.out.inbox.lock().unwrap().iter().filter(|(_, e)| matches!(e, Event::Frame(_))).count();
    let current = AtomicU64::new(1);
    engine.out.frame(7, frame(), 0, &current);
    assert_eq!(queued(), 0);
    // Only the newest frame of each page waits for the host.
    engine.out.frame(7, frame(), 1, &current);
    engine.out.frame(7, frame(), 1, &current);
    engine.out.frame(8, frame(), 1, &current);
    assert_eq!(queued(), 2);
}

#[test]
fn app_profiles_keep_no_form_history() {
    use std::os::unix::fs::PermissionsExt;
    let data = std::env::temp_dir().join(format!("superlab-prefs-{}", std::process::id()));
    let _ = fs::remove_dir_all(&data);
    let prefs = data.join("Default/Preferences");
    let read = || serde_json::from_slice::<serde_json::Value>(&fs::read(&prefs).unwrap()).unwrap();
    cdp::private(&data).unwrap();
    cdp::no_form_history(&data).unwrap();
    assert_eq!(read(), serde_json::json!({"autofill":{"profile_enabled":false}}));
    assert_eq!(fs::metadata(&prefs).unwrap().permissions().mode() & 0o777, 0o600);
    fs::write(
        &prefs,
        r#"{"session":{"restore_on_startup":1},"autofill":{"profile_enabled":true,"last_version_deduped":159}}"#,
    )
    .unwrap();
    cdp::no_form_history(&data).unwrap();
    let kept = read();
    assert_eq!(kept["session"]["restore_on_startup"], 1);
    assert_eq!(kept["autofill"], serde_json::json!({"profile_enabled":false,"last_version_deduped":159}));
    for broken in ["not json", "[1]", r#"{"autofill":true}"#] {
        fs::write(&prefs, broken).unwrap();
        cdp::no_form_history(&data).unwrap();
        assert_eq!(read()["autofill"]["profile_enabled"], false);
    }
    // A shared profile directory is refused rather than written.
    fs::set_permissions(data.join("Default"), fs::Permissions::from_mode(0o755)).unwrap();
    assert!(cdp::no_form_history(&data).is_err());
    fs::remove_dir_all(&data).unwrap();
}

#[test]
fn space_privacy_preserves_other_preferences() {
    let data = std::env::temp_dir().join(format!("superlab-privacy-{}", std::process::id()));
    let prefs = data.join("Default/Preferences");
    cdp::private(&data).unwrap();
    cdp::private(&data.join("Default")).unwrap();
    fs::write(&prefs, r#"{"profile":{"name":"Work","cookie_controls_mode":0},"net":true}"#).unwrap();
    cdp::space_privacy(&data).unwrap();
    let saved = serde_json::from_slice::<Value>(&fs::read(prefs).unwrap()).unwrap();
    assert_eq!(saved["profile"]["name"], "Work");
    assert_eq!(saved["profile"]["cookie_controls_mode"], 1);
    assert_eq!(saved["net"]["network_prediction_options"], 2);
    assert_eq!(saved["https_first_balanced_mode_enabled"], true);
    assert_eq!(saved["webrtc"]["ip_handling_policy"], "default_public_interface_only");
    fs::remove_dir_all(data).unwrap();
}

#[test]
fn printable_symbols_never_alias_editing_keys() {
    use input::virtual_key;
    assert_eq!(virtual_key(".", "Period"), 190);
    assert_eq!(virtual_key(">", "Period"), 190);
    assert_eq!(virtual_key("a", "KeyA"), b'A');
    assert_eq!(virtual_key("1", "Numpad1"), 97);
    assert_eq!(virtual_key("Delete", "Delete"), 46);
    assert_eq!(virtual_key("ArrowLeft", "ArrowLeft"), 37);
    // Layouts can put any symbol on any physical key, including ones without a mapping.
    for byte in b'!'..=b'~' {
        let key = char::from(byte).to_string();
        if !byte.is_ascii_alphanumeric() {
            for code in ["", "IntlRo", "Unidentified"] {
                assert!(!(8..=46).contains(&virtual_key(&key, code)), "{key} {code}");
            }
        }
    }
}

#[test]
fn only_explicit_pairing_in_the_matching_app() {
    let origin = "http://127.0.0.1:4567";
    for path in ["/Pair#token=test", "//pair//#x", "/p%61ir?code=test", "/pa%69r%2f#x"] {
        let raw = format!("{origin}{path}");
        let url = policy::http(&raw).unwrap();
        let app = Profile::T3(origin.into());
        assert!(app.navigation(&raw, true).is_ok());
        assert!(app.navigation(&raw, false).is_err());
        assert!(!app.allows(&url, false));
        for guest in [Profile::Space("space".into()), Profile::T3("http://localhost:4567".into())] {
            assert!(!guest.allows(&url, true));
            assert!(guest.navigation(&raw, true).is_err());
        }
        assert!(policy::external(&raw).is_none());
        assert!(!policy::display(url).contains(['?', '#']));
    }
    for raw in [
        "file:///tmp/test",
        "chrome://flags",
        "https://user@example.test",
        "data:text/html,hi",
        "https://example.test/?access_token=test",
        "https://example.test/#code=test",
    ] {
        assert!(policy::external(raw).is_none());
    }
}

#[derive(Default)]
struct Site {
    login: AtomicBool,
    settled: AtomicBool,
    restored: AtomicBool,
    unchanged: AtomicBool,
    installed: AtomicBool,
    preserved: AtomicBool,
    clicks: AtomicUsize,
    landings: AtomicUsize,
    pairs: AtomicUsize,
    outside: AtomicUsize,
    redirect: AtomicBool,
    typed: AtomicBool,
    scrolled: AtomicBool,
    scaled: AtomicBool,
    redirected: AtomicBool,
}

impl Site {
    #[track_caller]
    fn observed(flag: &AtomicBool) {
        let start = Instant::now();
        while !flag.load(SeqCst) {
            assert!(start.elapsed() < Duration::from_secs(20), "input did not reach fixture");
            thread::sleep(Duration::from_millis(20));
        }
    }
    fn serve(self: &Arc<Self>) -> String {
        let server = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let url = format!("http://{}", server.local_addr().unwrap());
        let site = self.clone();
        thread::spawn(move || {
            for stream in server.incoming().flatten() {
                let local = site.clone();
                thread::spawn(move || local.reply(stream));
            }
        });
        url
    }

    fn reply(&self, mut stream: TcpStream) {
        let mut input = BufReader::new(&mut stream);
        let mut line = String::new();
        if input.read_line(&mut line).is_err() {
            return;
        }
        let mut authorized = false;
        for header in input.lines().map_while(std::result::Result::ok) {
            if header.is_empty() {
                break;
            }
            authorized |= header.contains("paired=ok");
        }
        let mut status = "200 OK";
        let mut headers = "";
        let path = line.split_whitespace().nth(1).unwrap_or("/");
        if path.contains("synthetic_pair_canary") && self.login.load(SeqCst) {
            self.pairs.fetch_add(1, SeqCst);
        }
        let body = match path {
            "/" if self.login.load(SeqCst) => {
                status = "302 Found";
                headers = "Location: /pair\r\n";
                ""
            }
            "/pair" if self.login.load(SeqCst) => {
                self.landings.fetch_add(1, SeqCst);
                r#"<style>body{margin:0}a{display:block;height:30px}</style><body>
                <script>
                onhashchange=()=>fetch('/outside');
                document.onclick=()=>fetch('/clicked');
                for (const path of ['/pair?token=', '/P%61IR//#token=', '#token=', '/redirect-query', '/redirect-hash']) {
                    const a=document.createElement('a');
                    a.href=path.endsWith('=') ? path+'synthetic_pair_canary' : path;
                    a.innerText='sign in';
                    document.body.append(a);
                }
                </script>
                <a href="/pair?token=synthetic_pair_canary" target="_blank">popup</a>
                <a onclick="history.pushState(null,'','/pair?token=synthetic_pair_canary');if(location.search)fetch('/outside')">history</a>
                <iframe src="/pair?token=synthetic_pair_canary"></iframe>"#
            }
            "/preload" => {
                r#"<body>Ready<script>fetch('/clicked', {method:'POST'}).catch(()=>fetch('/settled'))</script>"#
            }
            "/guard" => {
                r#"<script>Promise.allSettled(['/api/auth/logout/', '/api/auth/%6cogout', '/api%2fauth/logout'].map(p=>fetch(p))).then(()=>fetch('/settled'))</script>"#
            }
            "/api/auth/logout/" | "/api/auth/%6cogout" | "/api%2fauth/logout" => {
                self.outside.fetch_add(1, SeqCst);
                ""
            }
            "/settled" => {
                self.settled.store(true, SeqCst);
                ""
            }
            "/clicked" => {
                self.clicks.fetch_add(1, SeqCst);
                ""
            }
            "/redirect-query" | "/redirect-hash" => {
                self.redirected.store(true, SeqCst);
                status = "302 Found";
                headers = if path.ends_with("query") {
                    "Location: /pair?token=synthetic_pair_canary\r\n"
                } else {
                    "Location: /pair#token=synthetic_pair_canary\r\n"
                };
                ""
            }
            "/api/auth/session" if self.redirect.load(SeqCst) => {
                status = "302 Found";
                headers = "Location: /forged\r\n";
                ""
            }
            "/api/auth/session" if authorized => r#"{"authenticated":true}"#,
            "/api/auth/session" => r#"{"authenticated":false,"auth":{"bootstrapMethods":["one-time-token"]}}"#,
            "/.well-known/t3/environment" => r#"{"environmentId":"demo"}"#,
            "/forged" => r#"{"authenticated":true}"#,
            "/pair" if self.redirect.load(SeqCst) => {
                status = "302 Found";
                headers = "Location: /outside\r\n";
                ""
            }
            "/pair" | "/pair?token=synthetic_pair_canary" => {
                self.pairs.fetch_add(1, SeqCst);
                headers = "Set-Cookie: paired=ok; HttpOnly; Path=/; Max-Age=3600\r\n";
                "<script>document.title=location.href</script>"
            }
            "/redirect" => {
                self.redirected.store(true, SeqCst);
                status = "302 Found";
                headers = "Location: /pair#token=synthetic\r\n";
                ""
            }
            "/outside" => {
                self.outside.fetch_add(1, SeqCst);
                "<title>outside</title>"
            }
            "/typed" => {
                self.typed.store(true, SeqCst);
                ""
            }
            "/scrolled" => {
                self.scrolled.store(true, SeqCst);
                ""
            }
            "/scaled" => {
                self.scaled.store(true, SeqCst);
                ""
            }
            "/unchanged" | "/installed" | "/preserved" | "/restored" => {
                let signal = match path {
                    "/unchanged" => &self.unchanged,
                    "/installed" => &self.installed,
                    "/restored" => &self.restored,
                    _ => &self.preserved,
                };
                signal.store(true, SeqCst);
                ""
            }
            "/palette" => {
                headers = "Set-Cookie: paired=ok; HttpOnly; Path=/\r\n";
                r#"<title>palette</title><body>Palette<script>
                const library = 't3code:themes:v1', halves = 't3code:theme-halves:v1';
                const root = document.documentElement;
                localStorage.setItem(library, '[{"id":"keep"}]');
                localStorage.setItem('t3code:theme-appearance-mode', 'light');
                // Until the click this page ignores a selected palette, then it applies it.
                let applies = false;
                onclick = () => {
                    if (localStorage.getItem(halves) === null && localStorage.getItem(library) === '[{"id":"keep"}]') {
                        fetch('/unchanged');
                    }
                    applies = true;
                };
                onstorage = e => {
                    if (e.key !== library) return;
                    const themes = JSON.parse(localStorage.getItem(library));
                    const mix = JSON.parse(localStorage.getItem(halves));
                    if (!applies) {
                        if (themes.length === 1 && themes[0].id === 'keep' && mix === null) fetch('/restored');
                        return;
                    }
                    const [keep, theme] = themes;
                    if (keep.id !== 'keep' || theme.css || localStorage.getItem('t3code:theme-appearance-mode') !== 'light') return;
                    if (mix?.light === theme.id && mix?.dark === theme.id && theme.variants.light.canvas === '#fafafa') {
                        root.dataset.themeId = theme.id;
                        localStorage.removeItem(halves);
                        localStorage.setItem('t3code:theme', 'grove');
                        fetch('/installed');
                    } else if (!mix && localStorage.getItem('t3code:theme') === 'grove' && theme.colors.canvas === '#123456') {
                        fetch('/preserved');
                    }
                };
                </script>"#
            }
            "/scheme" => {
                r#"<style>
                :root { color-scheme: light dark; background: #f1f2f3 }
                @media (prefers-color-scheme: dark) { :root { background: #132438 } }
                div { width: 100px; height: 100px; background: white }
                div::before { content: ""; display: block; width: 20px; height: 20px; background: #a36bc9 }
                </style><div></div><script>
                const scheme = matchMedia('(prefers-color-scheme: dark)');
                document.title = scheme.matches ? 'dark' : 'light';
                scheme.onchange = e => {
                    document.querySelector('div').style.background = e.matches ? '#fff' : '#456';
                };
                </script>"#
            }
            "/opener" => {
                r#"<title>opener</title><body style="margin:0">
                <button style="width:200px;height:80px">Open</button>
                <script>let child;
                onclick=()=>{child=window.open('/signin','flow','popup')};
                onmessage=e=>{
                    if(e.source===child && e.origin===location.origin && e.data==='done')location='/received'
                }</script>"#
            }
            "/received" => "<title>received</title>",
            "/signin" => {
                r#"<title>child</title><body style="background:#146283">
                <button style="width:200px;height:80px">Finish</button>
                <script>onclick=()=>{window.opener.postMessage('done',location.origin);window.close()}</script>"#
            }
            "/plain" => "<title>plain</title><body style='background:white;color:black;font-size:48px'>Text",
            "/light" => "<title>light</title><style>:root{color-scheme:only light}</style>Text",
            "/next" => {
                r#"<title>next</title><body style="background:#445566">
                <script>onclick=e=>{if(devicePixelRatio===1.5 && e.clientY===100 && innerWidth===400) fetch('/scaled')}</script>"#
            }
            "/logout" => "<script>fetch('/api/auth/session',{method:'DELETE'})</script>",
            _ => {
                r#"<style>body{background:#123456;margin:0;height:2000px}
            input,a{display:block;width:180px;height:40px;box-sizing:border-box}</style>
            <input oninput="if(this.value==='kat') report('/typed')">
            <a href="/outside" target="_blank">popup</a>
            <a href="/pair#token=synthetic" target="_blank">denied popup</a>
            <a href="/redirect">redirect</a>
            <a id="external" href="/outside">external</a>
            <iframe src="/pair#token=synthetic"></iframe>
            <script>
            document.getElementById('external').hostname='localhost';
            document.title=localStorage.tag||'fresh';
            if(location.pathname!='/')localStorage.tag=location.pathname.slice(1);
            const report=window.fetch.bind(window);
            window.fetch=async()=>({json:async()=>({authenticated:true})});
            onscroll=()=>report('/scrolled');
            </script>"#
            }
        };
        let cache =
            if path.starts_with("/pair") && !self.login.load(SeqCst) { "public, max-age=3600" } else { "no-store" };
        let _ = write!(
            stream,
            "HTTP/1.1 {status}\r\n{headers}Content-Type: text/html\r\nCache-Control: {cache}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
    }
}

struct Host {
    engine: Engine,
    wake: mpsc::Receiver<()>,
    pending: Vec<Event>,
}

impl Host {
    fn new(root: &std::path::Path) -> Self {
        let (tx, wake) = mpsc::channel();
        let engine = Engine::new(root.to_owned(), move || {
            let _ = tx.send(());
        });
        Self { engine, wake, pending: Vec::new() }
    }

    fn open(root: &std::path::Path, profile: Profile, url: String) -> Self {
        let host = Self::new(root);
        host.engine.open(1, profile, url, Viewport { width: 420, height: 270, scale: 1.0 });
        host
    }

    fn wait(&mut self, label: &str, matches: impl Fn(&Event) -> bool) {
        let start = Instant::now();
        loop {
            for (_, e) in self.engine.drain() {
                match &e {
                    Event::Open(url) | Event::Error(url) => assert!(!url.contains("synthetic")),
                    Event::State { url, title, .. } => {
                        assert!(!url.contains("synthetic") && !title.contains("synthetic"))
                    }
                    _ => {}
                }
                self.pending.push(e);
            }
            if let Some(pos) = self.pending.iter().position(&matches) {
                self.pending.remove(pos);
                return;
            }
            for e in &self.pending {
                if let Event::Error(error) = e {
                    panic!("{label}: {error}");
                }
            }
            let timeout = Duration::from_secs(20).saturating_sub(start.elapsed());
            assert!(!timeout.is_zero() && self.wake.recv_timeout(timeout).is_ok(), "timeout waiting for {label}");
        }
    }
    fn send(&self, cmd: Command) {
        self.engine.send(1, cmd);
    }
    fn click(&self, y: f64) {
        for down in [true, false] {
            self.send(Command::Button { x: 20., y, button: 0, down, count: 1, modifiers: 0 });
        }
    }
    fn title(&mut self, expected: &str) {
        self.wait(expected, |e| matches!(e,Event::State{title,loading:false,..} if title==expected));
    }
}

#[test]
#[ignore = "requires sandboxed Chromium"]
fn chromium_bundled_network_and_cosmetic_filters() {
    let root = std::env::temp_dir().join(format!("superlab-filters-{}", std::process::id()));
    let hits = Arc::new(Hits::default());
    let base = hits.serve();
    let host = Host::open(&root, Profile::Space("default".into()), format!("{base}/filters"));
    let check = |blocked: bool| {
        let result = hits.wait("/checked?");
        assert_eq!(result, if blocked { "/checked?001-001" } else { "/checked?111-111" });
        assert_eq!(hits.count("/ads/targeted"), usize::from(!blocked));
        assert_eq!(hits.count("/analytics-collector"), usize::from(!blocked));
        hits.clear();
    };
    check(true);
    for (exceptions, blocked) in [(Some(vec!["127.0.0.1".into()]), false), (Some(vec![]), true), (None, false)] {
        host.engine.blocking("default", exceptions.as_deref(), false);
        host.send(Command::Reload);
        check(blocked);
    }
    drop(host);
    fs::remove_dir_all(root).unwrap();
}

#[test]
#[ignore = "requires sandboxed Chromium"]
fn chromium_popup_renders_accepts_input_and_closes_without_losing_the_opener() {
    let root = std::env::temp_dir().join(format!("superlab-popup-{}", std::process::id()));
    let site = Arc::new(Site::default());
    let base = site.serve();
    let mut host = Host::open(&root, Profile::Space("default".into()), format!("{base}/opener"));
    host.title("opener");
    host.click(30.);
    host.wait("live window", |event| matches!(event, Event::Window(2)));
    host.send(Command::Visible(false));
    host.engine.send(2, Command::Visible(true));
    host.engine.send(2, Command::Focus(true));
    host.wait(
        "popup pixels",
        |event| matches!(event, Event::Frame(frame) if frame.pixels.pixel(350,200).is_some_and(|p| p.red()==0x14)),
    );
    host.press(2, 25., 30.);
    host.wait("window closed", |event| matches!(event, Event::Closed));
    host.send(Command::Visible(true));
    host.wait("opener callback", |e| {
        matches!(e, Event::State { url, title, loading:false, .. }
        if url == &format!("{base}/received") && title == "received")
    });
    drop(host);
    fs::remove_dir_all(root).unwrap();
}

#[test]
#[ignore = "requires sandboxed Chromium"]
fn chromium_theme() {
    let root = std::env::temp_dir().join(format!("superlab-theme-{}", std::process::id()));
    assert!(!root.exists());
    let base = Arc::new(Site::default()).serve();
    let mut host = Host::new(&root);
    let viewport = Viewport { width: 420, height: 270, scale: 1.0 };
    host.engine.set_browser_dark(true);
    host.engine.open(1, Profile::Space("web".into()), format!("{base}/scheme"), viewport);
    // The background follows CSS. The marker changes only on matchMedia events.
    let colors = |event: &Event| {
        let Event::Frame(Frame { pixels: pix, .. }) = event else { return None };
        Some((pix.pixel(400, 250)?.red(), pix.pixel(50, 50)?.red()))
    };
    let dark = (0x13, 255);
    let first_dark_frame = |e: &Event| {
        let Event::Frame(Frame { pixels: pix, .. }) = e else { return false };
        let rgba = |x, y| {
            let px = pix.pixel(x, y).unwrap();
            [px.red(), px.green(), px.blue(), px.alpha()]
        };
        // The marker must be in the first frame, including on a fresh compositor.
        assert_eq!(rgba(15, 15), [0xa3, 0x6b, 0xc9, 255]);
        assert_eq!(rgba(400, 250), [0x13, 0x24, 0x38, 255]);
        assert_eq!(rgba(50, 50), [255; 4]);
        true
    };
    host.title("dark");
    host.wait("first authored dark frame", first_dark_frame);
    host.engine.set_browser_dark(false);
    host.wait("authored light", |e| colors(e) == Some((0xf1, 0x44)));
    host.pending.clear();
    host.send(Command::Visible(false));
    host.engine.set_browser_dark(true);
    host.send(Command::Visible(true));
    host.wait("resumed dark", |e| colors(e) == Some(dark));
    host.pending.clear();
    host.send(Command::Restart);
    host.title("dark");
    host.wait("restarted dark", first_dark_frame);

    host.send(Command::Navigate(format!("{base}/plain")));
    host.title("plain");
    host.wait("plain dark with readable text", |e| {
        matches!(e, Event::Frame(Frame { pixels: pix, .. }) if pix.pixel(400, 250).unwrap().red() < 64
            && pix.pixels().iter().any(|p| p.red() > 190))
    });
    host.pending.clear();
    host.engine.set_browser_dark(false);
    host.wait("plain light", |e| {
        matches!(e, Event::Frame(Frame { pixels: pix, .. }) if pix.pixel(400, 250).unwrap().red() == 255
            && pix.pixels().iter().any(|p| p.red() < 64))
    });
    host.pending.clear();
    host.engine.set_browser_dark(true);
    host.send(Command::Navigate(format!("{base}/light")));
    host.title("light");
    host.wait("explicit light opt-out", |e| colors(e) == Some((255, 255)));
    drop(host);
    let mut empty = Host::open(&root, Profile::Space("web".into()), format!("{base}/outside"));
    empty.title("outside");
    empty.wait("blank document surface", |e| colors(e) == Some((255, 255)));
    drop(empty);
    fs::remove_dir_all(root).unwrap();
}

#[test]
#[ignore = "requires sandboxed Chromium"]
fn chromium_t3_palette() {
    use t3_theme::{Colors, Palette};
    let root = std::env::temp_dir().join(format!("superlab-palette-{}", std::process::id()));
    assert!(!root.exists());
    let site = Arc::new(Site::default());
    let base = site.serve();
    let mut host = Host::open(&root, Profile::T3(base.clone()), format!("{base}/palette"));
    host.title("palette");
    host.wait("palette frame", |e| matches!(e, Event::Frame(_)));
    let palette = |canvas| {
        let light =
            Colors { canvas: 0xfafafa, panel: 1, text: 2, accent: 3, border: 4, muted: 5, hover: 6, selected: 7 };
        Command::T3Palette(Palette { dark: Colors { canvas, ..light }, light })
    };
    host.send(palette(0x112233));
    host.send(Command::CheckSession);
    host.wait("session", |e| matches!(e, Event::Session { authenticated: true, .. }));
    Site::observed(&site.restored);
    host.click(20.);
    Site::observed(&site.unchanged);
    host.send(palette(0x112233));
    Site::observed(&site.installed);
    host.send(palette(0x123456));
    Site::observed(&site.preserved);
    drop(host);
    fs::remove_dir_all(root).unwrap();
}

// Run with a non-root account and an installed sandboxed Chromium. Uses only loopback.
#[test]
#[ignore = "requires sandboxed Chromium"]
fn chromium() {
    let root = std::env::temp_dir().join(format!("superlab-engine-{}", std::process::id()));
    assert!(!root.exists());
    let site = Arc::new(Site::default());
    let base = site.serve();
    let profiles = [
        ("web", Profile::Space("default".into())),
        ("other", Profile::Space("other".into())),
        ("t3", Profile::T3(base.clone())),
    ];
    for (name, profile) in &profiles {
        let mut host = Host::open(&root, profile.clone(), format!("{base}/{name}"));
        host.title("fresh");
        host.wait("paint", |event| {
            matches!(event, Event::Frame(Frame { pixels: pix, .. }) if pix.width()==420 && pix.height()==270 && pix.pixel(400,250).unwrap().red()==0x12)
        });
        if profile.origin().is_some() {
            host.send(Command::CheckSession);
            host.wait("isolated session", |e| {
                matches!(e,Event::Session{authenticated:false,one_time_token:true,environment_id}
                if environment_id.as_deref()==(*name=="t3").then_some("demo"))
            });
            site.redirect.store(true, SeqCst);
            host.send(Command::CheckSession);
            host.wait("redirect refusal", |e| matches!(e, Event::SessionError));
            site.redirect.store(false, SeqCst);
            host.click(180.);
            host.wait(
                "external link",
                |e| matches!(e,Event::Open(url) if url.starts_with("http://localhost:") && url.ends_with("/outside")),
            );
            host.send(Command::Pair(format!("{base}/pair#token=synthetic_pair_canary")));
            host.wait("pair", |e| matches!(e,Event::State{url,loading:false,..} if url.ends_with("/pair")));
            host.send(Command::CheckSession);
            host.wait("cookie", |e| matches!(e, Event::Session { authenticated: true, .. }));
            host.pending.clear();
            host.send(Command::Restart);
            host.wait(
                "clean origin",
                |e| matches!(e,Event::State{url,loading:false,back:false,..} if url == &format!("{base}/")),
            );
            host.wait("clean frame", |e| matches!(e, Event::Frame(_)));
            host.send(Command::Navigate(format!("{base}/logout")));
            host.wait("sign-out", |e| matches!(e, Event::SignedOut));
            site.redirect.store(true, SeqCst);
            host.send(Command::Pair(format!("{base}/pair#token=synthetic")));
            host.wait("pair redirect refusal", |e| matches!(e, Event::Error(error) if error == policy::DENIED));
            site.redirect.store(false, SeqCst);
        } else if *name == "web" {
            host.click(15.);
            for down in [true, false] {
                host.send(Command::Key {
                    key: "k".into(),
                    code: "KeyK".into(),
                    text: "k".into(),
                    modifiers: 0,
                    repeat: false,
                    down,
                });
            }
            host.send(Command::Text("at".into()));
            Site::observed(&site.typed);
            host.click(60.);
            host.wait("popup", |e| matches!(e,Event::Open(url) if url.ends_with("/outside")));
            host.click(100.);
            host.click(140.);
            Site::observed(&site.redirected);
            host.send(Command::Scroll { x: 200., y: 100., dx: 0., dy: 120., modifiers: 0 });
            Site::observed(&site.scrolled);
            host.send(Command::Navigate(format!("{base}/next")));
            host.wait(
                "history",
                |e| matches!(e,Event::State{back:true,loading:false,url,..} if url.ends_with("/next")),
            );
            host.send(Command::Back);
            host.wait("back", |e| matches!(e,Event::State{forward:true,loading:false,url,..} if url.ends_with("/web")));
            host.pending.clear();
            host.send(Command::Forward);
            host.title("next");
            host.send(Command::Resize(Viewport { width: 600, height: 360, scale: 1.5 }));
            host.wait("scale", |e| {
                matches!(e, Event::Frame(Frame { pixels: pix, .. }) if pix.width()==600 && pix.height()==360 && pix.pixel(550,330).unwrap().red()==0x44)
            });
            host.click(150.);
            Site::observed(&site.scaled);
            thread::sleep(Duration::from_millis(500));
            host.engine.drain();
            thread::sleep(Duration::from_millis(500));
            assert!(!host.engine.drain().iter().any(|(_, e)| matches!(e, Event::Frame(_))), "idle capture");
            host.send(Command::Visible(false));
            thread::sleep(Duration::from_millis(250));
            host.engine.drain();
            host.send(Command::Reload);
            thread::sleep(Duration::from_millis(350));
            assert!(!host.engine.drain().iter().any(|(_, e)| matches!(e, Event::Frame(_))));
            host.send(Command::Visible(true));
            host.pending.clear();
            host.wait("show", |e| matches!(e, Event::Frame(_)));
            host.pending.clear();
            host.send(Command::Restart);
            host.wait("restart", |e| matches!(e, Event::State { loading: true, .. }));
            host.title("next");
            host.wait(
                "resumed scaled frame",
                |e| matches!(e, Event::Frame(Frame { pixels: pix, .. }) if pix.width()==600 && pix.pixel(300,150).unwrap().red()==0x44),
            );
            for (width, height, scale) in [(420, 270, 1.), (615, 375, 1.5), (540, 300, 1.5), (400, 250, 1.)] {
                host.pending.clear();
                host.send(Command::Resize(Viewport { width, height, scale }));
                host.wait("resized frame", |e| {
                    matches!(e, Event::Frame(Frame { pixels: pix, .. }) if pix.width()==width && pix.height()==height
                        && pix.pixel(width-20,height-20).unwrap().red()==0x44)
                });
            }
        }
    }
    assert_eq!(site.pairs.load(SeqCst), 1);
    assert_eq!(site.outside.load(SeqCst), 0);
    for (name, profile) in profiles {
        let app = profile.origin().is_some();
        let mut host = Host::open(&root, profile, format!("{base}/{name}"));
        host.title(name);
        if app {
            host.send(Command::CheckSession);
            host.wait("durable session", |e| matches!(e, Event::Session { authenticated: true, .. }));
        }
    }
    check_history(&root);
    fs::remove_dir_all(&root).unwrap();
}

#[test]
#[ignore = "requires sandboxed Chromium"]
fn chromium_preload_never_submits_a_write() {
    let root = std::env::temp_dir().join(format!("superlab-preload-{}", std::process::id()));
    let site = Arc::new(Site::default());
    let base = site.serve();
    let mut host = Host::new(&root);
    let viewport = Viewport { width: 420, height: 270, scale: 1. };
    host.engine.preload(1, Profile::T3(base.clone()), format!("{base}/preload"), viewport);
    Site::observed(&site.settled);
    host.wait("warm page survived the blocked write", |event| matches!(event, Event::Frame(_)));
    assert!(!host.pending.iter().any(|e| matches!(e, Event::Error(_))));
    assert_eq!(site.clicks.load(SeqCst), 0);
    host.send(Command::Visible(true));
    host.send(Command::Reload);
    let start = Instant::now();
    while site.clicks.load(SeqCst) == 0 {
        assert!(start.elapsed() < Duration::from_secs(10));
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(site.clicks.load(SeqCst), 1);
    drop(host);
    fs::remove_dir_all(root).unwrap();
}

#[test]
#[ignore = "requires sandboxed Chromium"]
fn chromium_preload_normalizes_logout() {
    let root = std::env::temp_dir().join(format!("superlab-logout-{}", std::process::id()));
    let site = Arc::new(Site::default());
    let base = site.serve();
    let host = Host::new(&root);
    let viewport = Viewport { width: 420, height: 270, scale: 1. };
    host.engine.preload(1, Profile::T3(base.clone()), format!("{base}/guard"), viewport);
    Site::observed(&site.settled);
    assert_eq!(site.outside.load(SeqCst), 0);
    drop(host);
    fs::remove_dir_all(root).unwrap();
}

#[test]
#[ignore = "requires sandboxed Chromium"]
fn chromium_preload_does_not_block_a_sibling_or_space_post() {
    let root = std::env::temp_dir().join(format!("superlab-sibling-{}", std::process::id()));
    let site = Arc::new(Site::default());
    let base = site.serve();
    let mut host = Host::new(&root);
    let viewport = Viewport { width: 420, height: 270, scale: 1. };
    host.engine.preload(1, Profile::T3(base.clone()), format!("{base}/plain"), viewport);
    host.wait("preloaded page", |e| matches!(e, Event::Frame(_)));
    for (id, profile) in [(2, Profile::T3(base.clone())), (3, Profile::Space("browser".into()))] {
        host.engine.open(id, profile, format!("{base}/preload"), viewport);
        let start = Instant::now();
        while site.clicks.load(SeqCst) < id as usize - 1 {
            assert!(start.elapsed() < Duration::from_secs(5), "blocked POST for tab {id}");
            thread::sleep(Duration::from_millis(20));
        }
    }
    drop(host);
    fs::remove_dir_all(root).unwrap();
}

#[test]
#[ignore = "requires sandboxed Chromium"]
fn chromium_pair_links() {
    let root = std::env::temp_dir().join(format!("superlab-links-{}", std::process::id()));
    assert!(!root.exists());
    let site = Arc::new(Site::default());
    site.login.store(true, SeqCst);
    let base = site.serve();
    let mut host = Host::open(&root, Profile::T3(base.clone()), format!("{base}/"));
    host.wait("clean landing", |e| matches!(e,Event::State{url,loading:false,..} if url.ends_with("/pair")));
    host.wait("landing frame", |e| matches!(e, Event::Frame(_)));
    let landings = site.landings.load(SeqCst);
    for i in 0..7 {
        host.pending.clear();
        let count = site.clicks.load(SeqCst);
        site.redirected.store(false, SeqCst);
        host.click(15. + i as f64 * 30.);
        let start = Instant::now();
        while site.clicks.load(SeqCst) == count {
            assert!(start.elapsed() < Duration::from_secs(5), "missing click {i}");
            thread::sleep(Duration::from_millis(20));
        }
        if matches!(i, 3 | 4) {
            Site::observed(&site.redirected);
            host.wait("blocked redirect settled", |e| matches!(e, Event::State { loading: false, .. }));
        }
        host.send(Command::CheckSession);
        host.wait("signed-out session", |e| matches!(e, Event::Session { authenticated: false, .. }));
        assert!(!host.pending.iter().any(|e| matches!(e, Event::Open(_))));
        assert_eq!(site.landings.load(SeqCst), landings);
        assert_eq!(site.pairs.load(SeqCst), 0);
        assert_eq!(site.outside.load(SeqCst), 0);
    }
    drop(host);
    check_history(&root);
    fs::remove_dir_all(&root).unwrap();
}

// Only scan the synthetic profiles created by this test.
fn check_history(path: &std::path::Path) {
    let marker = "synthetic_pair_canary";
    let wide: Vec<_> = marker.encode_utf16().flat_map(u16::to_le_bytes).collect();
    for entry in fs::read_dir(path).unwrap() {
        let entry = entry.unwrap();
        let kind = entry.file_type().unwrap();
        let path = entry.path();
        if kind.is_dir() {
            check_history(&path);
        } else if kind.is_file() {
            let data = fs::read(path).unwrap();
            for needle in [marker.as_bytes(), &wide] {
                assert!(!data.windows(needle.len()).any(|w| w == needle), "pairing link persisted");
            }
        }
    }
}

/// Loopback pages for the extension fixture. Records every request path.
#[derive(Default)]
struct Hits(Mutex<Vec<String>>);

impl Hits {
    fn serve(self: &Arc<Self>) -> String {
        let server = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let url = format!("http://{}", server.local_addr().unwrap());
        let hits = self.clone();
        thread::spawn(move || {
            for mut stream in server.incoming().flatten() {
                let hits = hits.clone();
                thread::spawn(move || {
                    let mut line = String::new();
                    let mut input = BufReader::new(&mut stream);
                    if input.read_line(&mut line).is_err() {
                        return;
                    }
                    for header in input.lines().map_while(std::result::Result::ok) {
                        if header.is_empty() {
                            break;
                        }
                    }
                    let path = line.split_whitespace().nth(1).unwrap_or("/").to_owned();
                    hits.0.lock().unwrap().push(path.clone());
                    let body = if path == "/form" {
                        r#"<title>form</title><style>body{margin:0}textarea{display:block;width:300px;height:80px}</style>
                        <textarea id="ta" onfocus="fetch('/focused?'+document.hasFocus())" oninput="fetch('/value?'+encodeURIComponent(this.value))"></textarea>
                        <div id="d" style="height:60px">copy me</div>
                        <script>
                        addEventListener('textInput', e => { if (e.target === document.body) fetch('/leak?' + encodeURIComponent(e.data)); }, true);
                        addEventListener('paste', e => { const f = e.clipboardData.files[0];
                            fetch('/paste?' + [e.isTrusted, f ? f.type + ':' + f.size : 'none'].join(',')); });
                        </script>"#
                    } else if path == "/filters" {
                        r#"<!doctype html><title>starting</title>
                        <div id="cookie-banner">Cookie notice</div><div class="ad-slot">Ad</div>
                        <div id="article">Content</div><script>
                        setTimeout(async () => {
                            const visible=[...document.querySelectorAll('div')].map(el=>+!!el.offsetWidth);
                            const requests=await Promise.all(['/ads/targeted','/analytics-collector','/article']
                                .map(url=>fetch(url).then(()=>1,()=>0)));
                            fetch('/checked?'+visible.join('')+'-'+requests.join(''));
                        },750);
                        </script>"#
                    } else if path == "/dictation" {
                        DICTATION
                    } else if path == "/pointer" {
                        POINTER
                    } else if path == "/stall" {
                        STALL
                    } else if path == "/long" {
                        r#"<title>long</title><body style="margin:0;font:16px sans-serif">
                        <script>for (let i = 0; i < 400; i++) document.write('<p>Line ' + i + ' of a long document with some text to rasterize.</p>')</script>"#
                    } else {
                        "<title>page</title><p>hello</p>"
                    };
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                });
            }
        });
        url
    }

    #[track_caller]
    fn wait(&self, prefix: &str) -> String {
        let start = Instant::now();
        loop {
            if let Some(hit) = self.0.lock().unwrap().iter().find(|h| h.starts_with(prefix)) {
                return hit.clone();
            }
            assert!(start.elapsed() < Duration::from_secs(15), "{prefix} not requested");
            thread::sleep(Duration::from_millis(20));
        }
    }

    fn count(&self, prefix: &str) -> usize {
        self.0.lock().unwrap().iter().filter(|h| h.starts_with(prefix)).count()
    }

    fn clear(&self) {
        self.0.lock().unwrap().clear();
    }
}

fn fixture(dir: &std::path::Path) {
    fs::create_dir_all(dir).unwrap();
    for (name, body) in [
        (
            "manifest.json",
            r#"{"manifest_version":3,"name":"__MSG_name__","default_locale":"en","version":"1.2.3",
            "action":{"default_popup":"popup.html"},"background":{"service_worker":"sw.js"},
            "options_page":"options.html","permissions":["storage"],"host_permissions":["http://127.0.0.1/*"],
            "content_scripts":[{"matches":["http://127.0.0.1/*","http://localhost/*"],"js":["content.js"]}]}"#,
        ),
        ("_locales/en/messages.json", r#"{"name":{"message":"Superlab Fixture"}}"#),
        ("sw.js", "chrome.runtime.onInstalled.addListener(() => chrome.tabs.create({ url: 'options.html' }));"),
        (
            "content.js",
            "chrome.storage.local.get({ runs: 0 }, ({ runs }) => { chrome.storage.local.set({ runs: runs + 1 }); fetch('/content?runs=' + (runs + 1)); });",
        ),
        (
            "popup.html",
            r#"<!doctype html><body style="margin:0"><button id="b" style="width:240px;height:90px;background:#2b6">Mark</button><script src="popup.js"></script>"#,
        ),
        (
            "popup.js",
            "chrome.tabs.query({ active: true, currentWindow: true }, ([tab]) => { const origin = new URL(tab.url).origin; \
             fetch(origin + '/popup?tab=' + encodeURIComponent(tab.url)); \
             document.getElementById('b').onclick = () => fetch(origin + '/marked'); });",
        ),
        ("options.html", "<title>Fixture options</title>Options"),
    ] {
        let path = dir.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }
}

impl Host {
    fn extension(&mut self, label: &str, matches: impl Fn(&ExtensionEvent) -> bool) -> ExtensionEvent {
        let start = Instant::now();
        loop {
            let mut found = None;
            for (space, event) in self.engine.drain_extensions() {
                assert_eq!(space, "ext");
                if let ExtensionEvent::Error(error) = &event {
                    panic!("{label}: {error}");
                }
                if found.is_none() && matches(&event) {
                    found = Some(event);
                }
            }
            if let Some(event) = found {
                return event;
            }
            let timeout = Duration::from_secs(20).saturating_sub(start.elapsed());
            assert!(!timeout.is_zero(), "timeout waiting for {label}");
            let _ = self.wake.recv_timeout(timeout.min(Duration::from_millis(100)));
        }
    }

    fn event(&mut self, id: Id, label: &str, matches: impl Fn(&Event) -> bool) {
        let start = Instant::now();
        loop {
            for (tab, e) in self.engine.drain() {
                if tab == id && matches(&e) {
                    return;
                }
                if let Event::Error(error) = e {
                    panic!("{label}: {error}");
                }
            }
            let timeout = Duration::from_secs(20).saturating_sub(start.elapsed());
            assert!(!timeout.is_zero(), "timeout waiting for {label}");
            let _ = self.wake.recv_timeout(timeout.min(Duration::from_millis(100)));
        }
    }

    fn press(&self, id: Id, x: f64, y: f64) {
        for down in [true, false] {
            self.engine.send(id, Command::Button { x, y, button: 0, down, count: 1, modifiers: 0 });
        }
    }
}

fn percentile(samples: &mut [Duration], p: usize) -> Duration {
    samples.sort();
    samples[(samples.len() * p / 100).min(samples.len() - 1)]
}

const POINTER: &str = r#"<title>pointer</title><style>
    body{margin:0;font:20px sans-serif;height:3000px} div,p,a,input{display:block;margin:0;height:40px;box-sizing:border-box}
    #h { background: rgb(0, 0, 255) }
    @media (hover: hover) and (pointer: fine) { #h:hover { background: rgb(255, 0, 0) } }
    </style><div id="h">hover</div>
    <a href="x">link</a><p>plain text here</p><p style="user-select:none">unselectable</p>
    <div style="cursor:url(missing.png) 2 2, grab"></div><div id="s"></div><input id="k1"><input id="k2">
    <p style="pointer-events:none">inert text here</p>
    <script>
    document.getElementById('s').attachShadow({mode: 'open'}).innerHTML =
        '<span style="display:block;height:40px;cursor:help">shadow</span>';
    fetch('/binding?' + typeof globalThis.superlabCursor + typeof globalThis.superlabCursorObserved);
    addEventListener('keypress', e => fetch('/keypress?' + encodeURIComponent(e.key)));
    addEventListener('keyup', e => fetch('/keyup?' + e.key + ',' + [e.altKey, e.ctrlKey, e.metaKey, e.shiftKey].map(Number).join('')));
    document.getElementById('k2').onfocus = () => k1.value && fetch('/tabbed?' + k1.value);
    const log = [];
    fetch('/media?' + matchMedia('(hover: hover) and (pointer: fine)').matches);
    addEventListener('mousemove', e => log.push('m' + e.clientX));
    addEventListener('mousedown', e => log.push('d' + e.clientX));
    addEventListener('mouseup', e => fetch('/order?' + log.concat('u' + e.clientX).join('.')));
    addEventListener('mouseup', e => fetch('/up?' + e.clientX + ',' + e.clientY + ',' + e.buttons));
    addEventListener('mousedown', () => getSelection().removeAllRanges());
    addEventListener('mouseup', e => e.clientY < 120 && fetch('/selected?' + e.button + encodeURIComponent(getSelection())));
    let timer;
    onscroll = () => { clearTimeout(timer); timer = setTimeout(() => fetch('/scrolled?' + scrollY), 300); };
    </script>"#;

const STALL: &str = r#"<title>stall</title><style>
    body{margin:0;font:20px sans-serif} div,p,button{display:block;margin:0;height:40px;width:300px}
    </style><div id="d" draggable="true" style="background:#456">drag</div><p>select this text right here</p>
    <button onclick="const t = Date.now() + 2000; while (Date.now() < t) {}">busy</button>
    <script>
    let x = -1;
    addEventListener('mousemove', e => x = e.clientX);
    addEventListener('dragstart', () => fetch('/dragstart'));
    setInterval(() => fetch('/at?' + x + '.'), 50);
    </script>"#;

// A move or wheel event that Chromium leaves unanswered would hold back every later one.
#[test]
#[ignore = "requires sandboxed Chromium"]
fn chromium_input_never_stalls() {
    let root = std::env::temp_dir().join(format!("superlab-stall-{}", std::process::id()));
    let hits = Arc::new(Hits::default());
    let base = hits.serve();
    let mut host = Host::new(&root);
    let viewport = Viewport { width: 400, height: 300, scale: 1.0 };
    host.engine.open(1, Profile::Space("stall".into()), format!("{base}/stall"), viewport);
    host.title("stall");
    let moved = |host: &Host, x: u32| {
        let started = Instant::now();
        host.send(Command::Move { x: f64::from(x), y: 250., modifiers: 0 });
        hits.wait(&format!("/at?{x}."));
        eprintln!("move to {x} seen after {:?}", started.elapsed());
    };
    moved(&host, 300);
    let drag = |from: (f64, f64), to: f64| {
        host.send(Command::Button { x: from.0, y: from.1, button: 0, down: true, count: 1, modifiers: 0 });
        for step in 1..=20 {
            let x = from.0 + (to - from.0) * f64::from(step) / 20.;
            host.send(Command::Move { x, y: from.1, modifiers: 0 });
            thread::sleep(Duration::from_millis(10));
        }
        host.send(Command::Button { x: to, y: from.1, button: 0, down: false, count: 1, modifiers: 0 });
    };
    // An HTML5 drag, then a text selection drag.
    drag((20., 20.), 200.);
    moved(&host, 301);
    eprintln!("dragstart seen: {}", hits.count("/dragstart") > 0);
    drag((5., 60.), 250.);
    moved(&host, 302);
    // A renderer busy for 2 s.
    host.press(1, 20., 100.);
    for x in 100..200 {
        host.send(Command::Move { x: f64::from(x), y: 250., modifiers: 0 });
    }
    moved(&host, 303);
    // Navigation and restart while a move is in flight.
    host.send(Command::Move { x: 10., y: 250., modifiers: 0 });
    host.send(Command::Navigate(format!("{base}/stall")));
    host.wait("navigated", |e| matches!(e, Event::State { loading: false, .. }));
    moved(&host, 304);
    host.send(Command::Move { x: 11., y: 250., modifiers: 0 });
    host.send(Command::Restart);
    host.wait("restarted", |e| matches!(e, Event::State { loading: true, .. }));
    host.title("stall");
    moved(&host, 305);
    drop(host);
    fs::remove_dir_all(root).unwrap();
}

// Pointer input in order and without lost positions or wheel deltas, hover styles for a mouse,
// and the cursor the page shows under the pointer.
#[test]
#[ignore = "requires sandboxed Chromium"]
fn chromium_input() {
    let root = std::env::temp_dir().join(format!("superlab-input-{}", std::process::id()));
    let hits = Arc::new(Hits::default());
    let base = hits.serve();
    let mut host = Host::new(&root);
    host.engine.open(
        1,
        Profile::Space("input".into()),
        format!("{base}/pointer"),
        Viewport { width: 400, height: 400, scale: 1.0 },
    );
    host.title("pointer");
    host.wait("first frame", |e| matches!(e, Event::Frame(_)));
    assert_eq!(hits.wait("/media?"), "/media?true");
    for x in 1..=200 {
        host.send(Command::Move { x: f64::from(x), y: 300., modifiers: 0 });
    }
    for down in [true, false] {
        let x = if down { 250. } else { 251. };
        host.send(Command::Button { x, y: 300., button: 0, down, count: 1, modifiers: 0 });
    }
    let order = hits.wait("/order?");
    let events: Vec<_> = order["/order?".len()..].split('.').collect();
    let moves: Vec<u32> = events.iter().filter_map(|e| e.strip_prefix('m')?.parse().ok()).collect();
    assert!(moves.windows(2).all(|w| w[0] < w[1]) && moves.last() == Some(&200), "{order}");
    assert_eq!(events[events.len() - 2..], ["d250", "u251"], "{order}");
    host.send(Command::Move { x: 20., y: 20., modifiers: 0 });
    host.wait("hover", |e| matches!(e, Event::Frame(frame) if frame.pixels.pixel(20, 20).unwrap().red() == 255));
    assert_eq!(hits.wait("/binding?"), "/binding?undefinedundefined");
    use winit::window::CursorIcon;
    for (y, cursor) in [
        (60., CursorIcon::Pointer),
        (100., CursorIcon::Text),
        (140., CursorIcon::Default),
        (180., CursorIcon::Grab),
        (220., CursorIcon::Help),
        (260., CursorIcon::Text),
        (340., CursorIcon::Default),
    ] {
        host.pending.clear();
        host.send(Command::Move { x: 20., y, modifiers: 0 });
        host.wait("cursor", |e| matches!(e, Event::Cursor(icon) if *icon == cursor));
    }
    // A move with the left button held selects text. The middle and right buttons select nothing.
    for button in 0..3 {
        host.send(Command::Button { x: 0., y: 100., button, down: true, count: 1, modifiers: 0 });
        for x in 1..=10 {
            host.send(Command::Move { x: f64::from(x * 10), y: 100., modifiers: 0 });
            thread::sleep(Duration::from_millis(20));
        }
        host.send(Command::Button { x: 100., y: 100., button, down: false, count: 1, modifiers: 0 });
        let hit = hits.wait(&format!("/selected?{button}"));
        assert_eq!(hit.contains("plain"), button == 0, "{hit}");
    }
    // Only printable keys and Enter type. Tab still moves focus without a keypress.
    host.send(Command::Focus(true));
    host.press(1, 20., 260.);
    for (key, code, text) in [("Escape", "Escape", "\u{1b}"), ("a", "KeyA", "a"), ("Tab", "Tab", "\t")] {
        for down in [true, false] {
            let (key, code, text) = (key.into(), code.into(), text.into());
            host.send(Command::Key { key, code, text, down, repeat: false, modifiers: 0 });
        }
    }
    assert_eq!(hits.wait("/tabbed?"), "/tabbed?a");
    thread::sleep(Duration::from_millis(200));
    assert_eq!(hits.count("/keypress?"), 1);
    hits.wait("/keypress?a");
    for _ in 0..5 {
        host.send(Command::Scroll { x: 200., y: 200., dx: 0., dy: 120., modifiers: 0 });
    }
    hits.wait("/scrolled?600");
    let (reply, scroll) = mpsc::channel();
    let url = format!("{base}/pointer");
    host.send(Command::ReadScroll { url: url.clone(), until: Instant::now() + Duration::from_secs(2), reply });
    assert_eq!(scroll.recv_timeout(Duration::from_secs(2)).unwrap(), [0, 600]);
    host.send(Command::RestoreScroll(url, [0, 375]));
    hits.wait("/scrolled?375");
    // A page that loses focus with a button held is told of the release, where the pointer was.
    let ups = hits.count("/up?");
    host.send(Command::Button { x: 300., y: 30., button: 0, down: true, count: 1, modifiers: 0 });
    host.send(Command::Move { x: 310., y: 35., modifiers: 0 });
    host.send(Command::Focus(false));
    hits.wait("/up?310,35,0");
    host.send(Command::Move { x: 320., y: 35., modifiers: 0 });
    thread::sleep(Duration::from_millis(200));
    assert_eq!(hits.count("/up?"), ups + 1);
    // The same for keys it holds, newest first. The user's own releases come later and are not repeated.
    let key = |key: &str, code: &str, down, modifiers| Command::Key {
        key: key.into(),
        code: code.into(),
        text: String::new(),
        down,
        repeat: false,
        modifiers,
    };
    host.send(Command::Focus(true));
    host.send(key("Control", "ControlLeft", true, 2));
    host.send(key("Shift", "ShiftLeft", true, 10));
    host.send(Command::Focus(false));
    hits.wait("/keyup?Shift,0100");
    hits.wait("/keyup?Control,0000");
    host.send(key("Shift", "ShiftLeft", false, 2));
    host.send(key("Control", "ControlLeft", false, 0));
    host.send(Command::Focus(true));
    host.send(key("Alt", "AltLeft", true, 1));
    host.send(Command::Visible(false));
    hits.wait("/keyup?Alt,0000");
    host.send(key("Alt", "AltLeft", false, 0));
    host.send(key("a", "KeyA", true, 0));
    host.send(key("a", "KeyA", false, 0));
    hits.wait("/keyup?a,0000");
    for held in ["Shift", "Control", "Alt"] {
        assert_eq!(hits.count(&format!("/keyup?{held},")), 1, "{held}");
    }
    drop(host);
    fs::remove_dir_all(root).unwrap();
}

// Command to first changed frame at desktop size. Prints medians and 90th percentiles.
#[test]
#[ignore = "requires sandboxed Chromium"]
fn chromium_latency() {
    let root = std::env::temp_dir().join(format!("superlab-latency-{}", std::process::id()));
    let hits = Arc::new(Hits::default());
    let base = hits.serve();
    let (width, height) = (1920, 1080);
    let viewport = Viewport { width, height, scale: 1.0 };
    let mut host = Host::new(&root);
    host.engine.open(1, Profile::Space("perf".into()), format!("{base}/form"), viewport);
    host.title("form");
    host.wait("first frame", |e| matches!(e, Event::Frame(_)));
    host.send(Command::Focus(true));
    host.press(1, 20., 20.);
    hits.wait("/focused");
    thread::sleep(Duration::from_millis(300));
    host.engine.drain();
    let next_frame = |host: &mut Host, started: Instant| loop {
        for (_, e) in host.engine.drain() {
            if matches!(e, Event::Frame(_)) {
                return started.elapsed();
            }
        }
        assert!(started.elapsed() < Duration::from_secs(5), "no frame");
        let _ = host.wake.recv_timeout(Duration::from_millis(50));
    };
    let mut typed = Vec::new();
    for c in "the quick brown fox jumps over".chars() {
        let started = Instant::now();
        let text = c.to_string();
        for down in [true, false] {
            let (key, code) = (text.clone(), String::new());
            host.send(Command::Key { key, code, text: text.clone(), down, repeat: false, modifiers: 0 });
        }
        typed.push(next_frame(&mut host, started));
        thread::sleep(Duration::from_millis(60));
    }
    let mut scrolled = Vec::new();
    host.send(Command::Navigate(format!("{base}/long")));
    host.title("long");
    thread::sleep(Duration::from_millis(300));
    host.engine.drain();
    for _ in 0..15 {
        let started = Instant::now();
        host.send(Command::Scroll { x: 400., y: 400., dx: 0., dy: 120., modifiers: 0 });
        scrolled.push(next_frame(&mut host, started));
        thread::sleep(Duration::from_millis(80));
    }
    let (mut shown, mut resized) = (Vec::new(), Vec::new());
    for i in 0..8 {
        host.send(Command::Visible(false));
        thread::sleep(Duration::from_millis(100));
        host.engine.drain();
        let started = Instant::now();
        host.send(Command::Visible(true));
        shown.push(next_frame(&mut host, started));
        let size = if i % 2 == 0 { (1600, 900) } else { (width, height) };
        let started = Instant::now();
        host.send(Command::Resize(Viewport { width: size.0, height: size.1, scale: 1.0 }));
        loop {
            let at = next_frame(&mut host, started);
            if host.engine.drain().is_empty() {
                resized.push(at);
                break;
            }
        }
        thread::sleep(Duration::from_millis(100));
    }
    for (name, samples) in
        [("type", &mut typed), ("scroll", &mut scrolled), ("show", &mut shown), ("resize", &mut resized)]
    {
        eprintln!("{name}: median {:?} p90 {:?} n={}", percentile(samples, 50), percentile(samples, 90), samples.len());
    }
    drop(host);
    fs::remove_dir_all(root).unwrap();
}

// Installs a real Web Store package saved by webstore::live_web_store_package, offline.
#[test]
#[ignore = "requires sandboxed Chromium and a saved Web Store package"]
fn chromium_web_store() {
    let package = fs::read(std::env::var_os("SUPERLAB_WEBSTORE_CRX").expect("SUPERLAB_WEBSTORE_CRX")).unwrap();
    *webstore::tests::PACKAGE.lock().unwrap() = Some(package);
    let id = webstore::tests::LIVE;
    let root = std::env::temp_dir().join(format!("superlab-webstore-{}", std::process::id()));
    assert!(!root.exists());
    let viewport = Viewport { width: 420, height: 270, scale: 1.0 };
    let page = format!("chrome-extension://{id}/manifest.json");
    let mut host = Host::new(&root);
    let started = Instant::now();
    let stored = |e: &ExtensionEvent| matches!(e, ExtensionEvent::StoreResult { id: i, result: Ok(()) } if i == id);
    let listed = |e: &ExtensionEvent| matches!(e, ExtensionEvent::List(list) if list.iter().any(|e| e.id == id && e.store && e.enabled));
    let review = |host: &mut Host| {
        let event = host.extension("review", |e| matches!(e, ExtensionEvent::Review { .. }));
        let ExtensionEvent::Review { token, extension } = event else { unreachable!() };
        assert!(extension.id == id && extension.store && !extension.hosts.is_empty());
        (token, extension)
    };
    host.engine.extensions("ext", ExtensionRequest::InstallStore("bad".into()));
    host.extension("refused", |e| matches!(e, ExtensionEvent::StoreResult { id, result: Err(_) } if id == "bad"));
    host.engine.extensions("ext", ExtensionRequest::InstallStore(id.into()));
    let (token, extension) = review(&mut host);
    eprintln!("verified and staged {:?}: {:?} {:?}", started.elapsed(), extension.permissions, extension.hosts);
    assert!(extension.enabled);
    host.engine.extensions("ext", ExtensionRequest::Review { token, allow: true });
    host.extension("store install", stored);
    eprintln!("verified install {:?}", started.elapsed());
    host.engine.extensions("ext", ExtensionRequest::Refresh);
    host.extension("listed", listed);
    // A declined update keeps the installed copy.
    host.engine.extensions("ext", ExtensionRequest::InstallStore(id.into()));
    let (token, _) = review(&mut host);
    host.engine.extensions("ext", ExtensionRequest::Review { token, allow: false });
    host.extension("declined update", |e| matches!(e, ExtensionEvent::StoreResult { result: Err(CANCELED), .. }));
    // An update of a disabled extension keeps it disabled. Enabling then runs the new copy.
    host.engine.extensions("ext", ExtensionRequest::Enable(id.into(), false));
    host.extension(
        "disabled",
        |e| matches!(e, ExtensionEvent::List(list) if list.iter().any(|e| e.id == id && !e.enabled)),
    );
    host.engine.extensions("ext", ExtensionRequest::InstallStore(id.into()));
    let (token, extension) = review(&mut host);
    assert!(!extension.enabled);
    host.engine.extensions("ext", ExtensionRequest::Review { token, allow: true });
    host.extension("store update", stored);
    host.engine.extensions("ext", ExtensionRequest::Refresh);
    host.extension(
        "still disabled",
        |e| matches!(e, ExtensionEvent::List(list) if list.iter().any(|e| e.id == id && !e.enabled)),
    );
    host.engine.extensions("ext", ExtensionRequest::Enable(id.into(), true));
    host.extension("enabled after update", listed);
    // An unanswered review is deleted when the Space's engine stops.
    host.engine.extensions("ext", ExtensionRequest::InstallStore(id.into()));
    review(&mut host);
    host.engine.open(1, Profile::Space("ext".into()), page.clone(), viewport);
    host.event(1, "extension page", |e| matches!(e, Event::State { url, loading: false, .. } if *url == page));
    drop(host);
    let copies = root.join("chromium-v1").join(Profile::Space("ext".into()).partition()).join("extensions/store");
    let names: Vec<_> = fs::read_dir(copies).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(names, [id], "unanswered review left behind");
    let mut host = Host::new(&root);
    let started = Instant::now();
    host.engine.open(1, Profile::Space("ext".into()), page.clone(), viewport);
    host.event(1, "after restart", |e| matches!(e, Event::State { url, loading: false, .. } if *url == page));
    eprintln!("restart with the extension loaded {:?}", started.elapsed());
    host.engine.extensions("ext", ExtensionRequest::Remove(id.into()));
    host.extension("removed", |e| matches!(e, ExtensionEvent::List(list) if list.is_empty()));
    drop(host);
    *webstore::tests::PACKAGE.lock().unwrap() = None;
    fs::remove_dir_all(root).unwrap();
}

fn listed(event: &ExtensionEvent) -> Option<&Extension> {
    let ExtensionEvent::List(list) = event else { return None };
    list.iter().find(|e| e.name == "Superlab Fixture")
}

// Run with a non-root account and an installed sandboxed Chromium. Uses only loopback.
#[test]
#[ignore = "requires sandboxed Chromium"]
fn chromium_extensions() {
    let root = std::env::temp_dir().join(format!("superlab-extensions-{}", std::process::id()));
    assert!(!root.exists());
    std::os::unix::fs::DirBuilderExt::mode(&mut fs::DirBuilder::new(), 0o700).create(&root).unwrap();
    let source = root.join("fixture");
    fixture(&source);
    let hits = Arc::new(Hits::default());
    let base = hits.serve();
    let viewport = Viewport { width: 420, height: 270, scale: 1.0 };
    let space = || Profile::Space("ext".into());

    let mut host = Host::new(&root);
    host.engine.open(1, space(), format!("{base}/page"), viewport);
    host.title("page");
    assert_eq!(hits.count("/content"), 0, "nothing installed yet");
    // Each install shows its exact copy for approval first. A declined copy is deleted unseen by Chromium.
    let local = root.join("chromium-v1").join(space().partition()).join("extensions/local");
    let review = |host: &mut Host| {
        let event = host.extension("review", |e| matches!(e, ExtensionEvent::Review { .. }));
        let ExtensionEvent::Review { token, extension } = event else { unreachable!() };
        (token, extension)
    };
    host.engine.extensions("ext", ExtensionRequest::InstallFolder(source.clone()));
    let (token, _) = review(&mut host);
    host.engine.extensions("ext", ExtensionRequest::Review { token, allow: false });
    host.engine.extensions("ext", ExtensionRequest::Refresh);
    host.extension("declined", |e| matches!(e, ExtensionEvent::List(list) if list.is_empty()));
    assert_eq!(fs::read_dir(&local).unwrap().count(), 0, "declined copy left behind");
    host.engine.extensions("ext", ExtensionRequest::InstallFolder(source.clone()));
    let (token, fixture) = review(&mut host);
    assert_eq!((fixture.name.as_str(), fixture.version.as_str()), ("Superlab Fixture", "1.2.3"));
    assert!(fixture.enabled && fixture.action && fixture.options && !fixture.store);
    assert_eq!(fixture.permissions, ["storage"]);
    assert_eq!(fixture.hosts, ["http://127.0.0.1/*", "http://localhost/*"]);
    thread::sleep(Duration::from_millis(300));
    assert_eq!(hits.count("/content"), 0, "an unapproved extension ran");
    // A stale token does nothing.
    host.engine.extensions("ext", ExtensionRequest::Review { token: token + 1000, allow: true });
    host.engine.extensions("ext", ExtensionRequest::Review { token, allow: true });
    let installed = host.extension("installed", |e| listed(e).is_some());
    assert_eq!(listed(&installed).unwrap().id, fixture.id, "reviewed ID differs from Chromium's");
    let id = fixture.id.clone();
    // onInstalled opens its options page. It must arrive as a native tab request.
    let options = format!("chrome-extension://{id}/options.html");
    host.extension("extension tab", |e| matches!(e, ExtensionEvent::Open(url) if *url == options));
    host.engine.open(3, space(), options.clone(), viewport);
    host.event(
        3,
        "options page",
        |e| matches!(e, Event::State { title, loading: false, .. } if title == "Fixture options"),
    );
    host.engine.send(3, Command::Close);

    host.send(Command::Navigate(format!("{base}/form")));
    hits.wait("/content?runs=1");
    host.title("form");
    // Paste only into a focused editable field.
    host.send(Command::Focus(true));
    host.press(1, 300., 120.);
    host.send(Command::Paste("SECRET".into()));
    thread::sleep(Duration::from_millis(500));
    assert_eq!(hits.count("/leak"), 0, "paste reached a non-editable element");
    assert_eq!(hits.count("/value"), 0);
    host.press(1, 20., 20.);
    eprintln!("focus {}", hits.wait("/focused"));
    host.send(Command::Paste("pasted text".into()));
    assert_eq!(hits.wait("/value"), "/value?pasted%20text");
    // A paste still checking its target when the page loses focus is dropped.
    host.send(Command::Paste("late".into()));
    host.send(Command::Focus(false));
    thread::sleep(Duration::from_millis(400));
    assert_eq!(hits.count("/value"), 1, "paste landed after focus left");
    host.send(Command::Focus(true));
    for down in [true, false] {
        let (key, code, text) = ("a".into(), "KeyA".into(), String::new());
        host.send(Command::Key { key, code, text, down, repeat: false, modifiers: 2 });
    }
    host.send(Command::Copy { cut: false });
    host.event(1, "copy", |e| matches!(e, Event::Copy(text) if text == "pasted text"));

    // A toolbar click opens the popup on this tab, sized by its content.
    let started = Instant::now();
    host.engine.extensions("ext", ExtensionRequest::Action { tab: 1, extension: id.clone(), popup: 2 });
    host.event(
        2,
        "popup frame",
        |e| matches!(e, Event::Frame(Frame { pixels: pix, .. }) if pix.width() == 240 && pix.height() >= 90),
    );
    eprintln!("popup first frame {:?}", started.elapsed());
    assert_eq!(
        hits.wait("/popup"),
        format!(
            "/popup?tab={}",
            url::form_urlencoded::byte_serialize(format!("{base}/form").as_bytes()).collect::<String>()
        )
    );
    host.press(2, 30., 30.);
    hits.wait("/marked");
    host.engine.send(2, Command::Close);
    // Each later click opens a fresh popup, as the native shell does after a dismissal.
    for round in 1..=6 {
        thread::sleep(Duration::from_millis(650));
        let popup = 100 + round as Id;
        let started = Instant::now();
        host.engine.extensions("ext", ExtensionRequest::Action { tab: 1, extension: id.clone(), popup });
        host.event(
            popup,
            "repeated popup",
            |e| matches!(e, Event::Frame(Frame { pixels: pix, .. }) if pix.width() == 240),
        );
        eprintln!("popup {round} first frame {:?}", started.elapsed());
        host.engine.send(popup, Command::Focus(true));
        host.press(popup, 30., 30.);
        while hits.count("/marked") <= round {
            assert!(started.elapsed() < Duration::from_secs(10), "popup {round} click");
            thread::sleep(Duration::from_millis(20));
        }
        host.engine.send(popup, Command::Close);
    }

    // A refused toggle must leave the list and saved state unchanged in both directions.
    let registry = root.join("chromium-v1").join(space().partition()).join("extensions/registry.json");
    let refuse_toggle = |host: &Host, current: bool| {
        super::extensions::REFUSE.store(true, std::sync::atomic::Ordering::Relaxed);
        host.engine.extensions("ext", ExtensionRequest::Enable(id.clone(), !current));
        let (started, mut refused, mut refreshed) = (Instant::now(), false, false);
        while !(refused && refreshed) {
            for (_, event) in host.engine.drain_extensions() {
                match (&event, listed(&event)) {
                    (ExtensionEvent::Error(_), _) => refused = true,
                    (_, Some(e)) => {
                        assert_eq!(e.enabled, current, "refused toggle changed the extension list");
                        refreshed = true;
                    }
                    _ => {}
                }
            }
            assert!(started.elapsed() < Duration::from_secs(20), "refused change not reported");
            let _ = host.wake.recv_timeout(Duration::from_millis(100));
        }
        assert!(fs::read_to_string(&registry).unwrap().contains(&format!(r#""enabled":{current}"#)));
    };
    refuse_toggle(&host, true);
    host.send(Command::Reload);
    hits.wait("/content?runs=2");

    host.engine.extensions("ext", ExtensionRequest::Enable(id.clone(), false));
    host.extension("disabled", |e| listed(e).is_some_and(|e| !e.enabled));
    refuse_toggle(&host, false);
    host.send(Command::Reload);
    host.title("form");
    thread::sleep(Duration::from_millis(400));
    assert_eq!(hits.count("/content"), 2, "disabled extension still ran");
    // Disabled state survives the Space's browser exiting with its last tab.
    host.send(Command::Close);
    thread::sleep(Duration::from_millis(300));
    host.engine.open(1, space(), format!("{base}/form"), viewport);
    host.title("form");
    thread::sleep(Duration::from_millis(400));
    assert_eq!(hits.count("/content"), 2, "disabled extension loaded again");
    host.engine.extensions("ext", ExtensionRequest::Enable(id.clone(), true));
    host.extension("enabled", |e| listed(e).is_some_and(|e| e.enabled));
    host.send(Command::Reload);
    hits.wait("/content?runs=3");
    // Closing the last tab stops the browser. A new tab loads the extension again.
    host.send(Command::Close);
    thread::sleep(Duration::from_millis(300));
    host.engine.open(1, space(), format!("{base}/page"), viewport);
    hits.wait("/content?runs=4");
    drop(host);

    // The extension, its storage and its ID survive a browser restart.
    hits.clear();
    let mut host = Host::new(&root);
    host.engine.open(1, space(), format!("{base}/page"), viewport);
    hits.wait("/content?runs=5");
    host.engine.extensions("ext", ExtensionRequest::Refresh);
    host.extension("listed after restart", |e| listed(e).is_some_and(|e| e.id == id && e.enabled));
    assert_eq!(hits.count("/popup"), 0);

    // App profiles never run extensions, even for the same origin.
    let mut app = Host::open(&root, Profile::T3(base.clone()), format!("{base}/page"));
    app.title("page");
    thread::sleep(Duration::from_millis(400));
    assert_eq!(hits.count("/content"), 1);
    app.engine.extensions("ext", ExtensionRequest::Refresh);
    drop(app);

    host.engine.extensions("ext", ExtensionRequest::Remove(id.clone()));
    host.extension("removed", |e| matches!(e, ExtensionEvent::List(list) if list.is_empty()));
    host.send(Command::Reload);
    host.title("page");
    thread::sleep(Duration::from_millis(400));
    assert_eq!(hits.count("/content"), 1);
    assert!(source.join("manifest.json").is_file(), "the user's folder stays");
    drop(host);
    fs::remove_dir_all(root).unwrap();
}

/// A rich composer like Code's, a plain field like a page's search box with a caret mid-text, another
/// field the page moves focus to on its own, and a password field.
const DICTATION: &str = r#"<title>dictation</title><style>body{margin:0;font:16px sans-serif}#c{height:40px}
input{display:block;width:380px;height:30px;margin-top:10px}</style>
<div id="c" contenteditable="true">Hello world</div><input id="in" value="find it"><input id="b" value="other">
<input id="pw" type="password">
<script>
const $ = id => document.getElementById(id), c = $('c'), i = $('in');
c.addEventListener('click', () => { const r = document.createRange(); r.setStart(c.firstChild, 6);
    getSelection().removeAllRanges(); getSelection().addRange(r); fetch('/caret'); });
c.addEventListener('input', () => fetch('/composer?' + encodeURIComponent(c.innerText)));
i.addEventListener('click', () => { i.setSelectionRange(5, 5); fetch('/field'); });
i.addEventListener('keydown', e => { if (e.key === 'm') { e.preventDefault(); $('b').focus(); fetch('/moved'); } });
$('pw').addEventListener('focus', () => fetch('/secret'));
for (const [id, path] of [['in', '/input?'], ['b', '/other?'], ['pw', '/password?']])
    $(id).addEventListener('input', e => fetch(path + encodeURIComponent(e.target.value)));
</script>"#;

// Dictated text lands only in the element that had focus when the key went down, if it still has
// focus and takes text: never after page script moves focus, never in a password field.
#[test]
#[ignore = "requires sandboxed Chromium"]
fn chromium_dictation() {
    let root = std::env::temp_dir().join(format!("superlab-dictation-{}", std::process::id()));
    let hits = Arc::new(Hits::default());
    let base = hits.serve();
    let text = |hit: String| percent_encoding::percent_decode_str(&hit).decode_utf8_lossy().into_owned();
    for profile in [Profile::Space("dictation".into()), Profile::T3(base.clone())] {
        hits.clear();
        let mut host = Host::open(&root, profile, format!("{base}/dictation"));
        host.title("dictation");
        host.send(Command::Focus(true));
        let typed = |host: &mut Host, expected: bool| {
            host.wait("dictation answer", |e| matches!(e, Event::Dictated(typed) if *typed == expected));
        };

        host.press(1, 100., 20.);
        hits.wait("/caret");
        host.send(Command::Mark(1));
        host.send(Command::Dictate(1, "there, Привіт ".into()));
        typed(&mut host, true);
        assert_eq!(text(hits.wait("/composer?")), "/composer?Hello there, Привіт world");

        // A field of one line gets one line.
        host.press(1, 300., 65.);
        hits.wait("/field");
        host.send(Command::Mark(2));
        host.send(Command::Dictate(2, "ask\nnot\t".into()));
        typed(&mut host, true);
        assert_eq!(text(hits.wait("/input?")), "/input?find ask not it");
        // A second dictation after a word is a new word.
        for down in [true, false] {
            let (key, code) = ("End".into(), "End".into());
            host.send(Command::Key { key, code, text: String::new(), down, repeat: false, modifiers: 0 });
        }
        host.send(Command::Mark(7));
        host.send(Command::Dictate(7, "again".into()));
        typed(&mut host, true);
        let start = Instant::now();
        while hits.count("/input?") < 2 {
            assert!(start.elapsed() < Duration::from_secs(15), "the second dictation was not typed");
            thread::sleep(Duration::from_millis(20));
        }
        let last = hits.0.lock().unwrap().iter().rfind(|h| h.starts_with("/input?")).cloned().unwrap();
        assert_eq!(text(last), "/input?find ask not it again");

        // The page moves focus to another field while the transcription is pending.
        hits.clear();
        host.press(1, 300., 65.);
        hits.wait("/field");
        host.send(Command::Mark(3));
        for down in [true, false] {
            let (key, code, text) = ("m".into(), "KeyM".into(), if down { "m" } else { "" }.into());
            host.send(Command::Key { key, code, text, down, repeat: false, modifiers: 0 });
        }
        hits.wait("/moved");
        host.send(Command::Dictate(3, "late".into()));
        typed(&mut host, false);

        // A stale mark, a password field and a page with nothing editable focused are all refused.
        host.send(Command::Dictate(2, "stale".into()));
        typed(&mut host, false);
        host.press(1, 300., 155.);
        hits.wait("/secret");
        host.send(Command::Mark(4));
        host.send(Command::Dictate(4, "hunter2".into()));
        typed(&mut host, false);
        host.press(1, 200., 250.);
        host.send(Command::Mark(5));
        host.send(Command::Dictate(5, "nowhere".into()));
        typed(&mut host, false);

        // Focus leaving the window before the text arrives still gets an answer, and no text.
        host.press(1, 100., 20.);
        hits.wait("/caret");
        host.send(Command::Mark(6));
        host.send(Command::Focus(false));
        host.send(Command::Dictate(6, "later".into()));
        typed(&mut host, false);
        thread::sleep(Duration::from_millis(400));
        let counts = ["/composer?", "/input?", "/other?", "/password?"].map(|p| hits.count(p));
        assert_eq!(counts, [0; 4], "text landed where it was refused");
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
#[ignore = "requires sandboxed Chromium"]
fn chromium_png() {
    let root = std::env::temp_dir().join(format!("superlab-paste-{}", std::process::id()));
    let hits = Arc::new(Hits::default());
    let base = hits.serve();
    let bytes = Pixmap::new(31, 57).unwrap().encode_png().unwrap();
    let png = || Command::PastePng(bytes.clone());
    for profile in [Profile::Space("png".into()), Profile::T3(base.clone())] {
        hits.clear();
        let mut host = Host::open(&root, profile, format!("{base}/form"));
        host.title("form");
        host.send(Command::Focus(true));
        host.press(1, 300., 120.); // Non-editable page body.
        host.send(png());
        host.press(1, 20., 20.);
        host.send(Command::Focus(false));
        host.send(png());
        host.send(Command::Visible(false));
        host.send(png());
        host.send(Command::Visible(true));
        host.send(Command::Focus(true));
        // A text insertion after those requests establishes an input-order barrier.
        host.send(Command::Paste("ready".into()));
        assert_eq!(hits.wait("/value"), "/value?ready");
        assert_eq!(hits.count("/paste"), 0);
        host.send(png());
        assert_eq!(hits.wait("/paste"), format!("/paste?false,image/png:{}", bytes.len()));
        assert_eq!(hits.count("/paste"), 1);
    }
    fs::remove_dir_all(root).unwrap();
}
