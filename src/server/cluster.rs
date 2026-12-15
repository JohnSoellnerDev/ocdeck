//! Reading and changing the cluster's login, namespaces, pods, Services, workloads, ConfigMaps and Secrets.

use axum::{
    extract::{Query, State},
    Json,
};
use serde_json::json;

use super::{ok, ApiResult, AppState, Scope};
use crate::cluster::{self, Network, PodReport, SecretValue};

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
    cluster::delete_pod(&app.oc, &q.pod_to_change(&app.settings)?).await?;
    ok()
}

pub(super) async fn services(State(app): State<AppState>, Query(q): Query<Scope>) -> ApiResult<Network> {
    Ok(Json(cluster::network(&app.oc, &app.openshift, q.context()?, q.namespace()?).await?))
}

pub(super) async fn workloads(State(app): State<AppState>, Query(q): Query<Scope>) -> ApiResult {
    Ok(Json(json!({"workloads": cluster::workloads(&app.oc, &app.openshift, q.context()?, q.namespace()?).await?})))
}

pub(super) async fn restart_workload(State(app): State<AppState>, Json(q): Json<Scope>) -> ApiResult {
    cluster::restart(&app.oc, &q.workload_to_change(&app.settings)?).await?;
    ok()
}

pub(super) async fn scale_workload(State(app): State<AppState>, Json(q): Json<Scope>) -> ApiResult {
    let replicas = q.replicas()?;
    cluster::scale(&app.oc, &q.workload_to_change(&app.settings)?, replicas).await?;
    ok()
}

pub(super) async fn configmaps(State(app): State<AppState>, Query(q): Query<Scope>) -> ApiResult {
    Ok(Json(json!({"configmaps": cluster::configmaps(&app.oc, q.context()?, q.namespace()?).await?})))
}

pub(super) async fn secrets(State(app): State<AppState>, Query(q): Query<Scope>) -> ApiResult {
    Ok(Json(json!({"secrets": cluster::secrets(&app.oc, q.context()?, q.namespace()?).await?})))
}

pub(super) async fn secret(State(app): State<AppState>, Query(q): Query<Scope>) -> ApiResult<SecretValue> {
    Ok(Json(cluster::secret(&app.oc, q.context()?, q.namespace()?, q.name()?, q.secret_key()?).await?))
}
