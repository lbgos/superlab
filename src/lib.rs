#[macro_use]
mod notes_profile;

pub mod activity;
pub mod advice;
pub mod agent_log;
mod ask;
pub mod auth;
pub mod backup;
pub mod bots;
pub mod cliproxy;
pub mod config;
pub mod fleet;
pub mod forge;
pub mod history;
mod home;
mod local_models;
pub mod maintenance;
pub mod mcp;
pub mod mcp_socket;
pub mod notes;
mod notes_http;
pub mod ops;
pub mod power;
pub mod quotas;
mod services;
pub mod status;
mod status_http;
pub mod usage_feed;
mod web;

use std::fs::{self, DirBuilder};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Context;
use axum::extract::{DefaultBodyLimit, Request};
use axum::http::{HeaderName, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router, middleware};
use rusqlite::Connection;
use tower_http::set_header::SetResponseHeaderLayer;
use tower_http::trace::TraceLayer;

use crate::config::{BackupCommand, Cli, Command, Config};
use crate::notes::Vault;
use crate::status::{Monitor, Settings};

#[derive(Clone)]
pub struct AppState {
    pub config: Arc<Config>,
    pub db: Db,
    /// Present when `--notes-root` is set.
    pub notes: Option<Arc<Vault>>,
    pub monitor: Arc<Monitor>,
    /// Present when `SUPERLAB_OPS_CONFIG` is set.
    pub ops: Option<Arc<ops::Ops>>,
    /// Present when `SUPERLAB_TRIAGE_CONFIG` is set.
    pub advice: Option<Arc<advice::Advisor>>,
    /// Present when `SUPERLAB_BOTS_CONFIG` is set.
    pub bots: Option<Arc<bots::Bots>>,
    /// Present when `SUPERLAB_POWER_CONFIG` is set.
    pub power: Option<Arc<power::Power>>,
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn open_conn(path: &Path) -> anyhow::Result<Connection> {
    let conn = Connection::open(path).with_context(|| format!("open {}", path.display()))?;
    conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA foreign_keys = ON; PRAGMA busy_timeout = 5000;")?;
    auth::init_schema(&conn)?;
    activity::init_schema(&conn)?;
    mcp::init_schema(&conn)?;
    status::init_schema(&conn)?;
    history::init_schema(&conn)?;
    power::init_schema(&conn)?;
    Ok(conn)
}

/// SQLite handle shared by all modules. Queries run on the blocking pool.
#[derive(Clone)]
pub struct Db(Arc<Mutex<Connection>>);

impl Db {
    /// Opens the database and creates every module's tables.
    pub fn open(path: &Path) -> anyhow::Result<Self> {
        Ok(Self(Arc::new(Mutex::new(open_conn(path)?))))
    }

    pub async fn call<F, R>(&self, f: F) -> anyhow::Result<R>
    where
        F: FnOnce(&mut Connection) -> anyhow::Result<R> + Send + 'static,
        R: Send + 'static,
    {
        let conn = self.0.clone();
        tokio::task::spawn_blocking(move || {
            let mut conn = conn.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            f(&mut conn)
        })
        .await?
    }
}

/// JSON error body: `{"error": "..."}`. Internal errors are logged, not exposed.
#[derive(Debug)]
pub struct ApiError {
    pub status: StatusCode,
    pub message: String,
}

impl ApiError {
    pub fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self { status, message: message.into() }
    }
    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, message)
    }
    pub fn unauthorized(message: impl Into<String>) -> Self {
        Self::new(StatusCode::UNAUTHORIZED, message)
    }
    pub fn forbidden(message: impl Into<String>) -> Self {
        Self::new(StatusCode::FORBIDDEN, message)
    }
    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, message)
    }
}

impl From<anyhow::Error> for ApiError {
    fn from(err: anyhow::Error) -> Self {
        tracing::error!("{err:#}");
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, "internal error")
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, Json(serde_json::json!({ "error": self.message }))).into_response()
    }
}

pub async fn run(cli: Cli) -> anyhow::Result<()> {
    if let Some(Command::McpConnect { socket }) = &cli.command {
        let socket = socket.clone();
        let bridge = move || mcp_socket::bridge(&socket, std::io::stdin(), std::io::stdout());
        return tokio::task::spawn_blocking(bridge).await?;
    }
    // Everything this process creates (database, token, backups, restores) is owner-only.
    // SAFETY: umask has no memory-safety preconditions.
    unsafe { libc::umask(0o077) };
    let config = cli.config;
    let command = cli.command.unwrap_or(Command::Serve);
    if let Command::Ops(args) = command {
        return tokio::task::spawn_blocking(move || ops::run_cli(args)).await?;
    }
    if let Command::Backup(cmd) = command {
        return tokio::task::spawn_blocking(move || backup_command(&config, cmd)).await?;
    }
    create_data_dir(&config)?;
    if command == Command::ResetToken {
        let db = Db::open(&config.db_path())?;
        let path = db.call(move |conn| auth::reset_admin_token(conn, &config)).await?;
        println!("New admin token written to {}. All sessions ended.", path.display());
        return Ok(());
    }
    let settings = Settings::load(config.status_config.as_deref())?;
    match command {
        Command::Mcp { notes_scope } => {
            tokio::task::spawn_blocking(move || mcp_command(&config, settings, notes_scope)).await?
        }
        Command::Heartbeat { kind, id, state, model, metrics } => {
            let metrics = metrics
                .iter()
                .map(|m| {
                    let (k, v) = m.split_once('=').context("metric must be NAME=VALUE")?;
                    Ok((k.to_owned(), v.parse::<f64>().context("metric value must be a number")?))
                })
                .collect::<anyhow::Result<_>>()?;
            let hb = activity::HeartbeatIn { kind, id, state, model, metrics };
            let db = Db::open(&config.db_path())?;
            let track = settings.track_sessions;
            db.call(move |conn| activity::ingest(conn, track, &hb, now())).await?;
            Ok(())
        }
        Command::Status { collect } => {
            let (db, monitor) = open_monitor(&config, settings, collect).await?;
            println!("{}", serde_json::to_string_pretty(&monitor.status(&db).await?)?);
            Ok(())
        }
        Command::Triage { max_bytes } => {
            let (db, monitor) = open_monitor(&config, settings, false).await?;
            println!("{}", status::triage_input(&monitor.status(&db).await?, max_bytes)?);
            Ok(())
        }
        Command::Serve => serve(config, settings).await,
        Command::Backup(_) | Command::Ops(_) | Command::ResetToken | Command::McpConnect { .. } => {
            unreachable!("handled above")
        }
    }
}

async fn open_monitor(config: &Config, settings: Settings, collect: bool) -> anyhow::Result<(Db, Arc<Monitor>)> {
    let db = Db::open(&config.db_path())?;
    let cache = {
        let settings = settings.clone();
        db.call(move |conn| status::load_cache(conn, &settings)).await?
    };
    let monitor = Arc::new(Monitor::new(settings, cache));
    if collect {
        monitor.refresh(&db, None).await?;
    }
    Ok((db, monitor))
}

async fn serve(config: Config, settings: Settings) -> anyhow::Result<()> {
    let (db, monitor) = open_monitor(&config, settings, false).await?;
    let token_file = {
        let config = config.clone();
        db.call(move |conn| auth::ensure_admin_token(conn, &config)).await?
    };
    if let Some(path) = token_file {
        tracing::info!("admin token written to {}", path.display());
    }
    if config.bind.ip().is_unspecified() && config.allowed_hosts.is_empty() {
        tracing::warn!("listening on all interfaces; pass --allowed-host to accept non-loopback Host headers");
    }
    let notes = match &config.notes_root {
        Some(_) => {
            let vault = open_vault(&config)?;
            tracing::info!("notes vault at {}", vault.config().root.display());
            Some(Arc::new(vault))
        }
        None => None,
    };
    if let Some(vault) = &notes {
        let (db, vault, scope) = (config.db_path(), vault.clone(), config.mcp_notes_scope.clone());
        if let Err(e) = tokio::task::spawn_blocking(move || write_legacy_notes(&db, &vault, scope)).await {
            tracing::error!("legacy note proposals left pending: {e}");
        }
    }

    let ops = tokio::task::spawn_blocking(ops::Ops::from_env).await??;
    if let Some(ops) = &ops {
        ops::Ops::start_expiry(ops);
    }
    let _mcp = match &config.mcp_socket {
        Some(path) => {
            let (db, vault, scope, settings) =
                (config.db_path(), notes.clone(), config.mcp_notes_scope.clone(), monitor.settings.clone());
            let ops = ops.clone();
            let ep = mcp_socket::Endpoint::bind(path, move || {
                mcp_server(&db, vault.clone(), scope.clone(), settings.clone()).map(|s| s.with_ops(ops.clone()))
            })?;
            tracing::info!("MCP on {}", path.display());
            Some(ep)
        }
        None => None,
    };
    let advice = advice::Advisor::from_env()?;
    let bots = bots::Bots::from_env()?;
    let power = power::Power::from_env(&monitor.settings, ops.clone())?;
    if let Some(p) = &power {
        let settled = db.call(|conn| power::settle_interrupted(conn, fleet::unix_micros())).await?;
        if settled > 0 {
            tracing::warn!("{settled} power operation(s) interrupted by a restart are now unknown");
        }
        tracing::info!("power: {} targets", p.target_count());
    }
    let listener = tokio::net::TcpListener::bind(config.bind).await.with_context(|| format!("bind {}", config.bind))?;
    tracing::info!("listening on http://{}", listener.local_addr()?);
    tracing::info!("collecting {} hosts every {}s", monitor.settings.hosts.len(), monitor.settings.interval_secs);
    Arc::clone(&monitor).spawn(db.clone(), power.clone());
    let state = AppState { config: Arc::new(config), db, notes, monitor, ops, advice, bots, power };
    axum::serve(listener, router(state))
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}

/// Writes note requests left pending by the old review flow to Inbox.md when MCP may
/// append there. Logs counts only; a failure leaves them pending for the next start.
fn write_legacy_notes(db: &Path, vault: &Vault, scope: Vec<String>) {
    let shared = notes::Access { read: scope, write: vec![] }.can_read("Inbox.md");
    let done = open_conn(db).and_then(mcp::Submitter::new).and_then(|q| {
        if shared {
            q.write_legacy_notes(vault)
        } else {
            Ok(mcp::LegacyNotes { left: q.legacy_note_count()?, ..Default::default() })
        }
    });
    match done {
        Ok(mcp::LegacyNotes { written: 0, archived: 0, left: 0 }) => {}
        Ok(n) if shared => tracing::info!(
            "legacy note proposals: {} written to Inbox.md, {} archived as invalid, {} skipped and left pending",
            n.written,
            n.archived,
            n.left
        ),
        Ok(n) => tracing::warn!("{} legacy note proposals left pending: Inbox.md is not shared with MCP", n.left),
        Err(e) => tracing::error!("legacy note proposals left pending: {e:#}"),
    }
}

/// Blocking stdio loop. Stdout carries only JSON-RPC.
fn mcp_command(config: &Config, settings: Settings, notes_scope: Vec<String>) -> anyhow::Result<()> {
    let vault = match &config.notes_root {
        Some(_) if !notes_scope.is_empty() => Some(Arc::new(open_vault(config)?)),
        _ => None,
    };
    let ops = ops::Ops::from_env()?;
    if let Some(ops) = &ops {
        ops::Ops::start_expiry(ops);
    }
    let mut server = mcp_server(&config.db_path(), vault, notes_scope, settings)?.with_ops(ops);
    server.serve(std::io::stdin().lock(), std::io::stdout().lock())
}

fn mcp_server(
    db: &Path,
    vault: Option<Arc<Vault>>,
    notes_scope: Vec<String>,
    settings: Settings,
) -> anyhow::Result<mcp::Server<mcp::Lab>> {
    let lab = mcp::Lab { vault, notes_scope, db: open_conn(db)?, settings };
    Ok(mcp::Server::new(lab, mcp::Submitter::new(open_conn(db)?)?))
}

fn create_data_dir(config: &Config) -> anyhow::Result<()> {
    let dir = &config.data_dir;
    DirBuilder::new().recursive(true).mode(0o700).create(dir).with_context(|| format!("create {}", dir.display()))?;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

fn open_vault(config: &Config) -> anyhow::Result<Vault> {
    let root = config.notes_root.clone().context("--notes-root is required")?;
    let mut cfg = notes::Config::new(root);
    cfg.lock_file = Some(config.notes_lock_path());
    Vault::open(cfg)
}

fn backup_command(config: &Config, cmd: BackupCommand) -> anyhow::Result<()> {
    match cmd {
        BackupCommand::Create { dest } => {
            create_data_dir(config)?;
            let vault = open_vault(config)?;
            let db = config.db_path();
            let spec = backup::Spec {
                notes: vault.config().root.clone(),
                sqlite: db.is_file().then_some(db).into_iter().chain(ops_dbs()?).collect(),
                dest,
            };
            // Blocks note saves for the duration so notes and database are captured together.
            let _lock = vault.write_lock()?;
            let out = backup::create(&spec)?;
            println!("backup written to {}", out.display());
        }
        BackupCommand::Verify { backup } => {
            let m = backup::verify(&backup)?;
            println!("backup ok: {} notes, {} databases", m.notes.len(), m.sqlite.len());
        }
        BackupCommand::Restore { backup, target } => {
            for live in [Some(&config.data_dir), config.notes_root.as_ref()].into_iter().flatten() {
                anyhow::ensure!(!is_within(&target, live), "restore target must be outside {}", live.display());
            }
            let m = backup::restore(&backup, &target)?;
            println!("restored {} notes into {}", m.notes.len(), target.display());
        }
    }
    Ok(())
}

/// Job queue and maintenance databases named by `SUPERLAB_OPS_CONFIG`, when set.
fn ops_dbs() -> anyhow::Result<Vec<PathBuf>> {
    Ok(ops::Ops::from_env()?.map(|o| o.durable_dbs()).unwrap_or_default())
}

/// Whether `path` (which may not exist yet) lies inside the existing directory `dir`.
fn is_within(path: &Path, dir: &Path) -> bool {
    let Ok(dir) = fs::canonicalize(dir) else { return false };
    let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut probe: &Path = &abs;
    let mut rest = PathBuf::new();
    loop {
        if let Ok(real) = fs::canonicalize(probe) {
            return real.join(&rest).starts_with(&dir);
        }
        let (Some(parent), Some(name)) = (probe.parent(), probe.file_name()) else { return false };
        rest = Path::new(name).join(&rest);
        probe = parent;
    }
}

pub fn router(state: AppState) -> Router {
    let protected = Router::new()
        .route("/api/auth/logout", post(auth::logout))
        .route("/api/auth/reauth", post(auth::reauth))
        .merge(api_modules())
        .merge(services::router(&state))
        .merge(home::router(&state))
        .merge(local_models::router(&state))
        .merge(ops::router(state.ops.clone()))
        .merge(advice::router(state.advice.clone()))
        .merge(bots::router(state.bots.clone()))
        .merge(power::router(state.power.clone()))
        .route_layer(middleware::from_fn_with_state(state.clone(), auth::require_session));

    Router::new()
        .route("/api/health", get(health))
        .route("/api/auth/login", post(auth::login))
        .route("/api/auth/session", get(auth::session))
        .merge(protected)
        .fallback(static_asset)
        .layer(middleware::from_fn_with_state(state.clone(), auth::same_origin_guard))
        .layer(DefaultBodyLimit::max(1 << 20))
        .layer(security_header(header::CONTENT_SECURITY_POLICY, CSP))
        .layer(security_header(header::X_CONTENT_TYPE_OPTIONS, "nosniff"))
        .layer(security_header(header::X_FRAME_OPTIONS, "DENY"))
        .layer(security_header(header::REFERRER_POLICY, "no-referrer"))
        .layer(security_header(header::CACHE_CONTROL, "no-store"))
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}

/// Authenticated feature routes. Each module contributes a `Router<AppState>`
/// under `/api/<module>`; handlers can take `Extension<auth::Session>`.
fn api_modules() -> Router<AppState> {
    Router::new()
        .merge(notes_http::router())
        .merge(ask::register(status_http::router()))
        .merge(cliproxy::router())
        .merge(quotas::router())
}

async fn health() -> Json<serde_json::Value> {
    Json(serde_json::json!({ "ok": true, "version": env!("CARGO_PKG_VERSION") }))
}

const CSP: &str = "default-src 'self'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'; object-src 'none'";

fn security_header(name: HeaderName, value: &'static str) -> SetResponseHeaderLayer<HeaderValue> {
    SetResponseHeaderLayer::if_not_present(name, HeaderValue::from_static(value))
}

async fn static_asset(req: Request) -> Response {
    let path = req.uri().path();
    if path.starts_with("/api/") || path == "/api" {
        return ApiError::not_found("no such endpoint").into_response();
    }
    if !matches!(*req.method(), Method::GET | Method::HEAD) {
        return ApiError::new(StatusCode::METHOD_NOT_ALLOWED, "method not allowed").into_response();
    }
    let asset = web::asset(path);
    ([(header::CONTENT_TYPE, asset.content_type), (header::CACHE_CONTROL, "no-cache")], asset.body).into_response()
}
