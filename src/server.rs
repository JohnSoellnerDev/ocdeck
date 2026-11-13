//! Lokale HTTP-Schnittstelle zwischen Kern und Oberfläche.
//!
//! Lauscht nur auf 127.0.0.1. Jede Anfrage an `/api` braucht das Start-Token im Kopf
//! `x-ocdeck-token`. Eine fremde Webseite im Browser kann diesen Kopf nicht setzen und
//! damit keine `oc`-Befehle auslösen.

use std::{
    collections::HashMap,
    convert::Infallible,
    sync::{Arc, Mutex},
};

use axum::{
    extract::{Path, Query, Request, State},
    http::{header, HeaderValue, StatusCode, Uri},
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
use tokio::sync::broadcast;
use tokio_stream::wrappers::BroadcastStream;

use crate::{
    cluster,
    events::Event,
    forward::ForwardManager,
    oc::{Oc, OcError},
    profiles::{valid_context, valid_namespace, Profile, ProfileInput, Store},
};

pub struct App {
    pub oc: Arc<Oc>,
    pub store: Store,
    pub forwards: ForwardManager,
    pub events: broadcast::Sender<Event>,
    pub token: String,
    pub port: u16,
    pub config_dir: String,
    /// Je Kontext: Kennt der Cluster die OpenShift-Projekte?
    pub openshift: Mutex<HashMap<String, bool>>,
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
    fn bad_request(message: impl Into<String>) -> Self {
        Self { status: StatusCode::BAD_REQUEST, kind: "invalid".into(), message: message.into() }
    }
    fn not_found() -> Self {
        Self { status: StatusCode::NOT_FOUND, kind: "not_found".into(), message: "Dieses Profil gibt es nicht (mehr).".into() }
    }
    fn storage(message: String) -> Self {
        Self { status: StatusCode::INTERNAL_SERVER_ERROR, kind: "storage".into(), message }
    }
}

impl From<OcError> for ApiError {
    fn from(e: OcError) -> Self {
        let kind = serde_json::to_value(e.kind).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default();
        Self { status: StatusCode::BAD_GATEWAY, kind, message: e.message }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, Json(json!({"error": {"kind": self.kind, "message": self.message}}))).into_response()
    }
}

type ApiResult = Result<Json<Value>, ApiError>;

#[derive(Deserialize)]
struct Scope {
    context: String,
    #[serde(default)]
    namespace: Option<String>,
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
}

pub fn router(app: AppState) -> Router {
    let api = Router::new()
        .route("/session", get(session))
        .route("/contexts", get(contexts))
        .route("/whoami", get(whoami))
        .route("/namespaces", get(namespaces))
        .route("/pods", get(pods))
        .route("/services", get(services))
        .route("/profiles", get(list_profiles).post(create_profile))
        .route("/profiles/{id}", put(update_profile).delete(delete_profile))
        .route("/profiles/{id}/start", post(start_profile))
        .route("/profiles/{id}/stop", post(stop_profile))
        .route("/profiles/{id}/forwards/{forward}/start", post(start_forward))
        .route("/profiles/{id}/forwards/{forward}/stop", post(stop_forward))
        .route("/forwards", get(forwards))
        .route("/commands", get(commands))
        .route("/events", get(events))
        .fallback(|| async { ApiError { status: StatusCode::NOT_FOUND, kind: "not_found".into(), message: "Unbekannter Pfad.".into() } })
        .layer(middleware::from_fn_with_state(app.clone(), guard));
    Router::new().nest("/api", api).fallback(static_file).with_state(app)
}

/// Lässt nur Anfragen durch, die an diese Adresse gerichtet sind und das Start-Token tragen.
async fn guard(State(app): State<AppState>, req: Request, next: Next) -> Response {
    let host = req.headers().get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or_default();
    let host_ok = host == format!("127.0.0.1:{}", app.port) || host == format!("localhost:{}", app.port);
    let token_ok = req.headers().get("x-ocdeck-token").and_then(|h| h.to_str().ok()) == Some(app.token.as_str());
    if !host_ok || !token_ok {
        return ApiError {
            status: StatusCode::UNAUTHORIZED,
            kind: "token".into(),
            message: "Zugriff nur mit dem Start-Link von ocdeck.".into(),
        }
        .into_response();
    }
    next.run(req).await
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

async fn namespaces(State(app): State<AppState>, Query(q): Query<Scope>) -> ApiResult {
    let context = q.context()?;
    let known = app.openshift.lock().unwrap().get(context).copied();
    let (namespaces, openshift) = cluster::namespaces(&app.oc, context, known).await?;
    app.openshift.lock().unwrap().insert(context.to_string(), openshift);
    Ok(Json(json!({"namespaces": namespaces, "openshift": openshift})))
}

async fn pods(State(app): State<AppState>, Query(q): Query<Scope>) -> ApiResult {
    Ok(Json(json!({"pods": cluster::pods(&app.oc, q.context()?, q.namespace()?).await?})))
}

async fn services(State(app): State<AppState>, Query(q): Query<Scope>) -> ApiResult {
    let (context, namespace) = (q.context()?, q.namespace()?);
    let openshift = app.openshift.lock().unwrap().get(context).copied() == Some(true);
    let services = cluster::services(&app.oc, context, namespace).await?;
    // Routes gibt es nur auf OpenShift. Fehlt das Recht dafür, bleibt die Liste leer.
    let routes = if openshift { cluster::routes(&app.oc, context, namespace).await.unwrap_or_default() } else { Vec::new() };
    Ok(Json(json!({"services": services, "routes": routes})))
}

fn profile_json(app: &App, p: &Profile) -> Value {
    let mut v = serde_json::to_value(p).unwrap_or(Value::Null);
    v["properties"] = json!(p.properties());
    v["running"] = json!(app.forwards.is_profile_running(&p.id));
    v
}

async fn list_profiles(State(app): State<AppState>) -> ApiResult {
    let list: Vec<Value> = app.store.list().iter().map(|p| profile_json(&app, p)).collect();
    Ok(Json(json!({"profiles": list})))
}

async fn create_profile(State(app): State<AppState>, Json(input): Json<ProfileInput>) -> ApiResult {
    let profile = app.store.create(input).map_err(ApiError::bad_request)?;
    let _ = app.events.send(Event::Profiles);
    Ok(Json(profile_json(&app, &profile)))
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
    let _ = app.events.send(Event::Profiles);
    Ok(Json(profile_json(&app, &profile)))
}

async fn delete_profile(State(app): State<AppState>, Path(id): Path<String>) -> ApiResult {
    app.forwards.stop_profile(&id).await;
    if !app.store.delete(&id).map_err(ApiError::storage)? {
        return Err(ApiError::not_found());
    }
    app.forwards.forget_profile(&id);
    let _ = app.events.send(Event::Profiles);
    Ok(Json(json!({"deleted": id})))
}

async fn start_profile(State(app): State<AppState>, Path(id): Path<String>) -> ApiResult {
    let profile = app.store.get(&id).ok_or_else(ApiError::not_found)?;
    if profile.forwards.is_empty() {
        return Err(ApiError::bad_request("Dieses Profil hat noch keine Forwards."));
    }
    app.forwards.start_profile(&profile);
    let _ = app.events.send(Event::Profiles);
    Ok(Json(profile_json(&app, &profile)))
}

async fn stop_profile(State(app): State<AppState>, Path(id): Path<String>) -> ApiResult {
    let profile = app.store.get(&id).ok_or_else(ApiError::not_found)?;
    app.forwards.stop_profile(&id).await;
    let _ = app.events.send(Event::Profiles);
    Ok(Json(profile_json(&app, &profile)))
}

async fn start_forward(State(app): State<AppState>, Path((id, forward)): Path<(String, String)>) -> ApiResult {
    let profile = app.store.get(&id).ok_or_else(ApiError::not_found)?;
    let target = profile.forwards.iter().find(|f| f.id == forward).ok_or_else(ApiError::not_found)?;
    app.forwards.start(&profile, target);
    Ok(Json(json!({"forwards": app.forwards.statuses()})))
}

async fn stop_forward(State(app): State<AppState>, Path((id, forward)): Path<(String, String)>) -> ApiResult {
    app.forwards.stop_forward(&id, &forward).await;
    Ok(Json(json!({"forwards": app.forwards.statuses()})))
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
