use super::*;
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
    },
    thread,
    time::{Duration, Instant},
};

const AREA: Area = Area { x: 44, y: 0, w: 320, h: 240 };

#[derive(Default)]
struct Site {
    signed_in: AtomicBool,
    documents: AtomicUsize,
    resumed: AtomicBool,
    audio: AtomicBool,
    script: std::sync::OnceLock<&'static str>,
    native_socket: AtomicBool,
}

impl Site {
    fn start(self: &Arc<Self>) -> String {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let site = self.clone();
        thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let site = site.clone();
                thread::spawn(move || {
                    let mut lines = BufReader::new(&stream).lines().map_while(Result::ok);
                    let Some(request) = lines.next() else { return };
                    for line in lines {
                        if line.is_empty() {
                            break;
                        }
                    }
                    let auth = site.signed_in.load(SeqCst);
                    let body = match request.split_whitespace().nth(1).unwrap_or("") {
                        "/.well-known/t3/environment" => r#"{"environmentId":"warm"}"#.into(),
                        "/api/auth/session" => format!(r#"{{"authenticated":{auth},"sessionId":"synthetic"}}"#),
                        "/resumed" => {
                            site.resumed.store(true, SeqCst);
                            String::new()
                        }
                        "/native-socket" => {
                            site.native_socket.store(true, SeqCst);
                            String::new()
                        }
                        "/audio" => {
                            site.audio.store(true, SeqCst);
                            String::new()
                        }
                        "/" => {
                            site.documents.fetch_add(1, SeqCst);
                            let script = site.script.get().copied().unwrap_or("");
                            let color = if auth { "#c80000" } else { "#320000" };
                            format!(
                                r#"<body style="background:{color}"><script>
                            {script}
                            document.addEventListener('resume', () => fetch('/resumed'));
                            let ctx=new AudioContext();
                            ctx.onstatechange=()=>{{if(ctx.state==='running')fetch('/audio')}};
                            ctx.resume();
                            </script>"#
                            )
                        }
                        _ => String::new(),
                    };
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                });
            }
        });
        origin
    }
}

fn wait(host: &mut Host, message: &str, done: impl Fn(&Host) -> bool) {
    let until = Instant::now() + Duration::from_secs(8);
    loop {
        host.poll();
        if done(host) {
            return;
        }
        assert!(Instant::now() < until, "{message}");
        thread::sleep(Duration::from_millis(20));
    }
}

fn painted(host: &Host, auth: bool) -> bool {
    host.guests.get(&CODE).and_then(|g| g.frame.as_ref()).is_some_and(|frame| {
        frame.pixels.width() == 320
            && frame.pixels.height() == 240
            && frame.pixels.pixel(0, 0).unwrap().red() == if auth { 200 } else { 50 }
    })
}

fn scenario(name: &str, run: impl FnOnce(&mut Host, &Arc<Site>, &str)) {
    let root = std::env::temp_dir().join(format!("warm-{name}-{}", std::process::id()));
    let site = Arc::new(Site::default());
    let origin = site.start();
    let mut host = Host::new(root.clone(), || {});
    run(&mut host, &site, &origin);
    drop(host);
    fs::remove_dir_all(root).unwrap();
}

fn enter(host: &mut Host, origin: &str) {
    host.select(Page::Code, origin, true);
    wait(host, "validation did not complete", |h| !h.verifying_code());
    let mut canvas = Canvas::new();
    canvas.start(364, 240, 1.);
    host.show(&mut canvas, Some((CODE, AREA)));
}

fn changed_session(before: bool) {
    scenario(if before { "revoke" } else { "login" }, |host, site, origin| {
        site.signed_in.store(before, SeqCst);
        host.prepare_code(origin, AREA, 1.);
        wait(host, "missing initial frame", |h| painted(h, before));
        site.signed_in.store(!before, SeqCst);
        enter(host, origin);
        assert!(!painted(host, before), "stale pixels available for first paint");
        wait(host, "still showing stale session", |h| painted(h, !before) && h.guests[&CODE].authenticated != before);
        assert_eq!(site.documents.load(SeqCst), 2);
    });
}

#[test]
#[ignore = "requires sandboxed Chromium"]
fn chromium_sign_in_changed_before_entry() {
    changed_session(false)
}

#[test]
#[ignore = "requires sandboxed Chromium"]
fn chromium_revoked_before_entry() {
    changed_session(true)
}

#[test]
#[ignore = "requires sandboxed Chromium"]
fn chromium_frozen_and_silent_until_entry() {
    scenario("freeze", |host, site, origin| {
        host.prepare_code(origin, AREA, 1.);
        wait(host, "no warm frame", |h| painted(h, false));
        thread::sleep(Duration::from_secs(3));
        assert!(!site.audio.load(SeqCst));
        assert!(!site.resumed.load(SeqCst));
        enter(host, origin);
        wait(host, "page never resumed", |_| site.resumed.load(SeqCst));
        assert_eq!(site.documents.load(SeqCst), 1);
    });
}

#[test]
#[ignore = "requires sandboxed Chromium"]
fn chromium_first_address_after_start() {
    scenario("first", |host, _, origin| {
        host.prepare_code("", AREA, 1.);
        host.prepare_code(origin, AREA, 1.);
        wait(host, "first address did not warm", |h| painted(h, false));
        enter(host, origin);
        assert!(painted(host, false));
    });
}

#[test]
#[ignore = "requires sandboxed Chromium"]
fn chromium_replace_address_after_start() {
    scenario("change", |host, _, origin| {
        host.prepare_code(origin, AREA, 1.);
        wait(host, "no warm frame", |h| painted(h, false));
        let next = Arc::new(Site::default());
        next.signed_in.store(true, SeqCst);
        let changed = next.start();
        host.prepare_code(&changed, AREA, 1.);
        assert!(!painted(host, false));
        wait(host, "new address did not warm", |h| painted(h, true));
        enter(host, &changed);
        assert!(painted(host, true));
    });
}

#[test]
#[ignore = "requires sandboxed Chromium"]
fn chromium_socket_guard_exceptions_recover_in_an_unmodified_document() {
    for (stage, script) in [
        (
            "construct",
            r#"
            if (window.__superlabActivateCode) {
                const original = window.URL;
                window.URL = class { constructor() { throw Error(); } };
                new WebSocket('ws://' + location.host + '/ws');
                window.URL = original;
            } else if (WebSocket.prototype.send.toString().includes('[native code]')) fetch('/native-socket');
        "#,
        ),
        (
            "activate",
            r#"
            if (window.__superlabActivateCode) {
                Object.defineProperty(window, 'WebSocket', {set() { throw Error(); }});
            } else if (WebSocket.prototype.send.toString().includes('[native code]')) fetch('/native-socket');
        "#,
        ),
    ] {
        scenario(stage, |host, site, origin| {
            site.script.set(script).unwrap();
            host.prepare_code(origin, AREA, 1.);
            wait(host, stage, |h| {
                if stage == "construct" {
                    matches!(h.warm, Warm::Done) && !h.guests.contains_key(&CODE)
                } else {
                    painted(h, false)
                }
            });
            assert!(!site.native_socket.load(SeqCst));
            assert_eq!(site.documents.load(SeqCst), 1);
            enter(host, origin);
            wait(host, stage, |h| site.native_socket.load(SeqCst) && painted(h, false));
            assert_eq!(site.documents.load(SeqCst), 2);
        });
    }
}
