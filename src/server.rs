//! Lokale HTTP-Schnittstelle zwischen Kern und Oberfläche.
//!
//! Lauscht nur auf 127.0.0.1. Jede Anfrage an `/api` braucht das Start-Token im Kopf
//! `x-ocdeck-token`. Eine fremde Webseite im Browser kann diesen Kopf nicht setzen und
//! damit keine `oc`-Befehle auslösen. Das Terminal läuft über einen WebSocket, der keine
//! eigenen Köpfe kennt; dort kommt das Token als Parameter und die Herkunft wird geprüft.
//! Downloads holt der Browser über einen Link; der trägt einen Schein, der nur einmal gilt.

use std::{
    collections::{BTreeMap, HashMap},
    convert::Infallible,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    body::Body,
    extract::{ws::WebSocketUpgrade, Path, Query, Request, State},
    http::{header, HeaderMap, HeaderValue, StatusCode, Uri},
    middleware::{self, Next},
    response::{
        sse::{Event as SseEvent, KeepAlive, Sse},
        IntoResponse, Response,
    },
    routing::{get, post, put},
    Json, Router,
};
use futures_util::{Stream, StreamExt};
use rust_embed::RustEmbed;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::{broadcast, Notify};
use tokio_stream::wrappers::{BroadcastStream, ReceiverStream};

use crate::{
    actuator, cluster, debug,
    events::Event,
    files,
    forward::ForwardManager,
    intellij, local, localrun, logs,
    oc::{Oc, OcError, OcErrorKind},
    profiles::{valid_context, valid_namespace, valid_resource_name, Profile, ProfileInput, Store},
    props,
    settings::{Favorite, LocalSetup, SettingsStore},
    shell, takeover,
};

pub struct App {
    pub oc: Arc<Oc>,
    pub store: Store,
    pub settings: SettingsStore,
    pub forwards: ForwardManager,
    pub events: broadcast::Sender<Event>,
    pub token: String,
    pub port: u16,
    pub config_dir: String,
    /// Je Kontext: Kennt der Cluster die OpenShift-Projekte?
    pub openshift: Mutex<HashMap<String, bool>>,
    /// Wird ausgelöst, wenn ocdeck sich beenden soll (`ocdeck quit`).
    pub quit: Notify,
    /// Offene Download-Links für Dateien aus Containern.
    pub downloads: files::Tickets,
    /// Forwards zu Debug-Agenten in Pods.
    pub debug: debug::Sessions,
    /// Wo der Actuator eines Workloads antwortet, sobald er einmal gefunden wurde.
    pub actuators: Mutex<HashMap<String, actuator::Endpoint>>,
    /// Lokale Starts mit ihren Forwards und Umleitungen.
    pub local: localrun::Runs,
}

impl App {
    /// Merkt sich, welche Forwards eingeschaltet sind, damit der nächste Start sie fortsetzen kann.
    pub fn remember_running(&self) {
        // Forwards zum Debuggen und für lokale Starts gehören zu keinem Profil; sie startet der Nutzer jedes Mal selbst.
        let on: Vec<_> = self
            .forwards
            .switched_on()
            .into_iter()
            .filter(|(p, _)| p != debug::FORWARD_PROFILE && p != localrun::FORWARD_PROFILE)
            .collect();
        let _ = self.settings.update(|s| s.running = on);
    }

    fn is_local(&self, host: &str) -> bool {
        host == format!("127.0.0.1:{}", self.port) || host == format!("localhost:{}", self.port)
    }
}

type AppState = Arc<App>;

#[derive(RustEmbed)]
#[folder = "ui/dist"]
struct Assets;

struct ApiError {
    status: StatusCode,
    kind: String,
    message: String,
}

impl ApiError {
    fn new(status: StatusCode, kind: &str, message: impl Into<String>) -> Self {
        Self { status, kind: kind.into(), message: message.into() }
    }
    fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "invalid", message)
    }
    fn not_found() -> Self {
        Self::new(StatusCode::NOT_FOUND, "not_found", "Dieses Profil gibt es nicht (mehr).")
    }
    fn storage(message: String) -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, "storage", message)
    }
    fn denied() -> Self {
        Self::new(StatusCode::UNAUTHORIZED, "token", "Zugriff nur mit dem Start-Link von ocdeck.")
    }
}

impl From<OcError> for ApiError {
    fn from(e: OcError) -> Self {
        let kind = serde_json::to_value(e.kind).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default();
        let status = if e.kind == OcErrorKind::Conflict { StatusCode::CONFLICT } else { StatusCode::BAD_GATEWAY };
        Self { status, kind, message: e.message }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, Json(json!({"error": {"kind": self.kind, "message": self.message}}))).into_response()
    }
}

type ApiResult = Result<Json<Value>, ApiError>;

/// Worauf sich eine Anfrage bezieht. Dient als Abfrage-Parameter und als JSON-Körper.
#[derive(Deserialize)]
struct Scope {
    context: String,
    #[serde(default)]
    namespace: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    key: Option<String>,
    /// Mehrere Pod-Namen, durch Komma getrennt.
    #[serde(default)]
    pods: Option<String>,
    #[serde(default)]
    container: Option<String>,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    replicas: Option<u32>,
    #[serde(default)]
    tail: Option<u32>,
    /// Logs des Laufs vor dem letzten Neustart.
    #[serde(default)]
    previous: Option<bool>,
    /// Logs erst ab so vielen Sekunden in der Vergangenheit (statt `tail`).
    #[serde(default)]
    since: Option<u32>,
    #[serde(default)]
    token: Option<String>,
    /// Pfad im Container.
    #[serde(default)]
    path: Option<String>,
    /// Mehrere Pfade, je Zeile einer.
    #[serde(default)]
    paths: Option<String>,
    /// Änderungszeit, die eine Datei beim Speichern noch haben muss.
    #[serde(default)]
    expect: Option<u64>,
    /// Beim Schreiben: Es darf noch nichts unter dem Namen geben.
    #[serde(default)]
    new: Option<bool>,
    /// Ein Ordner statt einer Datei.
    #[serde(default)]
    dir: Option<bool>,
    /// Beim Löschen eines Ordners auch seinen Inhalt.
    #[serde(default)]
    recursive: Option<bool>,
    /// Name eines Loggers, z. B. `com.example` oder `ROOT`.
    #[serde(default)]
    logger: Option<String>,
    /// Log-Level; fehlt er, wird der Logger zurückgesetzt.
    #[serde(default)]
    level: Option<String>,
}

impl Scope {
    fn context(&self) -> Result<&str, ApiError> {
        if valid_context(&self.context) {
            Ok(&self.context)
        } else {
            Err(ApiError::bad_request("Ungültiger Kontext."))
        }
    }
    fn namespace(&self) -> Result<&str, ApiError> {
        match self.namespace.as_deref() {
            Some(ns) if valid_namespace(ns) => Ok(ns),
            _ => Err(ApiError::bad_request("Ungültiger Namespace.")),
        }
    }
    fn name(&self) -> Result<&str, ApiError> {
        match self.name.as_deref() {
            Some(n) if valid_resource_name(n) => Ok(n),
            _ => Err(ApiError::bad_request("Ungültiger Name.")),
        }
    }
    fn tail(&self, default: u32) -> u32 {
        self.tail.unwrap_or(default).min(5000)
    }
    /// Deployment, StatefulSet oder DeploymentConfig, wie `oc` sie nennt.
    fn workload(&self) -> Result<String, ApiError> {
        let resource = match self.kind.as_deref() {
            Some("deploy") => "deployment",
            Some("sts") => "statefulset",
            Some("dc") => "deploymentconfig",
            _ => return Err(ApiError::bad_request("Unbekannte Art von Workload.")),
        };
        Ok(format!("{resource}/{}", self.name()?))
    }
    /// Pod und Container, in deren Dateien gelesen oder geschrieben wird.
    fn files(&self) -> Result<files::Target, ApiError> {
        let (context, namespace, pod) = (self.context()?, self.namespace()?, self.name()?);
        let container = self.container.as_deref().filter(|c| !c.is_empty());
        if container.is_some_and(|c| !valid_resource_name(c)) {
            return Err(ApiError::bad_request("Ungültiger Container."));
        }
        Ok(files::Target {
            context: context.to_string(),
            namespace: namespace.to_string(),
            pod: pod.to_string(),
            container: container.map(str::to_string),
        })
    }
    fn path(&self) -> Result<&str, ApiError> {
        self.path.as_deref().filter(|p| files::valid_path(p)).ok_or_else(|| ApiError::bad_request("Ungültiger Pfad."))
    }
    /// Ein Pfad, an dem etwas geändert werden darf (nicht die Wurzel, ohne `..`).
    fn changeable_path(&self) -> Result<&str, ApiError> {
        self.path
            .as_deref()
            .filter(|p| files::changeable_path(p))
            .ok_or_else(|| ApiError::bad_request("Ungültiger Pfad."))
    }
}

pub fn router(app: AppState) -> Router {
    let api = Router::new()
        .route("/session", get(session))
        .route("/contexts", get(contexts))
        .route("/whoami", get(whoami))
        .route("/login", post(login))
        .route("/namespaces", get(namespaces))
        .route("/pods", get(pods))
        .route("/pod", get(pod))
        .route("/pods/delete", post(delete_pod))
        .route("/services", get(services))
        .route("/workloads", get(workloads))
        .route("/workloads/restart", post(restart_workload))
        .route("/workloads/scale", post(scale_workload))
        .route("/debug", get(debug_sessions))
        .route("/debug/start", post(start_debug))
        .route("/debug/connect", post(connect_debug))
        .route("/debug/disconnect", post(disconnect_debug))
        .route("/debug/stop", post(stop_debug))
        .route("/local", get(local_runs))
        .route("/local/preview", post(local_preview))
        .route("/local/project", get(local_project))
        .route("/local/setup", post(local_setup))
        .route("/local/restore", post(local_restore))
        .route("/local/{id}", axum::routing::delete(local_remove))
        .route("/local/{id}/prepare", post(local_prepare))
        .route("/local/{id}/back", post(local_back))
        .route("/local/{id}/stop", post(local_stop))
        .route("/loggers", get(loggers).post(set_logger))
        .route("/loggers/expose", post(expose_loggers))
        .route("/loggers/conceal", post(conceal_loggers))
        .route("/configmaps", get(configmaps))
        .route("/secrets", get(secrets))
        .route("/secret", get(secret))
        .route("/logs", get(follow_logs))
        .route("/logs/previous", get(previous_logs))
        .route("/logs/tail", get(log_tail))
        .route("/shell", get(open_shell))
        .route("/files/list", get(list_files))
        .route("/files/read", get(read_file))
        .route("/files/write", put(write_file))
        .route("/files/delete", post(delete_file))
        .route("/files/mkdir", post(make_dir))
        .route("/files/link", post(download_link))
        .route("/files/download", get(download_file))
        .route("/settings", get(get_settings).put(put_settings))
        .route("/profiles", get(list_profiles).post(create_profile))
        .route("/profiles/{id}", put(update_profile).delete(delete_profile))
        .route("/profiles/{id}/start", post(start_profile))
        .route("/profiles/{id}/stop", post(stop_profile))
        .route("/profiles/{id}/forwards/{forward}/start", post(start_forward))
        .route("/profiles/{id}/forwards/{forward}/stop", post(stop_forward))
        .route("/profiles/{id}/properties", get(properties))
        .route("/profiles/{id}/properties/write", post(write_properties))
        .route("/forwards", get(forwards))
        .route("/commands", get(commands))
        .route("/events", get(events))
        .route("/open", post(open_url))
        .route("/quit", post(quit))
        .fallback(|| async { ApiError::new(StatusCode::NOT_FOUND, "not_found", "Unbekannter Pfad.") })
        .layer(middleware::from_fn_with_state(app.clone(), guard));
    Router::new().nest("/api", api).fallback(static_file).with_state(app)
}

/// Lässt nur Anfragen durch, die an diese Adresse gerichtet sind und das Start-Token tragen.
async fn guard(State(app): State<AppState>, req: Request, next: Next) -> Response {
    let host = req.headers().get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or_default();
    // Das Terminal prüft sein Token selbst, weil ein WebSocket keine eigenen Köpfe senden kann.
    // Ein Download kommt über einen Link aus dem Browser und trägt dafür einen eigenen Schein.
    let checks_itself = matches!(req.uri().path(), "/shell" | "/files/download");
    let token_ok = req.headers().get("x-ocdeck-token").and_then(|h| h.to_str().ok()) == Some(app.token.as_str());
    if !app.is_local(host) || !(token_ok || checks_itself) {
        return ApiError::denied().into_response();
    }
    next.run(req).await
}

fn writable(app: &App, context: &str) -> Result<(), ApiError> {
    if app.settings.is_protected(context) {
        return Err(ApiError::new(StatusCode::FORBIDDEN, "protected", "Dieser Cluster ist schreibgeschützt."));
    }
    Ok(())
}

async fn session(State(app): State<AppState>) -> ApiResult {
    Ok(Json(json!({
        "version": env!("CARGO_PKG_VERSION"),
        "oc": app.oc.bin(),
        "config_dir": app.config_dir,
    })))
}

async fn contexts(State(app): State<AppState>) -> ApiResult {
    Ok(Json(json!({"contexts": cluster::contexts(&app.oc).await?})))
}

async fn whoami(State(app): State<AppState>, Query(q): Query<Scope>) -> ApiResult {
    Ok(Json(json!({"user": cluster::whoami(&app.oc, q.context()?).await?})))
}

/// Startet `oc login --web`. oc öffnet selbst den Browser und wartet, bis die Anmeldung fertig ist.
async fn login(State(app): State<AppState>, Json(q): Json<Scope>) -> ApiResult {
    let context = q.context()?;
    let server = cluster::contexts(&app.oc)
        .await?
        .into_iter()
        .find(|c| c.name == context)
        .map(|c| c.server)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::bad_request("Für diesen Cluster steht keine Adresse in der kubeconfig."))?;
    app.oc.run_within(Duration::from_secs(180), None, &["login", "--web", &format!("--server={server}")]).await?;
    Ok(Json(json!({"ok": true})))
}

async fn namespaces(State(app): State<AppState>, Query(q): Query<Scope>) -> ApiResult {
    let context = q.context()?;
    let known = app.openshift.lock().unwrap().get(context).copied();
    let (namespaces, openshift) = cluster::namespaces(&app.oc, context, known).await?;
    app.openshift.lock().unwrap().insert(context.to_string(), openshift);
    Ok(Json(json!({"namespaces": namespaces, "openshift": openshift})))
}

fn is_openshift(app: &App, context: &str) -> bool {
    app.openshift.lock().unwrap().get(context).copied() == Some(true)
}

async fn pods(State(app): State<AppState>, Query(q): Query<Scope>) -> ApiResult {
    Ok(Json(json!({"pods": cluster::pods(&app.oc, q.context()?, q.namespace()?).await?})))
}

async fn pod(State(app): State<AppState>, Query(q): Query<Scope>) -> ApiResult {
    let (context, namespace, name) = (q.context()?, q.namespace()?, q.name()?);
    Ok(Json(json!(cluster::pod_report(&app.oc, context, namespace, name).await?)))
}

async fn delete_pod(State(app): State<AppState>, Json(q): Json<Scope>) -> ApiResult {
    let (context, namespace, name) = (q.context()?, q.namespace()?, q.name()?);
    writable(&app, context)?;
    let ns = format!("--namespace={namespace}");
    app.oc.run(Some(context), &["delete", "pod", name, &ns, "--wait=false"]).await?;
    Ok(Json(json!({"ok": true})))
}

async fn services(State(app): State<AppState>, Query(q): Query<Scope>) -> ApiResult {
    let (context, namespace) = (q.context()?, q.namespace()?);
    let services = cluster::services(&app.oc, context, namespace).await?;
    // Routes gibt es nur auf OpenShift. Fehlt das Recht dafür, bleibt die Liste leer.
    let routes = if is_openshift(&app, context) {
        cluster::routes(&app.oc, context, namespace).await.unwrap_or_default()
    } else {
        Vec::new()
    };
    Ok(Json(json!({"services": services, "routes": routes})))
}

async fn workloads(State(app): State<AppState>, Query(q): Query<Scope>) -> ApiResult {
    let (context, namespace) = (q.context()?, q.namespace()?);
    let list = cluster::workloads(&app.oc, context, namespace, is_openshift(&app, context)).await?;
    Ok(Json(json!({"workloads": list})))
}

async fn restart_workload(State(app): State<AppState>, Json(q): Json<Scope>) -> ApiResult {
    let (context, namespace, target) = (q.context()?, q.namespace()?, q.workload()?);
    writable(&app, context)?;
    let ns = format!("--namespace={namespace}");
    // DeploymentConfigs kennen kein "restart"; dort löst ein neuer Rollout dasselbe aus.
    let action = if target.starts_with("deploymentconfig/") { "latest" } else { "restart" };
    app.oc.run(Some(context), &["rollout", action, &target, &ns]).await?;
    Ok(Json(json!({"ok": true})))
}

async fn scale_workload(State(app): State<AppState>, Json(q): Json<Scope>) -> ApiResult {
    let (context, namespace, target) = (q.context()?, q.namespace()?, q.workload()?);
    let replicas = q.replicas.filter(|r| *r <= 50).ok_or_else(|| ApiError::bad_request("Anzahl zwischen 0 und 50 angeben."))?;
    writable(&app, context)?;
    let ns = format!("--namespace={namespace}");
    app.oc.run(Some(context), &["scale", &target, &ns, &format!("--replicas={replicas}")]).await?;
    Ok(Json(json!({"ok": true})))
}

async fn debug_sessions(State(app): State<AppState>) -> ApiResult {
    Ok(Json(json!({"sessions": app.debug.list()})))
}

/// Schaltet den Debug-Agenten im Workload ein (seine Pods starten dabei neu, die JVM wartet auf den
/// Debugger) und öffnet den Forward zu ihm. Siehe `debug`.
async fn start_debug(State(app): State<AppState>, Json(q): Json<Scope>) -> ApiResult {
    let (context, namespace, target) = (q.context()?, q.namespace()?, q.workload()?);
    writable(&app, context)?;
    let workload = cluster::workload_json(&app.oc, context, namespace, &target).await?;
    if takeover::before(&workload).is_some() {
        return Err(ApiError::bad_request("Der Dienst läuft gerade auf einem Rechner. Erst zurück in den Cluster holen, dann debuggen."));
    }
    let container = cluster::app_container(&workload).ok_or_else(|| ApiError::bad_request("Der Workload hat keinen Container."))?;
    let current = debug::tool_options(container);
    if current == debug::ToolOptions::Unset {
        let pods = cluster::ready_pods(&app.oc, context, namespace, &workload).await.unwrap_or_default();
        if debug::set_elsewhere(&app.oc, context, namespace, container, pods.first()).await {
            return Err(ApiError::bad_request(
                "JAVA_TOOL_OPTIONS kommt im Container aus dem Image oder über envFrom. Ein eigener Wert würde ihn verdecken, deshalb ändert ocdeck nichts.",
            ));
        }
    }
    let options = debug::with_agent(&current).map_err(ApiError::bad_request)?;
    debug::apply(&app.oc, context, namespace, &target, &debug::start_patch(&workload, container, options.as_deref())).await?;
    let session = app.debug.connect(&app.forwards, &app.settings, context, namespace, &target).map_err(ApiError::bad_request)?;
    Ok(Json(json!(session)))
}

/// Öffnet nur den Forward, etwa wenn der Agent schon vor dem Start von ocdeck eingeschaltet war.
async fn connect_debug(State(app): State<AppState>, Json(q): Json<Scope>) -> ApiResult {
    let (context, namespace, target) = (q.context()?, q.namespace()?, q.workload()?);
    let session = app.debug.connect(&app.forwards, &app.settings, context, namespace, &target).map_err(ApiError::bad_request)?;
    Ok(Json(json!(session)))
}

/// Schließt nur den Forward; der Agent bleibt im Workload. Geht auch im Schreibschutz.
async fn disconnect_debug(State(app): State<AppState>, Json(q): Json<Scope>) -> ApiResult {
    let (context, namespace, target) = (q.context()?, q.namespace()?, q.workload()?);
    app.debug.disconnect(&app.forwards, context, namespace, &target).await;
    Ok(Json(json!({"ok": true})))
}

/// Schließt den Forward und stellt den Stand von vor dem Debuggen wieder her; die Pods starten dabei neu.
async fn stop_debug(State(app): State<AppState>, Json(q): Json<Scope>) -> ApiResult {
    let (context, namespace, target) = (q.context()?, q.namespace()?, q.workload()?);
    writable(&app, context)?;
    app.debug.disconnect(&app.forwards, context, namespace, &target).await;
    let workload = cluster::workload_json(&app.oc, context, namespace, &target).await?;
    if let Some(patch) = debug::stop_patch(&workload) {
        debug::apply(&app.oc, context, namespace, &target, &patch).await?;
    }
    Ok(Json(json!({"ok": true})))
}

/// Angaben für einen lokalen Start, aus der Oberfläche.
#[derive(Deserialize)]
struct LocalInput {
    context: String,
    namespace: String,
    kind: String,
    name: String,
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

impl LocalInput {
    /// Kontext, Namespace und Ziel wie `deployment/orders-api`, geprüft.
    fn target(&self) -> Result<(&str, &str, String), ApiError> {
        let scope = Scope::from_parts(&self.context, &self.namespace, &self.kind, &self.name);
        scope.context()?;
        scope.namespace()?;
        let target = scope.workload()?;
        Ok((&self.context, &self.namespace, target))
    }
}

impl Scope {
    fn from_parts(context: &str, namespace: &str, kind: &str, name: &str) -> Self {
        let v = json!({"context": context, "namespace": namespace, "kind": kind, "name": name});
        serde_json::from_value(v).expect("Scope aus festen Feldern")
    }
}

fn local_error(message: String) -> ApiError {
    ApiError::new(StatusCode::BAD_REQUEST, "local", message)
}

fn local_id(id: &str) -> Result<&str, ApiError> {
    if localrun::valid_id(id) {
        Ok(id)
    } else {
        Err(ApiError::bad_request("Ungültige Kennung."))
    }
}

async fn local_runs(State(app): State<AppState>) -> ApiResult {
    Ok(Json(json!({"runs": app.local.list(), "setups": app.settings.get().local})))
}

/// Was ein lokaler Start übernähme: Variablen (Werte aus Secrets verdeckt), Dateien, Dienste
/// mit ihren lokalen Ports, was nicht übernommen wird, Hinweise, die Ports der App und zuletzt
/// geöffnete IntelliJ-Projekte.
async fn local_preview(State(app): State<AppState>, Json(input): Json<LocalInput>) -> ApiResult {
    let (context, namespace, target) = input.target()?;
    let settings = app.settings.get();
    let id = localrun::new_id(&settings.local, context, namespace, &target);
    let setup = settings.local.get(&id).filter(|s| s.context == context && s.namespace == namespace && s.target == target).cloned();
    let ports = if input.ports.is_empty() { setup.as_ref().map(|s| s.ports.clone()).unwrap_or_default() } else { input.ports.clone() };
    let computed = localrun::compute(&app, &id, context, namespace, &target, &ports).await?;
    let container = takeover::original_container(&computed.workload).unwrap_or(Value::Null);
    let named: HashMap<u64, String> = cluster::list(&container, "/ports")
        .filter_map(|p| Some((p.get("containerPort")?.as_u64()?, cluster::text(p, "/name")?)))
        .collect();
    let app_ports: Vec<Value> = takeover::app_ports(&container)
        .into_iter()
        .map(|p| json!({"port": p, "name": named.get(&u64::from(p)), "local": ports.get(&p).copied().unwrap_or(p)}))
        .collect();
    let vars: Vec<Value> = computed
        .plan
        .vars
        .iter()
        .map(|v| {
            let mut out = serde_json::to_value(v).unwrap_or(Value::Null);
            if v.secret {
                out["value"] = json!("••••••");
                if v.pod_value.is_some() {
                    out["pod_value"] = json!("••••••");
                }
            }
            out
        })
        .collect();
    let debugging = debug::before(&computed.workload).is_some() || cluster::list(&computed.workload, "/spec/template/spec/containers").any(debug::has_agent);
    Ok(Json(json!({
        "id": id,
        "setup": setup,
        "vars": vars,
        "files": computed.plan.files,
        "links": computed.plan.links,
        "hosts": computed.plan.hosts,
        "skipped": computed.plan.skipped,
        "notes": computed.plan.notes,
        "ports": app_ports,
        "redirected": takeover::mark(&computed.workload),
        "debug": debugging,
        "protected": app.settings.is_protected(context),
        "projects": intellij::recent_projects(),
        "env_file": local::slash_path(&computed.env_file),
        "files_dir": local::slash_path(&computed.files_dir),
        "files_dir_short": local::short_path(&computed.files_dir, dirs::home_dir().as_deref()),
    })))
}

#[derive(Deserialize)]
struct ProjectQuery {
    path: String,
    #[serde(default)]
    name: String,
}

/// Hauptklasse und Modul in einem Projektordner.
async fn local_project(Query(q): Query<ProjectQuery>) -> ApiResult {
    let path = std::path::PathBuf::from(q.path.trim());
    if !path.is_absolute() {
        return Err(ApiError::bad_request("Bitte den vollständigen Pfad des Projekts angeben."));
    }
    let found = tokio::task::spawn_blocking(move || intellij::detect(&path, &q.name)).await.map_err(|e| local_error(e.to_string()))?;
    Ok(Json(json!(found.map_err(local_error)?)))
}

/// Richtet einen lokalen Start ein: merkt ihn, schreibt Env-Datei und, mit Projekt, die
/// Run-Konfigurationen für IntelliJ.
async fn local_setup(State(app): State<AppState>, Json(input): Json<LocalInput>) -> ApiResult {
    let (context, namespace, target) = input.target()?;
    if input.intercept {
        writable(&app, context)?;
    }
    if input.ports.iter().any(|(p, l)| *p == 0 || *l == 0) {
        return Err(ApiError::bad_request("Ungültiger Port."));
    }
    let id = localrun::new_id(&app.settings.get().local, context, namespace, &target);
    let mut setup = LocalSetup {
        context: context.to_string(),
        namespace: namespace.to_string(),
        target: target.clone(),
        project: input.project.trim().to_string(),
        main_class: input.main_class.trim().to_string(),
        module: input.module.trim().to_string(),
        intercept: input.intercept,
        ports: input.ports.iter().filter(|(p, l)| p != l).map(|(p, l)| (*p, *l)).collect(),
    };
    let computed = localrun::compute(&app, &id, context, namespace, &target, &setup.ports).await?;
    localrun::write(&computed, context, namespace, &target).map_err(local_error)?;
    let env_file = local::slash_path(&computed.env_file);
    let mut written: Vec<String> = Vec::new();
    if !setup.project.is_empty() {
        let project = std::path::PathBuf::from(&setup.project);
        if !project.is_absolute() || !project.is_dir() {
            return Err(ApiError::bad_request("Den Projektordner gibt es nicht."));
        }
        if setup.main_class.is_empty() || setup.module.is_empty() {
            let (dir, name) = (project.clone(), input.name.clone());
            let found = tokio::task::spawn_blocking(move || intellij::detect(&dir, &name))
                .await
                .map_err(|e| local_error(e.to_string()))?
                .map_err(local_error)?;
            if setup.main_class.is_empty() {
                setup.main_class = found.main_class;
            }
            if setup.module.is_empty() {
                setup.module = found.module;
            }
        }
        let prepare = localrun::prepare_command(&app, &id).map_err(local_error)?;
        let config = intellij::RunConfig { id: &id, main_class: &setup.main_class, module: &setup.module, env_file: &env_file, prepare: &prepare };
        let paths = intellij::write(&project, &config).map_err(|e| local_error(format!("Die Run-Konfiguration lässt sich nicht schreiben: {e}")))?;
        written = paths.iter().map(|p| local::slash_path(p)).collect();
    }
    app.settings
        .update(|s| {
            s.local.insert(id.clone(), setup.clone());
        })
        .map_err(ApiError::storage)?;
    let _ = app.events.send(Event::Local);
    Ok(Json(json!({
        "id": id,
        "setup": setup,
        "written": written,
        "env_file": env_file,
        "run_config": format!("{id} (ocdeck)"),
    })))
}

/// Vor dem Start (auch aus `ocdeck local`): Werte frisch holen, Forwards öffnen, umleiten.
async fn local_prepare(State(app): State<AppState>, Path(id): Path<String>) -> ApiResult {
    let run = localrun::prepare(&app, local_id(&id)?).await.map_err(local_error)?;
    Ok(Json(json!(run)))
}

/// „Zurück in den Cluster“: die Umleitung beenden.
async fn local_back(State(app): State<AppState>, Path(id): Path<String>) -> ApiResult {
    localrun::back(&app, local_id(&id)?).await.map_err(local_error)?;
    Ok(Json(json!({"ok": true})))
}

/// Beendet einen lokalen Start: Umleitung zurück, Forwards zu.
async fn local_stop(State(app): State<AppState>, Path(id): Path<String>) -> ApiResult {
    localrun::stop(&app, local_id(&id)?).await.map_err(local_error)?;
    Ok(Json(json!({"ok": true})))
}

/// Vergisst einen lokalen Start samt Run-Konfigurationen und Dateien.
async fn local_remove(State(app): State<AppState>, Path(id): Path<String>) -> ApiResult {
    let id = local_id(&id)?;
    localrun::stop(&app, id).await.map_err(local_error)?;
    let removed = app.settings.get().local.get(id).cloned();
    app.settings
        .update(|s| {
            s.local.remove(id);
        })
        .map_err(ApiError::storage)?;
    if let Some(setup) = removed.filter(|s| !s.project.is_empty()) {
        intellij::remove(std::path::Path::new(&setup.project), id);
    }
    let dir = std::path::PathBuf::from(&app.config_dir);
    let _ = std::fs::remove_file(localrun::env_path(&dir, id));
    let _ = std::fs::remove_dir_all(local::dir_of(&dir, id));
    let _ = app.events.send(Event::Local);
    Ok(Json(json!({"ok": true})))
}

/// Holt einen umgeleiteten Dienst zurück in den Cluster, egal wer ihn umgeleitet hat.
async fn local_restore(State(app): State<AppState>, Json(q): Json<Scope>) -> ApiResult {
    let (context, namespace, target) = (q.context()?, q.namespace()?, q.workload()?);
    writable(&app, context)?;
    let mine = app.local.list().into_iter().find(|r| r.context == context && r.namespace == namespace && r.target == target && r.redirect.is_some());
    match mine {
        Some(run) => localrun::back(&app, &run.id).await.map_err(local_error)?,
        None => {
            takeover::restore(&app.oc, context, namespace, &target, None).await?;
        }
    }
    let _ = app.events.send(Event::Local);
    Ok(Json(json!({"ok": true})))
}

/// Die bereiten Pods, deren Logger ocdeck ändern kann. Hat ocdeck `/loggers` freigegeben, nur die
/// mit der Freigabe; die übrigen gehen mit dem Neustart.
async fn logger_pods(app: &App, context: &str, namespace: &str, workload: &Value) -> Result<Vec<Value>, ApiError> {
    let mut pods = cluster::ready_pods(&app.oc, context, namespace, workload).await?;
    if actuator::exposed(workload) {
        pods.retain(actuator::pod_exposes);
    }
    Ok(pods)
}

/// Die Logger eines Dienstes, gelesen aus seinem neuesten bereiten Pod. `state`:
/// - `ready`: mit der Liste,
/// - `hidden`: Der Actuator gibt `/loggers` nicht frei; `outside` nennt Routes und Ingresses, über
///   die eine Freigabe auch von außerhalb des Clusters erreichbar wäre,
/// - `starting`: Nach der Freigabe ist noch kein neuer Pod bereit,
/// - `error`: nur nach einer Freigabe, damit die Oberfläche sie trotzdem beenden kann.
///
/// `exposed`: Die Freigabe von ocdeck gilt.
async fn loggers(State(app): State<AppState>, Query(q): Query<Scope>) -> ApiResult {
    let (context, namespace, target) = (q.context()?, q.namespace()?, q.workload()?);
    let workload = cluster::workload_json(&app.oc, context, namespace, &target).await?;
    let exposed = actuator::exposed(&workload);
    let failed = |message: String| Ok(Json(json!({"state": "error", "exposed": true, "message": message})));
    let pods = logger_pods(&app, context, namespace, &workload).await?;
    let Some(pod) = pods.first() else {
        let wanted = workload.pointer("/spec/replicas").and_then(Value::as_u64).unwrap_or(1);
        return match (exposed, wanted) {
            (true, 0) => failed("Der Dienst hat keine Pods.".into()),
            (true, _) => Ok(Json(json!({"state": "starting", "exposed": true}))),
            _ => Err(ApiError::bad_request("Gerade ist kein Pod bereit.")),
        };
    };
    match actuator::find(&app.oc, context, namespace, pod).await {
        Ok(actuator::Actuator::Loggers(endpoint, list)) => {
            app.actuators.lock().unwrap().insert(cluster::workload_key(context, namespace, &target), endpoint);
            Ok(Json(json!({
                "state": "ready", "exposed": exposed, "pods": pods.len(), "levels": list.levels, "loggers": list.loggers
            })))
        }
        Ok(actuator::Actuator::Hidden { port, .. }) => {
            let outside = if exposed { Vec::new() } else { cluster::outside(&app.oc, context, namespace, pod, port).await };
            Ok(Json(json!({"state": "hidden", "exposed": exposed, "outside": outside})))
        }
        Err(e) if exposed => failed(e.message),
        Err(e) => Err(e.into()),
    }
}

/// Gibt `/loggers` am Workload frei; seine Pods starten dabei neu.
async fn expose_loggers(State(app): State<AppState>, Json(q): Json<Scope>) -> ApiResult {
    let (context, namespace, target) = (q.context()?, q.namespace()?, q.workload()?);
    writable(&app, context)?;
    let workload = cluster::workload_json(&app.oc, context, namespace, &target).await?;
    if actuator::exposed(&workload) {
        return Ok(Json(json!({"ok": true})));
    }
    let pods = cluster::ready_pods(&app.oc, context, namespace, &workload).await?;
    let pod = pods.first().ok_or_else(|| ApiError::bad_request("Gerade ist kein Pod bereit."))?;
    let (port, exposed) = match actuator::find(&app.oc, context, namespace, pod).await? {
        actuator::Actuator::Hidden { port, exposed } => (port, exposed),
        // Schon freigegeben; nichts zu tun.
        actuator::Actuator::Loggers(..) => return Ok(Json(json!({"ok": true}))),
    };
    let container = actuator::container_for(&workload, port).ok_or_else(|| ApiError::bad_request("Der Workload hat keinen Container."))?;
    let before = actuator::exposure_var(container).map_err(ApiError::bad_request)?;
    let name = cluster::text(container, "/name").unwrap_or_default();
    actuator::expose(&app.oc, context, namespace, &target, &name, &exposed, before.as_deref()).await?;
    Ok(Json(json!({"ok": true})))
}

/// Nimmt die Freigabe von `/loggers` zurück; die Pods starten dabei neu. Steht nur noch die
/// Annotation da, geht nur sie.
async fn conceal_loggers(State(app): State<AppState>, Json(q): Json<Scope>) -> ApiResult {
    let (context, namespace, target) = (q.context()?, q.namespace()?, q.workload()?);
    writable(&app, context)?;
    let workload = cluster::workload_json(&app.oc, context, namespace, &target).await?;
    let Some(before) = actuator::marked(&workload) else { return Ok(Json(json!({"ok": true}))) };
    let container = actuator::exposing_container(&workload).and_then(|c| cluster::text(c, "/name"));
    actuator::conceal(&app.oc, context, namespace, &target, container.as_deref(), &before).await?;
    Ok(Json(json!({"ok": true})))
}

/// Setzt den Level eines Loggers in allen bereiten Pods des Dienstes.
async fn set_logger(State(app): State<AppState>, Json(q): Json<Scope>) -> ApiResult {
    let (context, namespace, target) = (q.context()?, q.namespace()?, q.workload()?);
    let logger = q.logger.as_deref().filter(|l| actuator::valid_logger(l)).ok_or_else(|| ApiError::bad_request("Ungültiger Logger."))?;
    let level = q.level.as_deref();
    if level.is_some_and(|l| !actuator::valid_level(l)) {
        return Err(ApiError::bad_request("Ungültiger Log-Level."));
    }
    writable(&app, context)?;
    let workload = cluster::workload_json(&app.oc, context, namespace, &target).await?;
    let pods = logger_pods(&app, context, namespace, &workload).await?;
    let first = pods.first().ok_or_else(|| ApiError::bad_request("Gerade ist kein Pod bereit."))?;
    let key = cluster::workload_key(context, namespace, &target);
    let known = app.actuators.lock().unwrap().get(&key).cloned();
    let endpoint = match known {
        Some(e) => e,
        None => match actuator::find(&app.oc, context, namespace, first).await? {
            actuator::Actuator::Loggers(e, _) => {
                app.actuators.lock().unwrap().insert(key, e.clone());
                e
            }
            actuator::Actuator::Hidden { .. } => return Err(ApiError::bad_request("Der Dienst gibt /actuator/loggers nicht frei.")),
        },
    };
    let names: Vec<String> = pods.iter().filter_map(|p| cluster::text(p, "/metadata/name")).collect();
    // Je Pod ein kurzer Forward, höchstens fünf auf einmal.
    let mut results = Vec::with_capacity(names.len());
    for batch in names.chunks(5) {
        let set = batch.iter().map(|pod| actuator::set_level(&app.oc, context, namespace, pod, &endpoint, logger, level));
        results.extend(futures_util::future::join_all(set).await);
    }
    let failed: Vec<Value> = names
        .iter()
        .zip(results)
        .filter_map(|(pod, r)| r.err().map(|message| json!({"pod": pod, "message": message})))
        .collect();
    if failed.len() == names.len() {
        let message = failed[0]["message"].as_str().unwrap_or_default().to_string();
        return Err(ApiError::new(StatusCode::BAD_GATEWAY, "other", message));
    }
    Ok(Json(json!({"pods": names.len(), "failed": failed})))
}

async fn configmaps(State(app): State<AppState>, Query(q): Query<Scope>) -> ApiResult {
    Ok(Json(json!({"configmaps": cluster::configmaps(&app.oc, q.context()?, q.namespace()?).await?})))
}

async fn secrets(State(app): State<AppState>, Query(q): Query<Scope>) -> ApiResult {
    Ok(Json(json!({"secrets": cluster::secrets(&app.oc, q.context()?, q.namespace()?).await?})))
}

async fn secret(State(app): State<AppState>, Query(q): Query<Scope>) -> ApiResult {
    let key = q.key.as_deref().filter(|k| !k.is_empty()).ok_or_else(|| ApiError::bad_request("Schlüssel fehlt."))?;
    let value = cluster::secret(&app.oc, q.context()?, q.namespace()?, q.name()?, key).await?;
    Ok(Json(json!(value)))
}

fn pod_names(q: &Scope) -> Result<Vec<String>, ApiError> {
    let names: Vec<String> =
        q.pods.as_deref().unwrap_or_default().split(',').filter(|p| !p.is_empty()).map(str::to_string).collect();
    if names.is_empty() || !names.iter().all(|n| valid_resource_name(n)) {
        return Err(ApiError::bad_request("Ungültige Pod-Namen."));
    }
    Ok(names)
}

async fn follow_logs(
    State(app): State<AppState>,
    Query(q): Query<Scope>,
) -> Result<Sse<impl Stream<Item = Result<SseEvent, Infallible>>>, ApiError> {
    let (context, namespace, names) = (q.context()?, q.namespace()?, pod_names(&q)?);
    let window = match q.since {
        Some(secs) => logs::Window::Since(secs.clamp(1, 3600)),
        None => logs::Window::Tail(q.tail(200)),
    };
    let lines = logs::follow(app.oc.clone(), context.to_string(), namespace.to_string(), names, window);
    let stream = ReceiverStream::new(lines)
        .map(|message| Ok(SseEvent::default().data(serde_json::to_string(&message).unwrap_or_default())));
    Ok(Sse::new(stream).keep_alive(KeepAlive::default()))
}

async fn previous_logs(State(app): State<AppState>, Query(q): Query<Scope>) -> ApiResult {
    let lines = logs::previous(&app.oc, q.context()?, q.namespace()?, q.name()?, q.tail(500)).await?;
    Ok(Json(json!({"lines": lines})))
}

/// Die letzten Zeilen eines Containers, für die Diagnose eines Pods.
async fn log_tail(State(app): State<AppState>, Query(q): Query<Scope>) -> ApiResult {
    // Pod und Container werden wie bei den Dateien angegeben und geprüft.
    let target = q.files()?;
    let container = target.container.as_deref().ok_or_else(|| ApiError::bad_request("Container fehlt."))?;
    let lines = logs::tail(&app.oc, &target.context, &target.namespace, &target.pod, container, q.previous.unwrap_or(false), q.tail(20))
        .await?;
    Ok(Json(json!({"lines": lines})))
}

async fn open_shell(State(app): State<AppState>, upgrade: WebSocketUpgrade, Query(q): Query<Scope>, headers: HeaderMap) -> Response {
    // Ein WebSocket unterliegt nicht der Herkunftsprüfung des Browsers, also hier von Hand:
    // Nur die eigene Oberfläche darf ihn öffnen, und nur mit dem Token.
    let origin_ok = match headers.get(header::ORIGIN).and_then(|o| o.to_str().ok()) {
        Some(origin) => origin.strip_prefix("http://").is_some_and(|host| app.is_local(host)),
        None => true,
    };
    if !origin_ok || q.token.as_deref() != Some(app.token.as_str()) {
        return ApiError::denied().into_response();
    }
    let checked = (|| {
        let (context, namespace, name) = (q.context()?, q.namespace()?, q.name()?);
        writable(&app, context)?;
        let container = q.container.as_deref().filter(|c| !c.is_empty());
        if container.is_some_and(|c| !valid_resource_name(c)) {
            return Err(ApiError::bad_request("Ungültiger Container."));
        }
        Ok(shell::exec_args(context, namespace, name, container))
    })();
    match checked {
        Ok(args) => {
            let oc = app.oc.clone();
            upgrade.on_upgrade(move |socket| shell::session(socket, oc, args))
        }
        Err(e) => e.into_response(),
    }
}

async fn list_files(State(app): State<AppState>, Query(q): Query<Scope>) -> ApiResult {
    let target = q.files()?;
    let paths: Vec<&str> = q.paths.as_deref().unwrap_or_default().split('\n').filter(|p| !p.is_empty()).collect();
    // `.` steht für das Arbeitsverzeichnis des Containers.
    if paths.len() > 64 || !paths.iter().all(|p| *p == "." || files::valid_path(p)) {
        return Err(ApiError::bad_request("Ungültiger Pfad."));
    }
    Ok(Json(json!({"listings": files::list(&app.oc, &target, &paths).await?})))
}

async fn read_file(State(app): State<AppState>, Query(q): Query<Scope>) -> ApiResult {
    let (target, path) = (q.files()?, q.path()?);
    Ok(Json(json!(files::read(&app.oc, &target, path).await?)))
}

/// Schreibt den Körper der Anfrage in eine Datei. Für Speichern im Editor und Hochladen; große
/// Dateien fließen durch, ohne ganz im Speicher zu landen.
async fn write_file(State(app): State<AppState>, Query(q): Query<Scope>, body: Body) -> ApiResult {
    let (target, path) = (q.files()?, q.changeable_path()?);
    writable(&app, &target.context)?;
    let new = q.new.unwrap_or(false);
    Ok(Json(json!(files::write(&app.oc, &target, path, q.expect, new, body.into_data_stream()).await?)))
}

async fn delete_file(State(app): State<AppState>, Json(q): Json<Scope>) -> ApiResult {
    let (target, path) = (q.files()?, q.changeable_path()?);
    writable(&app, &target.context)?;
    files::delete(&app.oc, &target, path, q.recursive.unwrap_or(false)).await?;
    Ok(Json(json!({"ok": true})))
}

async fn make_dir(State(app): State<AppState>, Json(q): Json<Scope>) -> ApiResult {
    let (target, path) = (q.files()?, q.changeable_path()?);
    writable(&app, &target.context)?;
    files::mkdir(&app.oc, &target, path).await?;
    Ok(Json(json!({"ok": true})))
}

/// Prüft, ob sich die Datei oder der Ordner herunterladen lässt, und gibt einen Link dafür aus.
async fn download_link(State(app): State<AppState>, Json(q): Json<Scope>) -> ApiResult {
    let dir = q.dir.unwrap_or(false);
    let path = if dir { q.changeable_path()? } else { q.path()? };
    let download = files::Download { target: q.files()?, path: path.to_string(), dir };
    files::check_download(&app.oc, &download).await?;
    let name = download.file_name();
    let ticket = app.downloads.issue(download);
    Ok(Json(json!({"url": format!("/api/files/download?ticket={ticket}"), "name": name})))
}

#[derive(Deserialize)]
struct TicketQuery {
    #[serde(default)]
    ticket: String,
}

async fn download_file(State(app): State<AppState>, Query(q): Query<TicketQuery>) -> Response {
    let Some(download) = app.downloads.redeem(&q.ticket) else {
        return (StatusCode::GONE, "Der Download-Link ist abgelaufen. Bitte in ocdeck neu herunterladen.").into_response();
    };
    match files::download(app.oc.clone(), &download).await {
        Ok(stream) => {
            let kind = if download.dir { "application/x-tar" } else { "application/octet-stream" };
            let disposition = files::content_disposition(&download.file_name());
            let mut response = Body::from_stream(stream).into_response();
            let headers = response.headers_mut();
            headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(kind));
            if let Ok(value) = HeaderValue::from_str(&disposition) {
                headers.insert(header::CONTENT_DISPOSITION, value);
            }
            headers.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
            headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            response
        }
        Err(e) => (StatusCode::BAD_GATEWAY, e.message).into_response(),
    }
}

#[derive(Deserialize)]
struct SettingsInput {
    protected_contexts: Option<Vec<String>>,
    favorites: Option<Vec<Favorite>>,
    notifications: Option<bool>,
    restore: Option<bool>,
}

fn settings_json(app: &App) -> Value {
    let s = app.settings.get();
    json!({
        "protected_contexts": s.protected_contexts,
        "favorites": s.favorites,
        "notifications": s.notifications,
        "restore": s.restore,
    })
}

async fn get_settings(State(app): State<AppState>) -> ApiResult {
    Ok(Json(settings_json(&app)))
}

async fn put_settings(State(app): State<AppState>, Json(input): Json<SettingsInput>) -> ApiResult {
    let favorites_ok = input.favorites.iter().flatten().all(|f| valid_context(&f.context) && valid_namespace(&f.namespace));
    if !favorites_ok || !input.protected_contexts.iter().flatten().all(|c| valid_context(c)) {
        return Err(ApiError::bad_request("Ungültige Einstellungen."));
    }
    app.settings
        .update(|s| {
            if let Some(v) = input.protected_contexts {
                s.protected_contexts = v;
            }
            if let Some(v) = input.favorites {
                s.favorites = v;
            }
            if let Some(v) = input.notifications {
                s.notifications = v;
            }
            if let Some(v) = input.restore {
                s.restore = v;
            }
        })
        .map_err(ApiError::storage)?;
    let _ = app.events.send(Event::Settings);
    Ok(Json(settings_json(&app)))
}

fn profile_json(p: &Profile) -> Value {
    let mut v = serde_json::to_value(p).unwrap_or(Value::Null);
    let preview = p.properties();
    v["needs_cluster"] = json!(props::lookups(&preview).is_ok_and(|l| !l.is_empty()));
    v["properties"] = json!(preview);
    v
}

async fn list_profiles(State(app): State<AppState>) -> ApiResult {
    let list: Vec<Value> = app.store.list().iter().map(profile_json).collect();
    Ok(Json(json!({"profiles": list})))
}

async fn create_profile(State(app): State<AppState>, Json(input): Json<ProfileInput>) -> ApiResult {
    let profile = app.store.create(input).map_err(ApiError::bad_request)?;
    let _ = app.events.send(Event::Profiles);
    Ok(Json(profile_json(&profile)))
}

async fn update_profile(State(app): State<AppState>, Path(id): Path<String>, Json(input): Json<ProfileInput>) -> ApiResult {
    let was_running = app.forwards.is_profile_running(&id);
    let profile = app.store.update(&id, input).map_err(ApiError::bad_request)?.ok_or_else(ApiError::not_found)?;
    // Laufende Forwards mit den neuen Einstellungen neu aufbauen.
    if was_running {
        app.forwards.stop_profile(&id).await;
    }
    app.forwards.forget_profile(&id);
    if was_running {
        app.forwards.start_profile(&profile);
    }
    app.remember_running();
    let _ = app.events.send(Event::Profiles);
    Ok(Json(profile_json(&profile)))
}

async fn delete_profile(State(app): State<AppState>, Path(id): Path<String>) -> ApiResult {
    app.forwards.stop_profile(&id).await;
    if !app.store.delete(&id).map_err(ApiError::storage)? {
        return Err(ApiError::not_found());
    }
    app.forwards.forget_profile(&id);
    app.remember_running();
    let _ = app.events.send(Event::Profiles);
    Ok(Json(json!({"deleted": id})))
}

/// Löst die Platzhalter auf und schreibt die Properties-Datei des Profils.
async fn write_profile_file(app: &App, profile: &Profile) -> Result<String, String> {
    let resolved = props::resolve(&app.oc, profile).await.map_err(|e| e.message)?;
    let path = props::write_file(&profile.properties_file, &profile.name, &resolved.text, resolved.sensitive)?;
    Ok(path.display().to_string())
}

async fn start_profile(State(app): State<AppState>, Path(id): Path<String>) -> ApiResult {
    let profile = app.store.get(&id).ok_or_else(ApiError::not_found)?;
    if profile.forwards.is_empty() {
        return Err(ApiError::bad_request("Dieses Profil hat noch keine Forwards."));
    }
    app.forwards.start_profile(&profile);
    app.remember_running();
    let _ = app.events.send(Event::Profiles);
    let mut out = profile_json(&profile);
    if !profile.properties_file.is_empty() {
        match write_profile_file(&app, &profile).await {
            Ok(path) => out["written"] = json!(path),
            Err(e) => out["warning"] = json!(format!("Die Properties-Datei wurde nicht geschrieben: {e}")),
        }
    }
    Ok(Json(out))
}

async fn stop_profile(State(app): State<AppState>, Path(id): Path<String>) -> ApiResult {
    let profile = app.store.get(&id).ok_or_else(ApiError::not_found)?;
    app.forwards.stop_profile(&id).await;
    app.remember_running();
    let _ = app.events.send(Event::Profiles);
    Ok(Json(profile_json(&profile)))
}

async fn start_forward(State(app): State<AppState>, Path((id, forward)): Path<(String, String)>) -> ApiResult {
    let profile = app.store.get(&id).ok_or_else(ApiError::not_found)?;
    let target = profile.forwards.iter().find(|f| f.id == forward).ok_or_else(ApiError::not_found)?;
    app.forwards.start(&profile, target);
    app.remember_running();
    Ok(Json(json!({"forwards": app.forwards.statuses()})))
}

async fn stop_forward(State(app): State<AppState>, Path((id, forward)): Path<(String, String)>) -> ApiResult {
    app.forwards.stop_forward(&id, &forward).await;
    app.remember_running();
    Ok(Json(json!({"forwards": app.forwards.statuses()})))
}

/// Der Properties-Block mit eingesetzten Werten aus Secrets und ConfigMaps.
async fn properties(State(app): State<AppState>, Path(id): Path<String>) -> ApiResult {
    let profile = app.store.get(&id).ok_or_else(ApiError::not_found)?;
    Ok(Json(json!({"text": props::resolve(&app.oc, &profile).await?.text})))
}

async fn write_properties(State(app): State<AppState>, Path(id): Path<String>) -> ApiResult {
    let profile = app.store.get(&id).ok_or_else(ApiError::not_found)?;
    if profile.properties_file.is_empty() {
        return Err(ApiError::bad_request("Für dieses Profil ist keine Properties-Datei eingetragen."));
    }
    let path = write_profile_file(&app, &profile).await.map_err(ApiError::bad_request)?;
    Ok(Json(json!({"path": path})))
}

async fn forwards(State(app): State<AppState>) -> ApiResult {
    Ok(Json(json!({"forwards": app.forwards.statuses()})))
}

async fn commands(State(app): State<AppState>) -> ApiResult {
    Ok(Json(json!({"commands": app.oc.history()})))
}

async fn events(State(app): State<AppState>) -> Sse<impl Stream<Item = Result<SseEvent, Infallible>>> {
    let stream = BroadcastStream::new(app.events.subscribe()).map(|item| {
        Ok(match item {
            Ok(event) => SseEvent::default().data(serde_json::to_string(&event).unwrap_or_default()),
            // Die Oberfläche war zu langsam und hat Ereignisse verpasst: alles neu laden lassen.
            Err(_) => SseEvent::default().data(r#"{"type":"resync"}"#),
        })
    });
    Sse::new(stream).keep_alive(KeepAlive::default())
}

#[derive(Deserialize)]
struct OpenInput {
    url: String,
}

/// Öffnet eine Adresse im Standardbrowser. Die Fenster-Hülle braucht das, weil sie selbst keine neuen Fenster aufmacht.
async fn open_url(Json(input): Json<OpenInput>) -> ApiResult {
    if !(input.url.starts_with("http://") || input.url.starts_with("https://")) {
        return Err(ApiError::bad_request("Nur http- und https-Adressen."));
    }
    open::that_detached(&input.url).map_err(|e| ApiError::storage(format!("Der Browser ließ sich nicht öffnen: {e}")))?;
    Ok(Json(json!({"ok": true})))
}

async fn quit(State(app): State<AppState>) -> ApiResult {
    app.quit.notify_one();
    Ok(Json(json!({"ok": true})))
}

async fn static_file(uri: Uri) -> Response {
    let path = uri.path().trim_start_matches('/');
    let path = if path.is_empty() { "index.html" } else { path };
    // Unbekannte Pfade liefern die Startseite, alles Weitere regelt die Oberfläche.
    let (name, file) = match Assets::get(path) {
        Some(f) => (path, f),
        None => match Assets::get("index.html") {
            Some(f) => ("index.html", f),
            None => return (StatusCode::NOT_FOUND, "Die Oberfläche fehlt in diesem Build.").into_response(),
        },
    };
    let mime = mime_guess::from_path(name).first_or_octet_stream();
    let mut response = (StatusCode::OK, file.data.into_owned()).into_response();
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_str(mime.as_ref()).unwrap_or(HeaderValue::from_static("application/octet-stream")));
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("default-src 'self'; style-src 'self' 'unsafe-inline'; frame-ancestors 'none'"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    response
}
