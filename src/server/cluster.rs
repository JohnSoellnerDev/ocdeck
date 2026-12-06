//! Lesen und Ändern im Cluster: Anmeldung, Namespaces, Pods, Services, Workloads, ConfigMaps und Secrets.

use axum::{
    extract::{Query, State},
    Json,
};
use serde_json::json;

use super::{ok, ApiResult, AppState, Scope};
use crate::{
    cluster::{self, PodReport, SecretValue},
    kube::WorkloadKind,
    oc::Oc,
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
    let (namespaces, openshift) = cluster::namespaces(&app.oc, &app.openshift, q.context()?).await?;
    Ok(Json(json!({"namespaces": namespaces, "openshift": openshift})))
}

pub(super) async fn pods(State(app): State<AppState>, Query(q): Query<Scope>) -> ApiResult {
    Ok(Json(json!({"pods": cluster::pods(&app.oc, q.context()?, q.namespace()?).await?})))
}

pub(super) async fn pod(State(app): State<AppState>, Query(q): Query<Scope>) -> ApiResult<PodReport> {
    let (context, namespace, name) = (q.context()?, q.namespace()?, q.name()?);
    Ok(Json(cluster::pod_report(&app.oc, context, namespace, name).await?))
}

pub(super) async fn delete_pod(State(app): State<AppState>, Json(q): Json<Scope>) -> ApiResult {
    let (context, namespace, name) = (q.context()?, q.namespace()?, q.name()?);
    app.settings.ensure_writable(context)?;
    app.oc.run(&Oc::in_namespace(context, namespace, &["delete", "pod", name], &["--wait=false"])).await?;
    ok()
}

pub(super) async fn services(State(app): State<AppState>, Query(q): Query<Scope>) -> ApiResult {
    let (context, namespace) = (q.context()?, q.namespace()?);
    let services = cluster::services(&app.oc, context, namespace).await?;
    // Routes gibt es nur auf OpenShift. Lassen sie sich nicht lesen (etwa ohne Recht dazu), bleibt die
    // Liste leer: Die Services sollen trotzdem kommen.
    let routes = if app.openshift.is(context) { cluster::routes(&app.oc, context, namespace).await.unwrap_or_default() } else { Vec::new() };
    Ok(Json(json!({"services": services, "routes": routes})))
}

pub(super) async fn workloads(State(app): State<AppState>, Query(q): Query<Scope>) -> ApiResult {
    let (context, namespace) = (q.context()?, q.namespace()?);
    let list = cluster::workloads(&app.oc, context, namespace, app.openshift.is(context)).await?;
    Ok(Json(json!({"workloads": list})))
}

pub(super) async fn restart_workload(State(app): State<AppState>, Json(q): Json<Scope>) -> ApiResult {
    let w = q.workload()?;
    app.settings.ensure_writable(&w.context)?;
    // DeploymentConfigs kennen kein "restart"; dort löst ein neuer Rollout dasselbe aus.
    let action = if w.kind == WorkloadKind::DeploymentConfig { "latest" } else { "restart" };
    app.oc.run(&w.args(&["rollout", action], &[])).await?;
    ok()
}

pub(super) async fn scale_workload(State(app): State<AppState>, Json(q): Json<Scope>) -> ApiResult {
    let w = q.workload()?;
    let replicas = q.replicas.filter(|r| *r <= 50).ok_or_else(|| Error::invalid("Anzahl zwischen 0 und 50 angeben."))?;
    app.settings.ensure_writable(&w.context)?;
    app.oc.run(&w.args(&["scale"], &[&format!("--replicas={replicas}")])).await?;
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
