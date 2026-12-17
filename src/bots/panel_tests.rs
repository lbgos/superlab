use super::*;
use axum::body::Body;
use axum::http::Request;
use tower::ServiceExt;

const SECRET: &str = "synthetic-3h-secret-only";
const PERSONA: &str = "synthetic-3h-persona-only";
const NOTE: &str = "synthetic-3h-note-only";

pub(super) mod capture {
    use std::cell::RefCell;
    use std::io::{self, Write};
    use std::sync::{Arc, Mutex, Once};

    thread_local! {
        static SINK: RefCell<Option<Arc<Mutex<Vec<u8>>>>> = const { RefCell::new(None) };
    }

    struct Writer;

    impl Write for Writer {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            SINK.with(|sink| {
                if let Some(log) = sink.borrow().as_ref() {
                    log.lock().unwrap().extend_from_slice(bytes);
                }
            });
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    pub(crate) struct Capture {
        log: Arc<Mutex<Vec<u8>>>,
    }

    impl Capture {
        pub(crate) fn start() -> Self {
            static INSTALL: Once = Once::new();
            INSTALL.call_once(|| {
                let sub = tracing_subscriber::fmt()
                    .with_max_level(tracing::Level::TRACE)
                    .with_ansi(false)
                    .with_writer(|| Writer)
                    .finish();
                let _ = tracing::subscriber::set_global_default(sub);
            });
            let log = Arc::new(Mutex::new(Vec::new()));
            SINK.with(|sink| *sink.borrow_mut() = Some(log.clone()));
            Self { log }
        }

        pub(crate) fn text(&self) -> String {
            let bytes = self.log.lock().unwrap();
            String::from_utf8_lossy(&bytes).into_owned()
        }
    }

    impl Drop for Capture {
        fn drop(&mut self) {
            SINK.with(|sink| *sink.borrow_mut() = None);
        }
    }
}

fn input() -> Value {
    json!({"name":"Main","persona":PERSONA,"modelSelection":{"instanceId":"p","model":"m",
        "options":[{"id":"effort","value":"high"}]},"dailyTokenCap":100,"tools":["x"],
        "ownSkills":[{"name":"one","description":"First","body":"Instructions","updatedAt":"2026-01-01T00:00:00Z"}]})
}

fn row() -> Value {
    let mut r = input();
    r["threadId"] = json!("t");
    r["projectId"] = json!("p");
    r["sharedMemory"] = json!("team");
    r["usage"] = json!([{"tokens":1}]);
    r["lastNotification"] = json!("omit");
    r
}

async fn post_call(app: &Router, endpoint: &str, body: Value, status: u16) -> Value {
    request(app, "call", Some(json!({"endpoint":endpoint,"body":body})), status).await
}

async fn request(app: &Router, endpoint: &str, body: Option<Value>, status: u16) -> Value {
    let req = Request::builder()
        .method(if body.is_some() { "POST" } else { "GET" })
        .uri(format!("/api/bots/native/{endpoint}"))
        .header("host", "localhost")
        .header("cookie", "superlab_session=test")
        .header("x-csrf-token", "nonce")
        .header("content-type", "application/json")
        .body(body.map_or_else(Body::empty, |v| Body::from(v.to_string())))
        .unwrap();
    let reply = app.clone().oneshot(req).await.unwrap();
    assert_eq!(reply.status(), status, "{endpoint}");
    assert_eq!(reply.headers()[header::CACHE_CONTROL], "no-store");
    let bytes = axum::body::to_bytes(reply.into_body(), 16384).await.unwrap();
    assert!(!bytes.windows(SECRET.len()).any(|w| w == SECRET.as_bytes()));
    serde_json::from_slice(&bytes).unwrap()
}

fn hub(base: String) -> Router {
    let bots = Arc::new(Bots {
        config: Config {
            curl: "/usr/bin/curl".into(),
            header_file: "/dev/null".into(),
            owner_header_file: Some("/dev/null".into()),
            ca_file: None,
            openssl: None,
            base_url: base.clone(),
            ui_url: None,
            timeout_secs: 3,
        },
        base,
        ui: Some("https://example.com".into()),
        socket: None,
        cache: Mutex::default(),
        sends: Mutex::default(),
    });
    tests::app_with(Some(bots))
}

// The only outbound requests here are real curl POSTs to a loopback fixture.
async fn fixture(path: &'static str, expected: Value, answer: Value) -> (Router, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let mut router = Router::new().route(
        path,
        post(move |Json(body): Json<Value>| async move {
            assert!(body == expected, "unexpected payload on {path}");
            Json(answer)
        }),
    );
    if path == "/api/bots/update" {
        router = router.route(LIST, post(|| async { Json(json!([row()])) }));
    }
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (hub(base), server)
}

#[tokio::test]
async fn editor_and_memory_calls_preserve_scope_and_only_expose_panel_data() {
    let mut update = input();
    update["threadId"] = json!("t");
    update["ownSkills"] = json!([]);
    let dream = json!({"enabled":true,"running":false,"changes":[{"id":"1","before":[],"after":[]} ]});
    let page = json!({"notes":[{"id":"a","text":NOTE}],"total":1});
    let done = json!({"ok":true});
    let mut shown = row();
    shown.as_object_mut().unwrap().remove("lastNotification");
    for (ep, path, body, response, mut expected) in [
        ("editor", LIST, json!({"threadId":"t"}), json!([row()]), json!({"bot":shown})),
        ("create", "/api/bots/create", input(), row(), json!({"threadId":"t"})),
        ("update", "/api/bots/update", update, row(), json!({"threadId":"t"})),
        (
            "accounts",
            "/api/connections/state",
            json!({}),
            json!({"accounts":[],"secrets":[{}]}),
            json!({"accounts":[]}),
        ),
        (
            "accountGrant",
            "/api/connections/account/grant",
            json!({"site":"a.test","botThreadId":"t","granted":true,"scheduledWrites":false}),
            json!({}),
            done.clone(),
        ),
        (
            "notes",
            "/api/bots/memory/notes",
            json!({"threadId":null,"group":"team","offset":0,"limit":10,"query":"word","retired":true}),
            page.clone(),
            page,
        ),
        ("editNote", "/api/bots/memory/edit", json!({"threadId":null,"id":null,"text":NOTE}), json!({}), done.clone()),
        ("editNote", "/api/bots/memory/edit", json!({"threadId":"t","id":"n","text":""}), json!({}), done.clone()),
        (
            "setNote",
            "/api/bots/memory/set",
            json!({"threadId":"t","id":"n","pinned":false,"retired":true}),
            json!({}),
            done.clone(),
        ),
        (
            "setNote",
            "/api/bots/memory/set",
            json!({"threadId":null,"group":"team","id":"n","retired":false}),
            json!({}),
            done,
        ),
        ("dreams", "/api/bots/memory/dreams", json!({}), dream.clone(), dream.clone()),
        (
            "setDreams",
            "/api/bots/memory/dreams/set",
            json!({"enabled":true,"modelSelection":null}),
            dream.clone(),
            dream.clone(),
        ),
        ("dreamNow", "/api/bots/memory/dreams/run", json!({}), dream.clone(), dream.clone()),
        ("undoDream", "/api/bots/memory/dreams/undo", json!({"id":"1"}), dream.clone(), dream),
    ] {
        let wire = if path == LIST { json!({}) } else { body.clone() };
        let (app, server) = fixture(path, wire, response).await;
        expected["v"] = json!(1);
        assert!(post_call(&app, ep, body, 200).await == expected, "{ep}");
        server.abort();
    }
}

#[tokio::test]
async fn cards_dispatch_the_displayed_id_and_proposal_binds_the_exact_send() {
    let id = json!({"id":"a"});
    let decision = json!({"id":"a","status":"denied"});
    let approve = json!({"id":"a","approve":false});
    let bridge = json!({"environments":[],"requests":[],"grants":[],"audit":[]});
    let proposal = json!({"id":"a","nonce":"n"});
    let msg = "00000000-1111-2222-3333-000000000000";
    let preview = json!({"url":"https://example.com","site":"example.com","title":"Example","image":null});
    let wake =
        json!({"id":"task:a","botThreadId":"t","kind":"schedule","schedule":{"type":"once"},"lastThreadId":"wake"});
    let ok = json!({"ok":true});
    for (ep, path, body, answer, mut expected) in [
        ("bridgeState", BRIDGE, json!({}), bridge.clone(), bridge),
        (
            "bridgeGrant",
            "/api/bots/bridge/grant",
            json!({"botThreadId":"t","environmentId":"env","access":null}),
            json!({}),
            ok.clone(),
        ),
        (
            "bridgeDecide",
            "/api/bots/bridge/decide",
            json!({"requestId":"a","approve":false}),
            decision.clone(),
            json!({"request":decision}),
        ),
        ("secrets", "/api/connections/secrets", json!({}), json!([{"id":"a","value":SECRET}]), json!({"secrets":[id]})),
        ("secretSave", "/api/connections/secrets/save", json!({"id":"a","value":SECRET}), json!({}), ok.clone()),
        ("secretRemove", "/api/connections/secrets/remove", id.clone(), json!({}), ok.clone()),
        (
            "secretChoosePage",
            "/api/connections/secrets/page",
            id.clone(),
            json!({"site":"a.test","requestId":"r"}),
            json!({"site":"a.test","requestId":"r"}),
        ),
        ("loginRequests", "/api/connections/login-requests", json!({}), json!([id]), json!({"requests":[id]})),
        ("loginDismiss", "/api/connections/login-requests/dismiss", id.clone(), json!({}), ok.clone()),
        ("checkDone", "/api/connections/check/done", id.clone(), json!({}), ok.clone()),
        (
            "mailState",
            "/api/connections/mail/state",
            json!({}),
            json!({"accounts":[],"sends":[id]}),
            json!({"accounts":[],"sends":[id]}),
        ),
        ("mailDisconnect", "/api/connections/mail/disconnect", id.clone(), json!({}), ok.clone()),
        ("mailSendDecide", "/api/connections/mail/send", approve.clone(), decision.clone(), json!({"send":decision})),
        ("labState", "/api/lab/state", json!({}), json!({"requests":[id]}), json!({"requests":[id]})),
        ("labDecide", "/api/lab/decide", approve, decision.clone(), json!({"request":decision})),
        ("replies", "/api/connections/tg/replies", json!({"threadId":"t"}), json!([id]), json!({"replies":[id]})),
        (
            "decideReply",
            "/api/connections/tg/replies/decide",
            json!({"id":"a","action":"send","version":"shown","text":"edit"}),
            decision.clone(),
            json!({"reply":decision}),
        ),
        ("proposal", "/api/bots/proposal", json!({}), proposal.clone(), json!({"proposal":proposal})),
        ("proposal", "/api/bots/proposal", json!({}), Value::Null, json!({"proposal":null})),
        (
            "approveProposal",
            "/api/bots/proposal/approve",
            json!({"proposalId":"a","nonce":"n","clientMessageId":msg}),
            json!({}),
            ok.clone(),
        ),
        ("releaseProposal", "/api/bots/proposal/release", json!({"proposalId":"a"}), json!({}), ok),
        ("linkPreview", "/api/bots/link-preview", json!({"url":"https://example.com"}), preview.clone(), preview),
        (
            "wakes",
            "/api/automations/list",
            json!({"threadId":"t"}),
            json!({"automations":[wake,{"kind":"watch","botThreadId":"t"}]}),
            json!({"automations":[wake]}),
        ),
    ] {
        let wire = match ep {
            "approveProposal" => json!({"proposalId":"a","nonce":"n","messageId":format!("superlab-{msg}")}),
            "wakes" => json!({}),
            _ => body.clone(),
        };
        let (app, server) = fixture(path, wire, answer).await;
        expected["v"] = json!(1);
        assert!(post_call(&app, ep, body, 200).await == expected, "{ep}");
        server.abort();
    }
}

#[tokio::test]
async fn private_bodies_never_enter_logs_traces_or_error_replies() {
    let capture = capture::Capture::start();
    tracing::trace!("capture started");
    for (ep, path, body) in [
        ("secretSave", "/api/connections/secrets/save", json!({"id":"a","value":SECRET})),
        ("editNote", "/api/bots/memory/edit", json!({"threadId":"t","id":null,"text":NOTE})),
        ("create", "/api/bots/create", input()),
    ] {
        let (app, server) = fixture(path, body.clone(), json!({"error":{"message":body}})).await;
        let reply = post_call(&app, ep, body, 502).await;
        assert!(reply == json!({"error":"changed"}));
        server.abort();
    }
    for (status, expected, code) in
        [(400, 422, "refused"), (401, 422, "refused"), (499, 422, "refused"), (500, 502, "unreachable")]
    {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let app = hub(format!("http://{}", listener.local_addr().unwrap()));
        let upstream = Router::new().route(
            "/api/connections/secrets/save",
            post(move |Json(body): Json<Value>| async move { (StatusCode::from_u16(status).unwrap(), Json(body)) }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
        let reply = post_call(&app, "secretSave", json!({"id":"a","value":SECRET}), expected).await;
        assert!(reply == json!({"error":code}));
        server.abort();
    }
    let captured = capture.text();
    assert!(captured.contains("capture started") && captured.contains("/api/bots/native/call"));
    for marker in [SECRET, NOTE, PERSONA] {
        assert!(!captured.contains(marker));
    }
}

#[tokio::test]
async fn invalid_scopes_and_privileged_fields_never_dispatch() {
    let (app, server) = fixture("/unused", json!({}), json!({})).await;
    assert!(post_call(&app, "ui", json!({}), 200).await["ui"] == "https://example.com");
    let mut changed = input();
    changed["sharedMemory"] = json!("team");
    for (ep, body) in [
        ("create", changed),
        ("notes", json!({"limit":1,"offset":0})),
        ("notes", json!({"threadId":"t","group":"team","limit":1,"offset":0})),
        ("notes", json!({"threadId":null,"limit":101,"offset":0})),
        ("editNote", json!({"threadId":"t","id":null,"text":"x".repeat(501)})),
        ("setNote", json!({"threadId":"t","id":"a"})),
        ("setDreams", json!({"enabled":true,"admin":true})),
        ("secretSave", json!({"id":"a","value":"x"})),
        ("secretSave", json!({"id":"a","value":SECRET,"path":"uri"})),
        ("labDecide", json!({"id":"a","approve":true,"script":"substitution"})),
        ("decideReply", json!({"id":"a","action":"send"})),
        ("approveProposal", json!({"proposalId":"a","clientMessageId":"a"})),
        ("linkPreview", json!({"url":"file:///local"})),
    ] {
        post_call(&app, ep, body, 400).await;
    }
    server.abort();
}

#[tokio::test]
async fn an_editor_without_bots_reads_the_catalog_then_leaves_no_ticket_or_connection() {
    use crate::bots::ws::tests::{accept_upgrade, read_client_frame, server_frame};
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let app = hub(format!("http://{}", listener.local_addr().unwrap()));
    let server = std::thread::spawn(move || {
        let accept = || {
            let (peer, _) = listener.accept().unwrap();
            peer.set_read_timeout(Some(Duration::from_secs(4))).unwrap();
            peer
        };
        for (path, response) in [
            (LIST, "[]"),
            ("/api/orchestration/shell", r#"{"threads":[]}"#),
            (RPC_TICKET, r#"{"ticket":"synthetic-editor"}"#),
        ] {
            let mut peer = accept();
            let mut reader = BufReader::new(&peer);
            let mut first = String::new();
            reader.read_line(&mut first).unwrap();
            assert!(first.split_whitespace().nth(1) == Some(path));
            let mut len = 0;
            for header in reader.by_ref().lines() {
                let line = header.unwrap();
                if line.is_empty() {
                    break;
                }
                if let Some(n) = line.strip_prefix("Content-Length: ") {
                    len = n.parse().unwrap();
                }
            }
            reader.read_exact(&mut vec![0; len]).unwrap();
            write!(
                peer,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
                response.len()
            )
            .unwrap();
        }
        let mut peer = accept();
        assert!(accept_upgrade(&mut peer).contains("wsTicket=synthetic-editor"));
        let message: Value = serde_json::from_slice(&read_client_frame(&mut peer).1).unwrap();
        assert!(message["tag"] == "server.getConfig");
        let config = json!({"providers":[{"instanceId":"p","driver":"test","enabled":true,"models":[{"slug":"model","name":"Model","isCustom":false}]}]});
        let exit = json!({"_tag":"Exit","requestId":"1","exit":{"_tag":"Success","value":config}});
        peer.write_all(&server_frame(1, exit.to_string().as_bytes())).unwrap();
        assert_eq!(read_client_frame(&mut peer).0, 8);
        assert_eq!(peer.read(&mut [0]).unwrap(), 0);
        listener
    });
    let roster = request(&app, "roster", None, 200).await;
    assert!(roster["bots"] == json!([]));
    let editor = |open| Some(json!({"client":"install","open":open}));
    request(&app, "editor", editor(true), 200).await;
    post_call(&app, "scheduledTasks", json!({"threadId":"t"}), 403).await;
    let config = post_call(&app, "serverConfig", json!({}), 200).await;
    assert!(config["providers"][0]["models"][0]["slug"] == "model");
    request(&app, "editor", editor(false), 200).await;
    post_call(&app, "serverConfig", json!({}), 403).await;
    post_call(&app, "searchThreads", json!({"query":"word"}), 403).await;
    let listener = server.join().unwrap();
    listener.set_nonblocking(true).unwrap();
    assert!(matches!(listener.accept(),Err(e) if e.kind()==std::io::ErrorKind::WouldBlock));
}
