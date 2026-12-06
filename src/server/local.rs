//! Lokale Starts (siehe `localrun`).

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

/// Ein lokaler Start, wie ihn die Oberfläche angibt. Die Angaben zum Start stehen einzeln da und
/// nicht als eingebettetes `localrun::Choice`: Unter `flatten` ließen sich die Ports nicht lesen,
/// weil serde Zahlen als Schlüssel dort nicht umwandelt.
#[derive(Deserialize)]
pub(super) struct LocalInput {
    /// Der Workload in `context`, `namespace`, `kind` und `name`, geprüft wie in jeder anderen Anfrage.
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
        Err(Error::invalid("Ungültige Kennung."))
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

/// Hauptklasse und Modul in einem Projektordner.
pub(super) async fn project(Query(q): Query<ProjectQuery>) -> ApiResult<Project> {
    let path = PathBuf::from(q.path.trim());
    if !path.is_absolute() {
        return Err(Error::invalid("Bitte den vollständigen Pfad des Projekts angeben."));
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
    let w = q.workload()?;
    app.settings.ensure_writable(&w.context)?;
    localrun::restore(&app, &w).await?;
    ok()
}
