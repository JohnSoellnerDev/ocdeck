//! Local runs (see `localrun`).

use std::{collections::BTreeMap, path::PathBuf};

use axum::{
    extract::{Path, Query, State},
    Json,
};
use serde::Deserialize;
use serde_json::json;

use super::{ok, ApiResult, AppState, Scope};
use crate::{
    intellij::{self, Project},
    localrun::{self, Preview, Run, Saved},
    Error,
};

/// A local run as the UI gives it. The run's details are separate fields and not an embedded
/// `localrun::Choice`, because under `flatten` the ports could not be read (serde doesn't
/// convert numbers as keys there).
#[derive(Deserialize)]
pub(super) struct LocalInput {
    /// The workload in `context`, `namespace` and `target`, checked as in any other request.
    #[serde(flatten)]
    scope: Scope,
    #[serde(default)]
    project: String,
    #[serde(default)]
    main_class: String,
    #[serde(default)]
    module: String,
    #[serde(default)]
    intercept: bool,
    #[serde(default)]
    ports: BTreeMap<u16, u16>,
}

fn local_id(id: &str) -> Result<&str, Error> {
    if localrun::valid_id(id) {
        Ok(id)
    } else {
        Err(Error::invalid("Invalid ID."))
    }
}

pub(super) async fn runs(State(app): State<AppState>) -> ApiResult {
    Ok(Json(json!({"runs": app.local.list(), "setups": app.settings.get().local})))
}

pub(super) async fn preview(State(app): State<AppState>, Json(input): Json<LocalInput>) -> ApiResult<Preview> {
    let w = input.scope.workload()?;
    Ok(Json(localrun::preview(&app, &w, input.ports).await?))
}

#[derive(Deserialize)]
pub(super) struct ProjectQuery {
    path: String,
    #[serde(default)]
    name: String,
}

/// Main class and module in a project folder.
pub(super) async fn project(Query(q): Query<ProjectQuery>) -> ApiResult<Project> {
    let path = PathBuf::from(q.path.trim());
    if !path.is_absolute() {
        return Err(Error::invalid("Give the full path of the project."));
    }
    Ok(Json(intellij::detect(path, q.name).await?))
}

pub(super) async fn setup(State(app): State<AppState>, Json(input): Json<LocalInput>) -> ApiResult<Saved> {
    let w = input.scope.workload()?;
    let LocalInput { project, main_class, module, intercept, ports, .. } = input;
    Ok(Json(localrun::save(&app, &w, localrun::Choice { project, main_class, module, intercept, ports }).await?))
}

pub(super) async fn prepare(State(app): State<AppState>, Path(id): Path<String>) -> ApiResult<Run> {
    Ok(Json(localrun::prepare(&app, local_id(&id)?).await?))
}

pub(super) async fn back(State(app): State<AppState>, Path(id): Path<String>) -> ApiResult {
    localrun::back(&app, local_id(&id)?).await?;
    ok()
}

pub(super) async fn stop(State(app): State<AppState>, Path(id): Path<String>) -> ApiResult {
    localrun::stop(&app, local_id(&id)?).await?;
    ok()
}

pub(super) async fn remove(State(app): State<AppState>, Path(id): Path<String>) -> ApiResult {
    localrun::remove(&app, local_id(&id)?).await?;
    ok()
}

pub(super) async fn restore(State(app): State<AppState>, Json(q): Json<Scope>) -> ApiResult {
    localrun::restore(&app, &q.workload_to_change(&app.settings)?).await?;
    ok()
}
