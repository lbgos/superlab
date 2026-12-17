//! `/api/notes` routes over the vault. Vault calls block on disk and git, so
//! they run on the blocking pool.

use std::sync::Arc;

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};

use crate::notes::{Access, Entry, Hit, Links, Note, NoteError, Vault};
use crate::{ApiError, AppState};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/notes", get(list).put(save))
        .route("/api/notes/search", get(search))
        .route("/api/notes/read", get(read))
        .route("/api/notes/links", get(links))
}

#[derive(Deserialize)]
struct ListQuery {
    #[serde(default)]
    prefix: String,
    limit: Option<usize>,
}

#[derive(Deserialize)]
struct SearchQuery {
    q: String,
    limit: Option<usize>,
}

#[derive(Deserialize)]
struct PathQuery {
    path: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SaveRequest {
    path: String,
    /// Revision the edit is based on; `null` creates a new note.
    revision: Option<String>,
    body: String,
    #[serde(default)]
    message: String,
}

#[derive(Serialize)]
struct SaveResponse {
    #[serde(flatten)]
    note: Note,
    commit: Option<String>,
    commit_error: Option<String>,
}

const DEFAULT_LIMIT: usize = 20;

async fn list(State(s): State<AppState>, Query(q): Query<ListQuery>) -> Result<Json<Vec<Entry>>, NotesError> {
    let limit = q.limit.unwrap_or(DEFAULT_LIMIT);
    with_vault(&s, move |v| Ok(v.list(&Access::full(), &q.prefix, limit))).await
}

async fn search(State(s): State<AppState>, Query(q): Query<SearchQuery>) -> Result<Json<Vec<Hit>>, NotesError> {
    let limit = q.limit.unwrap_or(DEFAULT_LIMIT);
    with_vault(&s, move |v| Ok(v.search(&Access::full(), &q.q, limit))).await
}

async fn read(State(s): State<AppState>, Query(q): Query<PathQuery>) -> Result<Json<Note>, NotesError> {
    with_vault(&s, move |v| v.read(&Access::full(), &q.path)).await
}

async fn links(State(s): State<AppState>, Query(q): Query<PathQuery>) -> Result<Json<Links>, NotesError> {
    with_vault(&s, move |v| v.links(&Access::full(), &q.path)).await
}

async fn save(State(s): State<AppState>, Json(req): Json<SaveRequest>) -> Result<Json<SaveResponse>, NotesError> {
    with_vault(&s, move |v| {
        let acc = Access::full();
        let saved = v.save(&acc, &req.path, &req.body, req.revision.as_deref(), &req.message)?;
        let note = v.read(&acc, &saved.path)?;
        Ok(SaveResponse { note, commit: saved.commit, commit_error: saved.commit_error })
    })
    .await
}

async fn with_vault<T, F>(state: &AppState, f: F) -> Result<Json<T>, NotesError>
where
    F: FnOnce(&Vault) -> anyhow::Result<T> + Send + 'static,
    T: Send + 'static,
{
    let vault: Arc<Vault> =
        state.notes.clone().ok_or_else(|| NotesError::Api(ApiError::not_found("notes are not configured")))?;
    let out = tokio::task::spawn_blocking(move || f(&vault))
        .await
        .map_err(|e| NotesError::Api(anyhow::Error::from(e).into()))?;
    out.map(Json).map_err(NotesError::from)
}

enum NotesError {
    Api(ApiError),
    Conflict(Option<String>),
}

impl From<anyhow::Error> for NotesError {
    fn from(err: anyhow::Error) -> Self {
        let Some(note_err) = err.downcast_ref::<NoteError>() else {
            return Self::Api(err.into());
        };
        Self::Api(match note_err {
            NoteError::NotFound => ApiError::not_found("note not found"),
            NoteError::Denied(m) => ApiError::forbidden(format!("access denied: {m}")),
            NoteError::Invalid(m) => ApiError::bad_request(m.clone()),
            NoteError::Conflict { current } => return Self::Conflict(current.clone()),
        })
    }
}

impl IntoResponse for NotesError {
    fn into_response(self) -> Response {
        match self {
            Self::Api(e) => e.into_response(),
            Self::Conflict(revision) => (
                StatusCode::CONFLICT,
                Json(serde_json::json!({ "error": "note changed since it was read", "revision": revision })),
            )
                .into_response(),
        }
    }
}
