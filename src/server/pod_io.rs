//! Logs und Dateien in Containern. Das Terminal und das Herunterladen prüfen ihren Zugang selbst
//! und stehen deshalb in `server`.

use std::convert::Infallible;

use axum::{
    body::Body,
    extract::{Query, State},
    response::sse::{Event as SseEvent, KeepAlive, Sse},
    Json,
};
use futures_util::{Stream, StreamExt};
use serde_json::json;
use tokio_stream::wrappers::ReceiverStream;

use super::{ok, ApiResult, AppState, Scope};
use crate::{
    files::{self, Content, Written},
    logs, Error,
};

pub(super) async fn follow_logs(State(app): State<AppState>, Query(q): Query<Scope>) -> Result<Sse<impl Stream<Item = Result<SseEvent, Infallible>>>, Error> {
    let (context, namespace, names) = (q.context()?, q.namespace()?, q.pod_names()?);
    let window = match q.since {
        Some(secs) => logs::Window::Since(secs.clamp(1, 3600)),
        None => logs::Window::Tail(q.tail(200)),
    };
    let lines = logs::follow(app.oc.clone(), context.to_string(), namespace.to_string(), names, window);
    let stream = ReceiverStream::new(lines).map(|message| Ok(SseEvent::default().data(serde_json::to_string(&message).unwrap_or_default())));
    Ok(Sse::new(stream).keep_alive(KeepAlive::default()))
}

pub(super) async fn previous_logs(State(app): State<AppState>, Query(q): Query<Scope>) -> ApiResult {
    let lines = logs::previous(&app.oc, q.context()?, q.namespace()?, q.name()?, q.tail(500)).await?;
    Ok(Json(json!({"lines": lines})))
}

/// Die letzten Zeilen eines Containers, für die Diagnose eines Pods.
pub(super) async fn log_tail(State(app): State<AppState>, Query(q): Query<Scope>) -> ApiResult {
    let target = q.pod_container()?;
    if target.container.is_none() {
        return Err(Error::invalid("Container fehlt."));
    }
    let lines = logs::tail(&app.oc, &target, q.previous.unwrap_or(false), q.tail(20)).await?;
    Ok(Json(json!({"lines": lines})))
}

pub(super) async fn list_files(State(app): State<AppState>, Query(q): Query<Scope>) -> ApiResult {
    let target = q.pod_container()?;
    let paths: Vec<&str> = q.paths.as_deref().unwrap_or_default().split('\n').filter(|p| !p.is_empty()).collect();
    // `.` steht für das Arbeitsverzeichnis des Containers.
    if paths.len() > 64 || !paths.iter().all(|p| *p == "." || files::valid_path(p)) {
        return Err(Error::invalid("Ungültiger Pfad."));
    }
    Ok(Json(json!({"listings": files::list(&app.oc, &target, &paths).await?})))
}

pub(super) async fn read_file(State(app): State<AppState>, Query(q): Query<Scope>) -> ApiResult<Content> {
    let (target, path) = (q.pod_container()?, q.path()?);
    Ok(Json(files::read(&app.oc, &target, path).await?))
}

/// Schreibt den Körper der Anfrage in eine Datei. Für Speichern im Editor und Hochladen; große
/// Dateien fließen durch, ohne ganz im Speicher zu landen.
pub(super) async fn write_file(State(app): State<AppState>, Query(q): Query<Scope>, body: Body) -> ApiResult<Written> {
    let (target, path) = (q.pod_container()?, q.changeable_path()?);
    app.settings.ensure_writable(&target.context)?;
    let new = q.new.unwrap_or(false);
    Ok(Json(files::write(&app.oc, &target, path, q.expect, new, body.into_data_stream()).await?))
}

pub(super) async fn delete_file(State(app): State<AppState>, Json(q): Json<Scope>) -> ApiResult {
    let (target, path) = (q.pod_container()?, q.changeable_path()?);
    app.settings.ensure_writable(&target.context)?;
    files::delete(&app.oc, &target, path, q.recursive.unwrap_or(false)).await?;
    ok()
}

pub(super) async fn make_dir(State(app): State<AppState>, Json(q): Json<Scope>) -> ApiResult {
    let (target, path) = (q.pod_container()?, q.changeable_path()?);
    app.settings.ensure_writable(&target.context)?;
    files::mkdir(&app.oc, &target, path).await?;
    ok()
}

/// Prüft, ob sich die Datei oder der Ordner herunterladen lässt, und gibt einen Link dafür aus.
pub(super) async fn download_link(State(app): State<AppState>, Json(q): Json<Scope>) -> ApiResult {
    let dir = q.dir.unwrap_or(false);
    let path = if dir { q.changeable_path()? } else { q.path()? };
    let download = files::Download { target: q.pod_container()?, path: path.to_string(), dir };
    files::check_download(&app.oc, &download).await?;
    let name = download.file_name();
    let ticket = app.downloads.issue(download);
    Ok(Json(json!({"url": format!("/api/files/download?ticket={ticket}"), "name": name})))
}
