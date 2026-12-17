//! Single-admin auth: a random admin token is exchanged for a session cookie
//! (HttpOnly, SameSite=Strict). Unsafe requests must also carry the session's
//! CSRF token in `x-csrf-token` and, when the browser sends them, a same-origin
//! `Origin` / `Sec-Fetch-Site`. Routes that change the fleet also need a token
//! proof from the last [`REAUTH_WINDOW_SECS`].

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::config::Config;
use crate::{ApiError, AppState};

pub const SESSION_TTL_SECS: i64 = 7 * 24 * 60 * 60;
pub const CSRF_HEADER: &str = "x-csrf-token";
/// How long a token proof (login or re-authentication) authorizes sensitive actions.
pub const REAUTH_WINDOW_SECS: i64 = 5 * 60;

/// Present in request extensions on every route behind [`require_session`].
#[derive(Clone, Debug)]
pub struct Session {
    pub csrf_token: String,
    id_hash: Vec<u8>,
    /// Unix seconds of the latest token proof for this session.
    authenticated_at: i64,
}

impl Session {
    /// Fails with 403 [`REAUTH_REQUIRED`] unless the admin token was proven within the window.
    pub fn require_fresh(&self) -> Result<(), ApiError> {
        if now() - self.authenticated_at < REAUTH_WINDOW_SECS {
            return Ok(());
        }
        Err(ApiError::forbidden(REAUTH_REQUIRED))
    }

    /// Stable per-session key for binding short-lived server state to this session.
    pub fn key(&self) -> &[u8] {
        &self.id_hash
    }
}

/// Error message of a 403 that the console answers by asking for the token again.
pub const REAUTH_REQUIRED: &str = "re-authentication required";

pub fn init_schema(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS auth_token (
             id INTEGER PRIMARY KEY CHECK (id = 1),
             hash BLOB NOT NULL,
             created_at INTEGER NOT NULL
         );
         CREATE TABLE IF NOT EXISTS sessions (
             id_hash BLOB PRIMARY KEY,
             csrf_token TEXT NOT NULL,
             created_at INTEGER NOT NULL,
             expires_at INTEGER NOT NULL,
             authenticated_at INTEGER NOT NULL DEFAULT 0
         );",
    )?;
    let has_auth_at: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('sessions') WHERE name = 'authenticated_at')",
        [],
        |r| r.get(0),
    )?;
    if !has_auth_at {
        conn.execute_batch("ALTER TABLE sessions ADD COLUMN authenticated_at INTEGER NOT NULL DEFAULT 0")?;
    }
    Ok(())
}

/// Creates the admin token on first start. Returns the token file path when a
/// new token was written.
pub fn ensure_admin_token(conn: &Connection, config: &Config) -> anyhow::Result<Option<std::path::PathBuf>> {
    let exists: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM auth_token)", [], |r| r.get(0))?;
    if exists {
        return Ok(None);
    }
    reset_admin_token(conn, config).map(Some)
}

/// Replaces the admin token, ends all sessions and writes the new token to the
/// token file (mode 0600). Returns the file path.
pub fn reset_admin_token(conn: &Connection, config: &Config) -> anyhow::Result<std::path::PathBuf> {
    let token = random_token()?;
    let path = config.token_path();
    write_secret_file(&path, &token)?;
    conn.execute(
        "INSERT INTO auth_token (id, hash, created_at) VALUES (1, ?1, ?2)
         ON CONFLICT(id) DO UPDATE SET hash = excluded.hash, created_at = excluded.created_at",
        params![sha256(&token), now()],
    )?;
    conn.execute("DELETE FROM sessions", [])?;
    Ok(path)
}

fn write_secret_file(path: &Path, contents: &str) -> anyhow::Result<()> {
    let mut file = OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(path)?;
    file.set_permissions(fs::Permissions::from_mode(0o600))?;
    writeln!(file, "{contents}")?;
    Ok(())
}

fn verify_admin_token(conn: &Connection, token: &str) -> rusqlite::Result<bool> {
    let stored: Option<Vec<u8>> =
        conn.query_row("SELECT hash FROM auth_token WHERE id = 1", [], |r| r.get(0)).optional()?;
    Ok(stored.is_some_and(|stored| bool::from(stored.ct_eq(&sha256(token)))))
}

fn create_session(conn: &Connection) -> anyhow::Result<(String, String)> {
    let id = random_token()?;
    let csrf = random_token()?;
    let now = now();
    conn.execute("DELETE FROM sessions WHERE expires_at <= ?1", [now])?;
    conn.execute(
        "INSERT INTO sessions (id_hash, csrf_token, created_at, expires_at, authenticated_at) VALUES (?1, ?2, ?3, ?4, ?3)",
        params![sha256(&id), csrf, now, now + SESSION_TTL_SECS],
    )?;
    Ok((id, csrf))
}

fn find_session(conn: &Connection, id: &str) -> rusqlite::Result<Option<Session>> {
    conn.query_row(
        "SELECT csrf_token, id_hash, authenticated_at FROM sessions WHERE id_hash = ?1 AND expires_at > ?2",
        params![sha256(id), now()],
        |r| Ok(Session { csrf_token: r.get(0)?, id_hash: r.get(1)?, authenticated_at: r.get(2)? }),
    )
    .optional()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LoginRequest {
    token: String,
}

#[derive(Serialize)]
pub struct SessionResponse {
    csrf_token: String,
}

pub async fn login(State(state): State<AppState>, Json(body): Json<LoginRequest>) -> Result<Response, ApiError> {
    let token = body.token.trim().to_owned();
    let created = state
        .db
        .call(move |conn| {
            if !verify_admin_token(conn, &token)? {
                return Ok(None);
            }
            create_session(conn).map(Some)
        })
        .await?;
    let Some((id, csrf_token)) = created else {
        return Err(ApiError::unauthorized("invalid token"));
    };
    let cookie = session_cookie(&state.config, &id, SESSION_TTL_SECS);
    Ok(([(header::SET_COOKIE, cookie)], Json(SessionResponse { csrf_token })).into_response())
}

/// Proves the admin token again for the current session, opening the
/// [`REAUTH_WINDOW_SECS`] window. A wrong token leaves the session signed in.
pub async fn reauth(
    State(state): State<AppState>,
    Extension(session): Extension<Session>,
    Json(body): Json<LoginRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let token = body.token.trim().to_owned();
    let ok = state
        .db
        .call(move |conn| {
            if !verify_admin_token(conn, &token)? {
                return Ok(false);
            }
            conn.execute(
                "UPDATE sessions SET authenticated_at = ?1 WHERE id_hash = ?2",
                params![now(), session.id_hash],
            )?;
            Ok(true)
        })
        .await?;
    if !ok {
        return Err(ApiError::forbidden("invalid token"));
    }
    Ok(Json(serde_json::json!({ "ok": true, "valid_secs": REAUTH_WINDOW_SECS })))
}

pub async fn session(State(state): State<AppState>, headers: HeaderMap) -> Result<Json<SessionResponse>, ApiError> {
    let session = load_session(&state, &headers).await?;
    Ok(Json(SessionResponse { csrf_token: session.csrf_token }))
}

pub async fn logout(State(state): State<AppState>, headers: HeaderMap) -> Result<Response, ApiError> {
    if let Some(id) = session_id(&state.config, &headers) {
        state
            .db
            .call(move |conn| {
                conn.execute("DELETE FROM sessions WHERE id_hash = ?1", [sha256(&id)])?;
                Ok(())
            })
            .await?;
    }
    let cookie = session_cookie(&state.config, "", 0);
    Ok(([(header::SET_COOKIE, cookie)], Json(serde_json::json!({ "ok": true }))).into_response())
}

/// Requires a valid session; unsafe methods also require the CSRF header.
pub async fn require_session(State(state): State<AppState>, mut req: Request, next: Next) -> Response {
    let session = match load_session(&state, req.headers()).await {
        Ok(session) => session,
        Err(err) => return err.into_response(),
    };
    if !is_safe(req.method()) {
        let sent = req.headers().get(CSRF_HEADER).map(HeaderValue::as_bytes).unwrap_or_default();
        if !bool::from(sent.ct_eq(session.csrf_token.as_bytes())) {
            return ApiError::forbidden("missing or invalid CSRF token").into_response();
        }
    }
    req.extensions_mut().insert(session);
    next.run(req).await
}

/// Applied to every route: rejects foreign Host headers and cross-site unsafe requests.
pub async fn same_origin_guard(State(state): State<AppState>, req: Request, next: Next) -> Response {
    let headers = req.headers();
    let host = headers.get(header::HOST).and_then(|v| v.to_str().ok()).unwrap_or_default();
    if !state.config.host_allowed(host) {
        return ApiError::forbidden("host not allowed").into_response();
    }
    if !is_safe(req.method()) && !same_origin(headers, host) {
        return ApiError::forbidden("cross-origin request rejected").into_response();
    }
    next.run(req).await
}

fn same_origin(headers: &HeaderMap, host: &str) -> bool {
    if let Some(origin) = headers.get(header::ORIGIN) {
        let origin = origin.to_str().unwrap_or_default();
        let authority = origin.strip_prefix("https://").or_else(|| origin.strip_prefix("http://")).unwrap_or_default();
        return !authority.is_empty() && authority.eq_ignore_ascii_case(host);
    }
    match headers.get("sec-fetch-site").map(HeaderValue::as_bytes) {
        Some(site) => site == b"same-origin" || site == b"none",
        None => true,
    }
}

async fn load_session(state: &AppState, headers: &HeaderMap) -> Result<Session, ApiError> {
    let id = session_id(&state.config, headers).ok_or_else(|| ApiError::unauthorized("not signed in"))?;
    state
        .db
        .call(move |conn| Ok(find_session(conn, &id)?))
        .await?
        .ok_or_else(|| ApiError::unauthorized("not signed in"))
}

fn session_id(config: &Config, headers: &HeaderMap) -> Option<String> {
    let name = config.session_cookie_name();
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(k, v)| *k == name && !v.is_empty())
        .map(|(_, v)| v.to_owned())
}

fn session_cookie(config: &Config, value: &str, max_age: i64) -> HeaderValue {
    let secure = if config.secure_cookies { "; Secure" } else { "" };
    let cookie = format!(
        "{}={value}; Path=/; HttpOnly; SameSite=Strict; Max-Age={max_age}{secure}",
        config.session_cookie_name()
    );
    HeaderValue::from_str(&cookie).expect("cookie is ASCII")
}

fn is_safe(method: &Method) -> bool {
    matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS)
}

pub(crate) fn random_token() -> std::io::Result<String> {
    let mut bytes = [0u8; 32];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

fn sha256(value: &str) -> Vec<u8> {
    Sha256::digest(value.as_bytes()).to_vec()
}

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        init_schema(&conn).unwrap();
        conn
    }

    #[test]
    fn token_verifies_and_sessions_resolve() {
        let conn = db();
        conn.execute("INSERT INTO auth_token VALUES (1, ?1, 0)", [sha256("secret")]).unwrap();
        assert!(verify_admin_token(&conn, "secret").unwrap());
        assert!(!verify_admin_token(&conn, "wrong").unwrap());

        let (id, csrf) = create_session(&conn).unwrap();
        assert_eq!(find_session(&conn, &id).unwrap().unwrap().csrf_token, csrf);
        assert!(find_session(&conn, "other").unwrap().is_none());
    }

    #[test]
    fn sensitive_actions_need_a_recent_token_proof() {
        let conn = db();
        let (id, _) = create_session(&conn).unwrap();
        assert!(find_session(&conn, &id).unwrap().unwrap().require_fresh().is_ok());
        conn.execute("UPDATE sessions SET authenticated_at = ?1", [now() - REAUTH_WINDOW_SECS]).unwrap();
        let err = find_session(&conn, &id).unwrap().unwrap().require_fresh().unwrap_err();
        assert_eq!((err.status.as_u16(), err.message.as_str()), (403, REAUTH_REQUIRED));
    }

    #[test]
    fn origin_must_match_host() {
        let mut h = HeaderMap::new();
        assert!(same_origin(&h, "localhost:8080"));
        h.insert("sec-fetch-site", HeaderValue::from_static("cross-site"));
        assert!(!same_origin(&h, "localhost:8080"));
        h.insert(header::ORIGIN, HeaderValue::from_static("http://localhost:8080"));
        assert!(same_origin(&h, "localhost:8080"));
        h.insert(header::ORIGIN, HeaderValue::from_static("http://evil.example"));
        assert!(!same_origin(&h, "localhost:8080"));
        h.insert(header::ORIGIN, HeaderValue::from_static("null"));
        assert!(!same_origin(&h, "localhost:8080"));
    }
}
