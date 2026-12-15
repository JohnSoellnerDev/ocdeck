//! Debugging in the pod (see `crate::debug`).

use axum::{extract::State, Json};
use serde_json::json;

use super::{ok, ApiResult, AppState, Scope};
use crate::debug::{self, Session};

pub(super) async fn sessions(State(app): State<AppState>) -> ApiResult {
    Ok(Json(json!({"sessions": app.debug.list()})))
}

pub(super) async fn start(State(app): State<AppState>, Json(q): Json<Scope>) -> ApiResult<Session> {
    let w = q.workload_to_change(&app.settings)?;
    Ok(Json(debug::start(&app.oc, &app.debug, &app.forwards, &app.settings, &w).await?))
}

/// Only opens the forward, for example when the agent was already on before ocdeck started.
pub(super) async fn connect(State(app): State<AppState>, Json(q): Json<Scope>) -> ApiResult<Session> {
    Ok(Json(app.debug.connect(&app.forwards, &app.settings, &q.workload()?)?))
}

/// Only closes the forward. The agent stays in the workload. Works in read-only mode too.
pub(super) async fn disconnect(State(app): State<AppState>, Json(q): Json<Scope>) -> ApiResult {
    app.debug.disconnect(&app.forwards, &q.workload()?).await;
    ok()
}

pub(super) async fn stop(State(app): State<AppState>, Json(q): Json<Scope>) -> ApiResult {
    let w = q.workload_to_change(&app.settings)?;
    debug::stop(&app.oc, &app.debug, &app.forwards, &w).await?;
    ok()
}
