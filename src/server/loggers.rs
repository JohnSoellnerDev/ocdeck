//! Log-Level zur Laufzeit (siehe `actuator`).

use axum::{
    extract::{Query, State},
    Json,
};

use super::{ok, ApiResult, AppState, Scope};
use crate::actuator::{self, Applied, View};

pub(super) async fn view(State(app): State<AppState>, Query(q): Query<Scope>) -> ApiResult<View> {
    Ok(Json(actuator::view(&app.oc, &app.actuators, &q.workload()?).await?))
}

pub(super) async fn expose(State(app): State<AppState>, Json(q): Json<Scope>) -> ApiResult {
    let w = q.workload()?;
    app.settings.ensure_writable(w.context())?;
    actuator::expose(&app.oc, &w).await?;
    ok()
}

pub(super) async fn conceal(State(app): State<AppState>, Json(q): Json<Scope>) -> ApiResult {
    let w = q.workload()?;
    app.settings.ensure_writable(w.context())?;
    actuator::conceal(&app.oc, &w).await?;
    ok()
}

pub(super) async fn set_level(State(app): State<AppState>, Json(q): Json<Scope>) -> ApiResult<Applied> {
    let (w, logger, level) = (q.workload()?, q.logger()?, q.level()?);
    app.settings.ensure_writable(w.context())?;
    Ok(Json(actuator::set_level(&app.oc, &app.actuators, &w, logger, level).await?))
}
