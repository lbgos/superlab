//! `/api/status`, `/api/history`, `/api/heartbeats` and the agent activity log.

use axum::extract::{Query, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;

use crate::activity::{self, Heartbeat, HeartbeatIn};
use crate::agent_log;
use crate::history::{self, History};
use crate::mcp::{self, Proposal, Status as ProposalStatus};
use crate::status::Status;
use crate::{ApiError, AppState, now};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/status", get(status))
        .route("/api/history", get(history_route))
        .route("/api/heartbeats", post(heartbeat))
        .route("/api/proposals", get(proposals))
        .route("/api/activity", get(activity_log))
}

async fn status(State(s): State<AppState>) -> Result<Json<Status>, ApiError> {
    let mut snapshot = s.monitor.status(&s.db).await?;
    if let Some(power) = s.power {
        snapshot =
            s.db.call(move |conn| {
                crate::power::reconcile(&power, conn, &mut snapshot)?;
                Ok(snapshot)
            })
            .await?;
    }
    Ok(Json(snapshot))
}

async fn heartbeat(State(s): State<AppState>, Json(hb): Json<HeartbeatIn>) -> Result<Json<Heartbeat>, ApiError> {
    let track = s.monitor.settings.track_sessions;
    let out = s.db.call(move |conn| Ok(activity::ingest(conn, track, &hb, now()).map_err(|e| e.to_string()))).await?;
    out.map(Json).map_err(ApiError::bad_request)
}

#[derive(Deserialize)]
struct HistoryQuery {
    minutes: Option<u32>,
}

async fn history_route(State(s): State<AppState>, Query(q): Query<HistoryQuery>) -> Result<Json<History>, ApiError> {
    let hosts: Vec<_> = s.monitor.settings.hosts.iter().map(|h| (h.id.clone(), h.kind)).collect();
    let (minutes, interval) = (q.minutes.unwrap_or(60), s.monitor.settings.interval_secs);
    Ok(Json(s.db.call(move |conn| history::read(conn, &hosts, minutes, interval, now())).await?))
}

/// Old clients ask for `pending`, `approved` or `rejected`.
#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum ListStatus {
    Pending,
    Approved,
    Rejected,
}

#[derive(Deserialize)]
struct ListQuery {
    status: Option<ListStatus>,
    limit: Option<usize>,
}

/// Approvals and rejections from before review was removed. Nothing waits for review, so
/// `pending` is always empty; recorded requests are listed by `/api/activity`.
async fn proposals(State(s): State<AppState>, Query(q): Query<ListQuery>) -> Result<Json<Vec<Proposal>>, ApiError> {
    let limit = q.limit.unwrap_or(50);
    let status = match q.status {
        Some(ListStatus::Pending) => return Ok(Json(vec![])),
        Some(ListStatus::Approved) => Some(ProposalStatus::Approved),
        Some(ListStatus::Rejected) => Some(ProposalStatus::Rejected),
        None => None,
    };
    Ok(Json(s.db.call(move |conn| mcp::history(conn, status, limit)).await?))
}

#[derive(Deserialize)]
struct ActivityQuery {
    limit: Option<usize>,
    before: Option<String>,
}

/// What agents did through the hub, newest first, read-only.
async fn activity_log(
    State(s): State<AppState>,
    Query(q): Query<ActivityQuery>,
) -> Result<Json<agent_log::Page>, ApiError> {
    let before = match q.before.as_deref() {
        Some(c) => Some(agent_log::Cursor::parse(c).map_err(|e| ApiError::bad_request(e.to_string()))?),
        None => None,
    };
    let limit = q.limit.unwrap_or(agent_log::DEFAULT_LIMIT);
    if !(1..=agent_log::MAX_LIMIT).contains(&limit) {
        return Err(ApiError::bad_request(format!("limit must be 1-{}", agent_log::MAX_LIMIT)));
    }
    Ok(Json(s.db.call(move |conn| agent_log::list(conn, before, limit)).await?))
}
