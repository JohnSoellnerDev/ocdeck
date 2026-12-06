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
    actuator::expose(&app.oc, &q.workload_to_change(&app.settings)?).await?;
    ok()
}

pub(super) async fn conceal(State(app): State<AppState>, Json(q): Json<Scope>) -> ApiResult {
    actuator::conceal(&app.oc, &q.workload_to_change(&app.settings)?).await?;
    ok()
}

pub(super) async fn set_level(State(app): State<AppState>, Json(q): Json<Scope>) -> ApiResult<Applied> {
    let (logger, level) = (q.logger()?, q.level()?);
    Ok(Json(actuator::set_level(&app.oc, &app.actuators, &q.workload_to_change(&app.settings)?, logger, level).await?))
}
