use super::live::{Poll, Viewers, blocking};
use super::upstream::{Failure, Reply, Transport};
use super::*;
use crate::auth::Session;
use axum::extract::State;

#[path = "media.rs"]
mod media;

type ChatHash = [u8; 32];

// A one-shot prefetch must never authorize read tickets. Remember only hashes, not chat data.
#[derive(Default)]
struct OpenChats(Mutex<HashMap<ChatHash, (ChatHash, ChatHash, Instant)>>);

impl OpenChats {
    fn update(&self, session: &[u8], client: &str, bot: &str, leave: bool) {
        let key: ChatHash = Sha256::new().chain_update(session).chain_update(client).finalize().into();
        let id = Self::id(session, bot);
        let mut chats = self.0.lock().unwrap_or_else(|e| e.into_inner());
        chats.retain(|_, (_, _, at)| at.elapsed() < Duration::from_secs(60));
        if leave {
            if chats.get(&key).is_some_and(|(_, open, _)| *open == id) {
                chats.remove(&key);
            }
        } else {
            if chats.len() >= 8
                && !chats.contains_key(&key)
                && let Some(oldest) = chats.iter().min_by_key(|(_, (_, _, at))| at).map(|(k, _)| *k)
            {
                chats.remove(&oldest);
            }
            chats.insert(key, (Sha256::digest(session).into(), id, Instant::now()));
        }
    }

    fn id(session: &[u8], bot: &str) -> ChatHash {
        Sha256::new().chain_update(session).chain_update(bot).finalize().into()
    }

    fn check(&self, session: &[u8], bot: &str) -> Reply<()> {
        self.check_open(session, Some(bot))
    }

    fn check_open(&self, session: &[u8], bot: Option<&str>) -> Reply<()> {
        let owner: ChatHash = Sha256::digest(session).into();
        let id = bot.map(|b| Self::id(session, b));
        self.0
            .lock()
            .map_err(|_| Failure::Unavailable)?
            .values()
            .any(|(key, open, at)| {
                *key == owner && id.is_none_or(|id| *open == id) && at.elapsed() < Duration::from_secs(60)
            })
            .then_some(())
            .ok_or(Failure::Off)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EditorPresence {
    client: String,
    open: bool,
}

struct Editor {
    seen: Instant,
    reads: Arc<tokio::sync::RwLock<()>>,
}

#[derive(Default)]
struct OpenEditors(Mutex<HashMap<(ChatHash, ChatHash), Editor>>);

impl OpenEditors {
    async fn update(&self, session: &[u8], presence: EditorPresence) -> Reply<()> {
        if !live::valid_client(&presence.client) {
            return Err(Failure::Invalid);
        }
        let key = (Sha256::digest(session).into(), Sha256::digest(presence.client).into());
        let closed = {
            let mut editors = self.0.lock().map_err(|_| Failure::Unavailable)?;
            editors.retain(|_, editor| editor.seen.elapsed() < Duration::from_secs(60));
            if presence.open {
                if editors.len() >= 8 && !editors.contains_key(&key) {
                    return Err(Failure::Busy);
                }
                let now = Instant::now();
                editors
                    .entry(key)
                    .and_modify(|e| e.seen = now)
                    .or_insert_with(|| Editor { seen: now, reads: Arc::default() });
                return Ok(());
            }
            editors.remove(&key)
        };
        // Stop admitting reads before waiting for any one-shot socket already in flight to close.
        if let Some(editor) = closed {
            drop(editor.reads.write().await);
        }
        Ok(())
    }

    fn acquire(&self, session: &[u8]) -> Reply<tokio::sync::OwnedRwLockReadGuard<()>> {
        let owner: ChatHash = Sha256::digest(session).into();
        let editors = self.0.lock().map_err(|_| Failure::Unavailable)?;
        let (_, editor) = editors
            .iter()
            .find(|((key, _), editor)| *key == owner && editor.seen.elapsed() < Duration::from_secs(60))
            .ok_or(Failure::Off)?;
        editor.reads.clone().try_read_owned().map_err(|_| Failure::Off)
    }
}

async fn editor(
    Extension(session): Extension<Session>,
    Extension(editors): Extension<Arc<OpenEditors>>,
    body: Result<Json<EditorPresence>, JsonRejection>,
) -> Reply<Json<Value>> {
    let Json(presence) = body.map_err(|_| Failure::Invalid)?;
    editors.update(session.key(), presence).await?;
    Ok(Json(json!({"v":1,"ok":true})))
}

pub(super) fn router() -> Router<AppState> {
    Router::new()
        .route("/api/bots/native/roster", get(roster))
        .route("/api/bots/native/live", get(live))
        .route("/api/bots/native/left", post(left))
        .route("/api/bots/native/editor", post(editor))
        .route("/api/bots/native/send", post(send))
        .route("/api/bots/native/stop", post(stop))
        .route("/api/bots/native/call", post(call))
        .route("/api/bots/native/media", post(media::download))
        .route("/api/bots/native/preview", post(media::preview))
        .route("/api/bots/native/upload", post(media::upload))
        .layer(Extension(Arc::new(media::Grants::default())))
        .layer(Extension(Arc::new(media::PreviewFetches::default())))
        .layer(Extension(Arc::new(OpenEditors::default())))
        .layer(Extension(Arc::new(OpenChats::default())))
        .layer(Extension(Arc::new(Viewers::default())))
}

impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        use Failure::*;
        let (status, code) = match self {
            Refused => (StatusCode::UNPROCESSABLE_ENTITY, "refused"),
            Invalid => (StatusCode::BAD_REQUEST, "invalid"),
            Unknown => (StatusCode::NOT_FOUND, "refused"),
            Changed => (StatusCode::BAD_GATEWAY, "changed"),
            Unreachable => (StatusCode::BAD_GATEWAY, "unreachable"),
            Unavailable => (StatusCode::SERVICE_UNAVAILABLE, "unreachable"),
            Busy => (StatusCode::TOO_MANY_REQUESTS, "refused"),
            Off => (StatusCode::FORBIDDEN, "refused"),
            Conflict => (StatusCode::CONFLICT, "refused"),
        };
        (status, Json(json!({"error":code}))).into_response()
    }
}

async fn roster(Extension(_): Extension<Session>, Extension(bots): Extension<Arc<Bots>>) -> Reply<Json<Value>> {
    blocking(move || upstream::Roster::load(&*bots, json!({}), bots.can_stop(), None).map(|r| Json(r.body))).await
}

async fn live(
    State(state): State<AppState>,
    Extension(session): Extension<Session>,
    Extension(bots): Extension<Arc<Bots>>,
    Extension(viewers): Extension<Arc<Viewers>>,
    Extension(chats): Extension<Arc<OpenChats>>,
    query: Result<Query<Poll>, QueryRejection>,
) -> Reply<Response> {
    let Query(poll) = query.map_err(|_| Failure::Invalid)?;
    let open = (!poll.prefetch).then(|| (poll.bot.clone(), poll.client.clone()));
    let result = viewers.request(state.db, session.key(), bots, poll, false).await;
    if let Some((bot, client)) = open {
        chats.update(session.key(), &client, &bot, result.is_err());
    }
    let result = result?;
    Ok(match result {
        Some(body) => Json(body).into_response(),
        None => StatusCode::NO_CONTENT.into_response(),
    })
}

async fn left(
    State(state): State<AppState>,
    Extension(session): Extension<Session>,
    Extension(bots): Extension<Arc<Bots>>,
    Extension(viewers): Extension<Arc<Viewers>>,
    Extension(chats): Extension<Arc<OpenChats>>,
    body: Result<Json<Poll>, JsonRejection>,
) -> Reply<Json<Value>> {
    let Json(poll) = body.map_err(|_| Failure::Invalid)?;
    chats.update(session.key(), &poll.client, &poll.bot, true);
    viewers.request(state.db, session.key(), bots, poll, true).await?;
    Ok(Json(json!({"v":1,"ok":true})))
}

fn receipt(id: String, outcome: Outcome) -> Response {
    match outcome {
        Outcome::Accepted { sequence } => {
            Json(json!({"v":1,"status":"accepted","clientMessageId":id,"sequence":sequence})).into_response()
        }
        other => {
            let outcome = if matches!(other, Outcome::Unknown(_)) { "unknown" } else { "not_dispatched" };
            (StatusCode::BAD_GATEWAY, Json(json!({"error":"unreachable","outcome":outcome}))).into_response()
        }
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum NativeCall {
    Chat(upstream::Call),
    Panel(upstream::panels::Panel),
}

async fn call(
    Extension(session): Extension<Session>,
    Extension(bots): Extension<Arc<Bots>>,
    Extension(chats): Extension<Arc<OpenChats>>,
    Extension(editors): Extension<Arc<OpenEditors>>,
    body: Result<Json<NativeCall>, JsonRejection>,
) -> Reply<Json<Value>> {
    let Json(req) = body.map_err(|_| Failure::Invalid)?;
    match req {
        NativeCall::Chat(call) => {
            if let upstream::Call::CommandOutput { thread_id, .. } = &call {
                chats.check(session.key(), thread_id)?;
            }
            blocking(move || bots.native_call(call).map(Json)).await
        }
        NativeCall::Panel(panel) => {
            let editor_read = match panel.read_ticket()? {
                Some(bot) => match chats.check_open(session.key(), bot) {
                    Ok(()) => None,
                    Err(Failure::Off) if bot.is_none() => Some(editors.acquire(session.key())?),
                    Err(error) => return Err(error),
                },
                None => None,
            };
            blocking(move || {
                let _read = editor_read;
                panel.dispatch(&bots).map(Json)
            })
            .await
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Message {
    bot: String,
    text: String,
    client_message_id: String,
    #[serde(default)]
    attachments: Vec<media::Attachment>,
}

async fn send(
    Extension(_): Extension<Session>,
    Extension(bots): Extension<Arc<Bots>>,
    body: Result<Json<Message>, JsonRejection>,
) -> Reply<Response> {
    let Json(req) = body.map_err(|_| Failure::Invalid)?;
    blocking(move || {
        let attachments = media::attachments(req.attachments)?;
        let req = SendRequest { bot: req.bot, text: req.text, client_message_id: req.client_message_id };
        let outcome = bots.native_send(&req, attachments).map_err(|e| match e {
            Refusal::Invalid(_) => Failure::Invalid,
            Refusal::UnknownBot => Failure::Unknown,
            Refusal::Off => Failure::Off,
            Refusal::Busy => Failure::Busy,
            Refusal::Conflict | Refusal::InProgress | Refusal::Stopped => Failure::Conflict,
        })?;
        Ok(receipt(req.client_message_id, outcome))
    })
    .await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Stop {
    bot: String,
    client_message_id: String,
}

fn interrupt(source: &dyn Transport, req: Stop) -> Reply<Response> {
    if !plain_id(&req.bot) || !send::uuid(&req.client_message_id) {
        return Err(Failure::Invalid);
    }
    if !source.can_stop() {
        return Err(Failure::Unavailable);
    }
    let roster = upstream::Roster::load(source, json!({}), true, None)?;
    roster.bot(&req.bot)?;
    let raw = source.thread(&req.bot)?;
    let run = timeline::timeline(&raw, &req.bot, &roster)?.run.ok_or(Failure::Conflict)?;
    let outcome = source.interrupt(send::stop_frame(&req.bot, &run, &req.client_message_id))?;
    Ok(receipt(req.client_message_id, outcome))
}

async fn stop(
    Extension(_): Extension<Session>,
    Extension(bots): Extension<Arc<Bots>>,
    body: Result<Json<Stop>, JsonRejection>,
) -> Reply<Response> {
    let Json(req) = body.map_err(|_| Failure::Invalid)?;
    if !bots.can_stop() {
        return Err(Failure::Off);
    }
    blocking(move || interrupt(&*bots, req)).await
}

#[cfg(test)]
#[path = "panel_tests.rs"]
mod panel_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::status::{Cache, Monitor, Settings};
    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt;

    fn app(configured: bool) -> Router {
        let bots = configured.then(|| {
            Arc::new(Bots {
                base: String::new(),
                ui: None,
                socket: None,
                cache: Mutex::default(),
                sends: Mutex::default(),
                config: Config {
                    curl: "/bin/false".into(),
                    openssl: None,
                    header_file: PathBuf::new(),
                    owner_header_file: None,
                    ca_file: None,
                    base_url: String::new(),
                    ui_url: None,
                    timeout_secs: 1,
                },
            })
        });
        app_with(bots)
    }

    pub(super) fn app_with(bots: Option<Arc<Bots>>) -> Router {
        let config = crate::config::Config {
            bind: "127.0.0.1:0".parse().unwrap(),
            data_dir: PathBuf::new(),
            allowed_hosts: vec![],
            notes_root: None,
            status_config: None,
            secure_cookies: false,
            mcp_socket: None,
            mcp_notes_scope: vec![],
        };
        let db = crate::Db::open(Path::new(":memory:")).unwrap();
        db.0.lock()
            .unwrap()
            .execute(
                "INSERT INTO sessions(id_hash,csrf_token,created_at,expires_at) VALUES (?1,'nonce',0,?2)",
                rusqlite::params![Sha256::digest(b"test").to_vec(), crate::now() + 60],
            )
            .unwrap();
        crate::router(AppState {
            config: Arc::new(config),
            db,
            bots,
            notes: None,
            monitor: Arc::new(Monitor::new(Settings::default(), Cache::default())),
            ops: None,
            advice: None,
            power: None,
        })
    }

    #[tokio::test]
    async fn optional_routes_need_a_session_and_writes_need_csrf_and_same_origin() {
        let off = app(false);
        let on = app(true);
        for (method, path) in [
            ("GET", "/api/bots"),
            ("GET", "/api/bots/conversation"),
            ("POST", "/api/bots/send"),
            ("GET", "/api/bots/native/roster"),
            ("GET", "/api/bots/native/live"),
            ("POST", "/api/bots/native/send"),
            ("POST", "/api/bots/native/stop"),
            ("POST", "/api/bots/native/left"),
            ("POST", "/api/bots/native/editor"),
            ("POST", "/api/bots/native/call"),
            ("POST", "/api/bots/native/media"),
            ("POST", "/api/bots/native/preview"),
            ("POST", "/api/bots/native/upload"),
        ] {
            let request = || Request::builder().method(method).uri(path).header("host", "localhost");
            let status = |app: Router, req: axum::http::request::Builder| async move {
                app.oneshot(req.body(Body::empty()).unwrap()).await.unwrap().status()
            };
            assert_eq!(status(off.clone(), request()).await, 404, "{path}");
            assert_eq!(status(on.clone(), request()).await, 401, "{path}");
            if method == "POST" {
                let signed = || request().header("cookie", "superlab_session=test");
                assert_eq!(status(on.clone(), signed()).await, 403);
                assert_eq!(
                    status(on.clone(), signed().header("origin", "https://elsewhere").header("x-csrf-token", "nonce"))
                        .await,
                    403
                );
                assert_eq!(status(on.clone(), signed().header("x-csrf-token", "nonce")).await, 400);
            }
        }
        let req = Request::builder().uri("/api/health").header("host", "localhost").body(Body::empty()).unwrap();
        assert_eq!(off.oneshot(req).await.unwrap().status(), 200);
    }

    #[tokio::test]
    async fn no_owner_dispatch_or_read_ticket_for_unavailable_or_unopened_chats() {
        let on = app(true);
        for (route, body, status) in [
            ("call", json!({"endpoint":"mute","body":{"threadId":"a","muted":true}}), 403),
            ("call", json!({"endpoint":"forceStop","body":{"threadId":"a","runId":"run"}}), 403),
            ("call", json!({"endpoint":"commandOutput","body":{"threadId":"a","commandId":"cmd"}}), 403),
            ("call", json!({"endpoint":"serverConfig","body":{}}), 403),
            ("call", json!({"endpoint":"searchThreads","body":{"query":"abc"}}), 403),
            ("call", json!({"endpoint":"scheduledTasks","body":{"threadId":"a"}}), 403),
            ("call", json!({"endpoint":"secretSave","body":{"id":"a","value":"private"}}), 403),
            ("call", json!({"endpoint":"setSharedMemory","body":{"threadId":"a","sharedMemory":"group"}}), 400),
            ("call", json!({"endpoint":"setLocalNetwork","body":{"threadId":"a","localNetwork":[]}}), 400),
            ("call", json!({"endpoint":"guestShare.create","body":{}}), 400),
            ("call", json!({"endpoint":"assets.createUrl","body":{"threadId":"a"}}), 400),
            ("media", json!({"bot":"a","ref":"asset"}), 403),
            (
                "upload",
                json!({"bot":"a","type":"file","name":"file","mimeType":"text/plain","sizeBytes":3,"offset":0,"data":"YWJj"}),
                403,
            ),
            (
                "upload",
                json!({"bot":"a","type":"file","name":"file","mimeType":"text/plain","sizeBytes":3,"offset":0,"data":"YWJj","path":"private"}),
                400,
            ),
        ] {
            let req = Request::builder()
                .method("POST")
                .uri(format!("/api/bots/native/{route}"))
                .header("host", "localhost")
                .header("cookie", "superlab_session=test")
                .header("content-type", "application/json")
                .header("x-csrf-token", "nonce")
                .body(Body::from(body.to_string()))
                .unwrap();
            let res = on.clone().oneshot(req).await.unwrap();
            assert_eq!(res.status(), status);
            assert_eq!(res.headers()[header::CACHE_CONTROL], "no-store");
            let data = axum::body::to_bytes(res.into_body(), 64).await.unwrap();
            assert!(data == r#"{"error":"invalid"}"# || data == r#"{"error":"refused"}"#);
        }
    }

    #[test]
    fn preview_route_validates_urls_and_never_echoes_them() {
        let _lock = super::media::preview_test_lock();
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
            let on = app(true);
            let marker = "SYNTHETIC_PREVIEW_3G";
            for (url, status, code) in [
                (format!("http://example.com/{marker}"), 400, "invalid"),
                (format!("https://example.com:8443/{marker}"), 400, "invalid"),
                (format!("https://user:pass@example.com/{marker}"), 400, "invalid"),
                (format!("https://10.0.0.1/{marker}"), 422, "refused"),
                (format!("https://[::ffff:127.0.0.1]/{marker}"), 422, "refused"),
            ] {
                let req = Request::builder()
                    .method("POST")
                    .uri("/api/bots/native/preview")
                    .header("host", "localhost")
                    .header("cookie", "superlab_session=test")
                    .header("content-type", "application/json")
                    .header("x-csrf-token", "nonce")
                    .body(Body::from(json!({"url":url}).to_string()))
                    .unwrap();
                let res = on.clone().oneshot(req).await.unwrap();
                assert_eq!(res.status(), status, "{url}");
                let data = axum::body::to_bytes(res.into_body(), 64).await.unwrap();
                assert_eq!(data, format!(r#"{{"error":"{code}"}}"#).as_bytes());
                assert!(!data.windows(marker.len()).any(|w| w == marker.as_bytes()));
            }
            let req = Request::builder()
                .method("POST")
                .uri("/api/bots/native/preview")
                .header("host", "localhost")
                .header("cookie", "superlab_session=test")
                .header("content-type", "application/json")
                .header("x-csrf-token", "nonce")
                .body(Body::from(json!({"url":"https://example.com/a.png","extra":1}).to_string()))
                .unwrap();
            assert_eq!(on.oneshot(req).await.unwrap().status(), 400);
        });
    }

    #[test]
    fn interrupt_targets_only_the_current_run_of_a_listed_bot() {
        struct Service;
        impl Transport for Service {
            fn subscribe(self: Arc<Self>, _: &str) -> Reply<upstream::Subscription> {
                Err(Failure::Unavailable)
            }
            fn list(&self, _: Value) -> Reply<Value> {
                Ok(json!([{"threadId":"t1","name":"Main"}]))
            }
            fn set_time_zone(&self, _: &str) -> Reply<()> {
                unreachable!()
            }
            fn shell(&self) -> Reply<Value> {
                Ok(json!({}))
            }
            fn thread(&self, bot: &str) -> Reply<Value> {
                assert_eq!(bot, "t1");
                Ok(json!({"snapshotSequence":7,"hasMoreHistory":false,"projection":{"thread":{"id":bot},
                    "runs":[{"threadId":bot,"id":"done","status":"completed"},{"threadId":bot,"id":"current","status":"running"}],
                    "visibleTurnItems":[]}}))
            }
            fn can_stop(&self) -> bool {
                true
            }
            fn interrupt(&self, frame: String) -> Reply<Outcome> {
                let f: Value = serde_json::from_str(&frame).unwrap();
                assert!(
                    f["tag"] == "orchestration.dispatchCommand"
                        && f["payload"]["type"] == "run.interrupt"
                        && f["payload"]["threadId"] == "t1"
                        && f["payload"]["runId"] == "current"
                );
                Ok(Outcome::Accepted { sequence: 8 })
            }
        }
        let request =
            |id: &str| Stop { bot: id.to_owned(), client_message_id: "12345678-1234-1234-1234-123456789abc".into() };
        assert!(matches!(interrupt(&Service, request("t2")), Err(Failure::Unknown)));
        assert_eq!(interrupt(&Service, request("t1")).unwrap().status(), 200);
    }
}

#[cfg(test)]
mod access_tests {
    use super::*;

    #[test]
    fn read_tickets_require_an_open_chat_in_the_same_session() {
        let chats = OpenChats::default();
        assert!(chats.check(b"a", "one").is_err());
        chats.update(b"a", "device", "one", false);
        assert!(chats.check(b"a", "one").is_ok());
        assert!(chats.check(b"b", "one").is_err());
        assert!(chats.check_open(b"a", None).is_ok());
        assert!(chats.check_open(b"b", None).is_err());
        chats.update(b"a", "device", "two", false);
        assert!(chats.check(b"a", "one").is_err());
        chats.update(b"a", "device", "two", true);
        assert!(chats.check(b"a", "two").is_err());
        assert!(chats.check_open(b"a", None).is_err());
    }

    #[tokio::test]
    async fn editor_presence_expires_and_close_drains_only_that_clients_reads() {
        let editors = OpenEditors::default();
        let signal = |client: &str, open| EditorPresence { client: client.to_owned(), open };
        assert!(editors.update(b"a", signal("bad id", true)).await.is_err());
        editors.update(b"a", signal("device", true)).await.unwrap();
        assert!(editors.acquire(b"b").is_err());
        let read = editors.acquire(b"a").unwrap();
        editors.update(b"a", signal("device", true)).await.unwrap();
        editors.update(b"a", signal("other", false)).await.unwrap();
        assert!(editors.acquire(b"a").is_ok());
        let close = editors.update(b"a", signal("device", false));
        tokio::pin!(close);
        tokio::select! {
            biased;
            _ = &mut close => panic!("closed before the active read completed"),
            _ = std::future::ready(()) => {}
        }
        assert!(editors.acquire(b"a").is_err());
        drop(read);
        close.await.unwrap();
        editors.update(b"a", signal("device", true)).await.unwrap();
        editors.0.lock().unwrap().values_mut().next().unwrap().seen -= Duration::from_secs(61);
        assert!(editors.acquire(b"a").is_err());
    }

    #[test]
    fn agent_tools_do_not_expose_bots() {
        use crate::mcp::{Lab, Server, Submitter};
        let db = || rusqlite::Connection::open_in_memory().unwrap();
        let backend = Lab { vault: None, notes_scope: vec![], db: db(), settings: Default::default() };
        let mut server = Server::new(backend, Submitter::new(db()).unwrap());
        let request = |name: &str, params: Value| json!({"jsonrpc":"2.0","id":1,"method":name,"params":params});
        server.handle(request(
            "initialize",
            json!({"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"0"}}),
        ));
        server.handle(json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
        let result = server.handle(request("tools/list", json!({}))).unwrap();
        let tools = result["result"]["tools"].as_array().unwrap();
        assert!(!tools.is_empty() && tools.iter().all(|t| !t["name"].as_str().unwrap().contains("bot")));
        for name in
            ["bots", "bots.native.call", "/api/bots/native/editor", "/api/bots/native/upload", "/api/bots/native/media"]
        {
            let response = server.handle(request("tools/call", json!({"name":name,"arguments":{}}))).unwrap();
            assert!(response["error"].is_object() || response["result"]["isError"] == true);
        }
    }
}
