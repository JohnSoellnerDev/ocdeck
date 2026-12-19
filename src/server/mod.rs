//! Local HTTP API between the core and the UI.
//!
//! Listens only on 127.0.0.1. Every request to `/api` needs the start token in the header
//! `x-ocdeck-token`. A foreign web page in the browser can't set this header, so it can't
//! trigger any `oc` commands. The terminal runs over a WebSocket, which has no custom
//! headers. There the token comes as a parameter and the origin is checked.
//! The browser fetches downloads through a link that carries a ticket valid only once.
//! All three checks are in this file. `guard` lets the terminal and the download through without
//! the token header, and the two handlers that check it themselves are right next to it.

mod cluster;
mod debug;
mod local;
mod loggers;
mod pod_io;
mod profiles;
mod scope;

use std::{convert::Infallible, sync::Arc};

use axum::{
    body::Body,
    extract::{ws::WebSocketUpgrade, Query, Request, State},
    http::{header, HeaderMap, HeaderValue, StatusCode, Uri},
    middleware::{self, Next},
    response::{
        sse::{Event as SseEvent, KeepAlive, Sse},
        IntoResponse, Response,
    },
    routing::{delete, get, post, put},
    Json, Router,
};
use futures_util::{Stream, StreamExt};
use rust_embed::RustEmbed;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio_stream::wrappers::BroadcastStream;

use crate::{app::App, events::Event, files, shell, Error, ErrorKind};
use scope::Scope;

type AppState = Arc<App>;

type ApiResult<T = Value> = Result<Json<T>, Error>;

#[derive(RustEmbed)]
#[folder = "ui/dist"]
struct Assets;

/// The answer when there is nothing else to report.
fn ok() -> ApiResult {
    Ok(Json(json!({"ok": true})))
}

pub fn router(app: AppState) -> Router {
    let api = Router::new()
        .route("/session", get(session))
        .route("/contexts", get(cluster::contexts))
        .route("/whoami", get(cluster::whoami))
        .route("/login", post(cluster::login))
        .route("/namespaces", get(cluster::namespaces))
        .route("/pods", get(cluster::pods))
        .route("/pod", get(cluster::pod))
        .route("/pods/delete", post(cluster::delete_pod))
        .route("/services", get(cluster::services))
        .route("/workloads", get(cluster::workloads))
        .route("/workloads/restart", post(cluster::restart_workload))
        .route("/workloads/scale", post(cluster::scale_workload))
        .route("/debug", get(debug::sessions))
        .route("/debug/start", post(debug::start))
        .route("/debug/connect", post(debug::connect))
        .route("/debug/disconnect", post(debug::disconnect))
        .route("/debug/stop", post(debug::stop))
        .route("/local", get(local::runs))
        .route("/local/preview", post(local::preview))
        .route("/local/project", get(local::project))
        .route("/local/setup", post(local::setup))
        .route("/local/restore", post(local::restore))
        .route("/local/{id}", delete(local::remove))
        .route("/local/{id}/prepare", post(local::prepare))
        .route("/local/{id}/back", post(local::back))
        .route("/local/{id}/stop", post(local::stop))
        .route("/loggers", get(loggers::view).post(loggers::set_level))
        .route("/loggers/expose", post(loggers::expose))
        .route("/loggers/conceal", post(loggers::conceal))
        .route("/configmaps", get(cluster::configmaps))
        .route("/secrets", get(cluster::secrets))
        .route("/secret", get(cluster::secret))
        .route("/logs", get(pod_io::follow_logs))
        .route("/logs/previous", get(pod_io::previous_logs))
        .route("/logs/tail", get(pod_io::log_tail))
        .route("/shell", get(open_shell))
        .route("/files/list", get(pod_io::list_files))
        .route("/files/read", get(pod_io::read_file))
        .route("/files/write", put(pod_io::write_file))
        .route("/files/delete", post(pod_io::delete_file))
        .route("/files/mkdir", post(pod_io::make_dir))
        .route("/files/link", post(pod_io::download_link))
        .route("/files/download", get(download_file))
        .route("/settings", get(profiles::get_settings).put(profiles::put_settings))
        .route("/profiles", get(profiles::list).post(profiles::create))
        .route("/profiles/{id}", put(profiles::update).delete(profiles::delete))
        .route("/profiles/{id}/start", post(profiles::start))
        .route("/profiles/{id}/stop", post(profiles::stop))
        .route("/profiles/{id}/forwards/{forward}/start", post(profiles::start_forward))
        .route("/profiles/{id}/forwards/{forward}/stop", post(profiles::stop_forward))
        .route("/profiles/{id}/properties", get(profiles::properties))
        .route("/profiles/{id}/properties/write", post(profiles::write_properties))
        .route("/forwards", get(profiles::forwards))
        .route("/commands", get(commands))
        .route("/events", get(events))
        .route("/open", post(open_url))
        .route("/quit", post(quit))
        .fallback(|| async { Error::missing("Unknown path.") })
        .layer(middleware::from_fn_with_state(app.clone(), guard));
    Router::new().nest("/api", api).fallback(static_file).with_state(app)
}

impl App {
    fn is_local(&self, host: &str) -> bool {
        host == format!("127.0.0.1:{}", self.port) || host == format!("localhost:{}", self.port)
    }
}

/// Lets through only requests that are addressed to this address and carry the start token.
async fn guard(State(app): State<AppState>, req: Request, next: Next) -> Response {
    let host = req.headers().get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or_default();
    // The terminal checks its token itself, because a WebSocket can't send custom headers.
    // A download comes through a link from the browser and carries its own ticket for that.
    let checks_itself = matches!(req.uri().path(), "/shell" | "/files/download");
    let token_ok = req.headers().get("x-ocdeck-token").and_then(|h| h.to_str().ok()) == Some(app.token.as_str());
    if !app.is_local(host) || !(token_ok || checks_itself) {
        return denied().into_response();
    }
    next.run(req).await
}

fn denied() -> Error {
    Error::new(ErrorKind::Token, "Access only with ocdeck's start link.")
}

async fn open_shell(
    State(app): State<AppState>,
    upgrade: WebSocketUpgrade,
    Query(q): Query<Scope>,
    headers: HeaderMap,
) -> Result<Response, Error> {
    // A WebSocket isn't subject to the browser's origin check, so it is checked here by hand.
    // Only ocdeck's own UI may open it, and only with the token.
    let origin_ok = match headers.get(header::ORIGIN).and_then(|o| o.to_str().ok()) {
        Some(origin) => origin.strip_prefix("http://").is_some_and(|host| app.is_local(host)),
        None => true,
    };
    if !origin_ok || q.token.as_deref() != Some(app.token.as_str()) {
        return Err(denied());
    }
    let target = q.pod_container_to_change(&app.settings)?;
    let oc = app.oc.clone();
    Ok(upgrade.on_upgrade(move |socket| shell::session(socket, oc, target)))
}

#[derive(Deserialize)]
struct TicketQuery {
    #[serde(default)]
    ticket: String,
}

async fn download_file(State(app): State<AppState>, Query(q): Query<TicketQuery>) -> Response {
    let Some(download) = app.downloads.redeem(&q.ticket) else {
        return (StatusCode::GONE, "The download link has expired. Start the download again in ocdeck.").into_response();
    };
    match files::download(&app.oc, &download).await {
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
        Err(e) => (e.kind.status(), e.message).into_response(),
    }
}

async fn session() -> ApiResult {
    Ok(Json(json!({"version": crate::runtime::VERSION})))
}

async fn commands(State(app): State<AppState>) -> ApiResult {
    Ok(Json(json!({"commands": app.oc.history()})))
}

async fn events(State(app): State<AppState>) -> Sse<impl Stream<Item = Result<SseEvent, Infallible>>> {
    let stream = BroadcastStream::new(app.events.subscribe()).map(|item| {
        // An error here means the UI was too slow and missed events.
        let event = item.unwrap_or(Event::Resync);
        Ok(SseEvent::default().data(serde_json::to_string(&event).unwrap_or_default()))
    });
    Sse::new(stream).keep_alive(KeepAlive::default())
}

#[derive(Deserialize)]
struct OpenInput {
    url: String,
}

/// Only web addresses. Any other kind could start a program on this machine.
fn openable(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://")
}

/// Opens an address in the default browser. The desktop app needs this, because it opens no new windows itself.
async fn open_url(Json(input): Json<OpenInput>) -> ApiResult {
    if !openable(&input.url) {
        return Err(Error::invalid("Only http and https addresses."));
    }
    open::that_detached(&input.url).map_err(|e| Error::io(format!("The browser would not open: {e}")))?;
    ok()
}

async fn quit(State(app): State<AppState>) -> ApiResult {
    app.quit.notify_one();
    ok()
}

async fn static_file(uri: Uri) -> Response {
    let path = uri.path().trim_start_matches('/');
    let path = if path.is_empty() { "index.html" } else { path };
    // Unknown paths return the start page. The UI handles everything else.
    let (name, file) = match Assets::get(path) {
        Some(f) => (path, f),
        None => match Assets::get("index.html") {
            Some(f) => ("index.html", f),
            None => return (StatusCode::NOT_FOUND, "The UI is missing from this build.").into_response(),
        },
    };
    let mime = mime_guess::from_path(name).first_or_octet_stream();
    let mut response = (StatusCode::OK, file.data.into_owned()).into_response();
    let headers = response.headers_mut();
    headers
        .insert(header::CONTENT_TYPE, HeaderValue::from_str(mime.as_ref()).unwrap_or(HeaderValue::from_static("application/octet-stream")));
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("default-src 'self'; style-src 'self' 'unsafe-inline'; frame-ancestors 'none'"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    response
}

#[cfg(test)]
#[path = "../../tests/unit/server/server.tests.rs"]
mod tests;
