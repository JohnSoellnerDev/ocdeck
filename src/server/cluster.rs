//! Lesen und Ändern im Cluster: Anmeldung, Namespaces, Pods, Services, Workloads, ConfigMaps und Secrets.

use axum::{
    extract::{Query, State},
    Json,
};
use serde_json::json;

use super::{ok, ApiResult, AppState, Scope};
use crate::{
    cluster::{self, Network, PodReport, SecretValue},
    Error,
};

pub(super) async fn contexts(State(app): State<AppState>) -> ApiResult {
    Ok(Json(json!({"contexts": cluster::contexts(&app.oc).await?})))
}

pub(super) async fn whoami(State(app): State<AppState>, Query(q): Query<Scope>) -> ApiResult {
    Ok(Json(json!({"user": cluster::whoami(&app.oc, q.context()?).await?})))
}

pub(super) async fn login(State(app): State<AppState>, Json(q): Json<Scope>) -> ApiResult {
    cluster::login(&app.oc, q.context()?).await?;
    ok()
}

pub(super) async fn namespaces(State(app): State<AppState>, Query(q): Query<Scope>) -> ApiResult {
    Ok(Json(json!({"namespaces": cluster::namespaces(&app.oc, &app.openshift, q.context()?).await?})))
}

pub(super) async fn pods(State(app): State<AppState>, Query(q): Query<Scope>) -> ApiResult {
    Ok(Json(json!({"pods": cluster::pods(&app.oc, q.context()?, q.namespace()?).await?})))
}

pub(super) async fn pod(State(app): State<AppState>, Query(q): Query<Scope>) -> ApiResult<PodReport> {
    Ok(Json(cluster::pod_report(&app.oc, &q.pod()?).await?))
}

pub(super) async fn delete_pod(State(app): State<AppState>, Json(q): Json<Scope>) -> ApiResult {
    let pod = q.pod()?;
    app.settings.ensure_writable(pod.context())?;
    cluster::delete_pod(&app.oc, &pod).await?;
    ok()
}

pub(super) async fn services(State(app): State<AppState>, Query(q): Query<Scope>) -> ApiResult<Network> {
    Ok(Json(cluster::network(&app.oc, &app.openshift, q.context()?, q.namespace()?).await?))
}

pub(super) async fn workloads(State(app): State<AppState>, Query(q): Query<Scope>) -> ApiResult {
    Ok(Json(json!({"workloads": cluster::workloads(&app.oc, &app.openshift, q.context()?, q.namespace()?).await?})))
}

pub(super) async fn restart_workload(State(app): State<AppState>, Json(q): Json<Scope>) -> ApiResult {
    let w = q.workload()?;
    app.settings.ensure_writable(w.context())?;
    cluster::restart(&app.oc, &w).await?;
    ok()
}

pub(super) async fn scale_workload(State(app): State<AppState>, Json(q): Json<Scope>) -> ApiResult {
    let w = q.workload()?;
    let replicas = q.replicas.filter(|r| *r <= 50).ok_or_else(|| Error::invalid("Anzahl zwischen 0 und 50 angeben."))?;
    app.settings.ensure_writable(w.context())?;
    cluster::scale(&app.oc, &w, replicas).await?;
    ok()
}

pub(super) async fn configmaps(State(app): State<AppState>, Query(q): Query<Scope>) -> ApiResult {
    Ok(Json(json!({"configmaps": cluster::configmaps(&app.oc, q.context()?, q.namespace()?).await?})))
}

pub(super) async fn secrets(State(app): State<AppState>, Query(q): Query<Scope>) -> ApiResult {
    Ok(Json(json!({"secrets": cluster::secrets(&app.oc, q.context()?, q.namespace()?).await?})))
}

pub(super) async fn secret(State(app): State<AppState>, Query(q): Query<Scope>) -> ApiResult<SecretValue> {
    let key = q.key.as_deref().filter(|k| !k.is_empty()).ok_or_else(|| Error::invalid("Schlüssel fehlt."))?;
    Ok(Json(cluster::secret(&app.oc, q.context()?, q.namespace()?, q.name()?, key).await?))
}
