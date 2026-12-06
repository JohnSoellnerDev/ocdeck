//! Debuggen im Pod (siehe `crate::debug`).

use axum::{extract::State, Json};
use serde_json::json;

use super::{ok, ApiResult, AppState, Scope};
use crate::debug::{self, Session};

pub(super) async fn sessions(State(app): State<AppState>) -> ApiResult {
    Ok(Json(json!({"sessions": app.debug.list()})))
}

pub(super) async fn start(State(app): State<AppState>, Json(q): Json<Scope>) -> ApiResult<Session> {
    let w = q.workload()?;
    app.settings.ensure_writable(w.context())?;
    debug::enable(&app.oc, &w).await?;
    Ok(Json(app.debug.connect(&app.forwards, &app.settings, &w)?))
}

/// Öffnet nur den Forward, etwa wenn der Agent schon vor dem Start von ocdeck eingeschaltet war.
pub(super) async fn connect(State(app): State<AppState>, Json(q): Json<Scope>) -> ApiResult<Session> {
    Ok(Json(app.debug.connect(&app.forwards, &app.settings, &q.workload()?)?))
}

/// Schließt nur den Forward; der Agent bleibt im Workload. Geht auch im Schreibschutz.
pub(super) async fn disconnect(State(app): State<AppState>, Json(q): Json<Scope>) -> ApiResult {
    app.debug.disconnect(&app.forwards, &q.workload()?).await;
    ok()
}

pub(super) async fn stop(State(app): State<AppState>, Json(q): Json<Scope>) -> ApiResult {
    let w = q.workload()?;
    app.settings.ensure_writable(w.context())?;
    app.debug.disconnect(&app.forwards, &w).await;
    debug::disable(&app.oc, &w).await?;
    ok()
}
