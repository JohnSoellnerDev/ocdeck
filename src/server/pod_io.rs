//! Logs and files in containers. The terminal and the download check their access themselves
//! and so live in `server`.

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

pub(super) async fn follow_logs(
    State(app): State<AppState>,
    Query(q): Query<Scope>,
) -> Result<Sse<impl Stream<Item = Result<SseEvent, Infallible>>>, Error> {
    let lines = logs::follow(app.oc.clone(), q.pods()?, q.log_window(200));
    let stream =
        ReceiverStream::new(lines).map(|message| Ok(SseEvent::default().data(serde_json::to_string(&message).unwrap_or_default())));
    Ok(Sse::new(stream).keep_alive(KeepAlive::default()))
}

pub(super) async fn previous_logs(State(app): State<AppState>, Query(q): Query<Scope>) -> ApiResult {
    let lines = logs::previous(&app.oc, &q.pod()?, q.tail(500)).await?;
    Ok(Json(json!({"lines": lines})))
}

/// The last lines of a container, for a pod's diagnosis.
pub(super) async fn log_tail(State(app): State<AppState>, Query(q): Query<Scope>) -> ApiResult {
    let lines = logs::tail(&app.oc, &q.named_container()?, q.previous, q.tail(20)).await?;
    Ok(Json(json!({"lines": lines})))
}

pub(super) async fn list_files(State(app): State<AppState>, Query(q): Query<Scope>) -> ApiResult {
    let (target, paths) = (q.pod_container()?, q.paths()?);
    Ok(Json(json!({"listings": files::list(&app.oc, &target, &paths).await?})))
}

pub(super) async fn read_file(State(app): State<AppState>, Query(q): Query<Scope>) -> ApiResult<Content> {
    let (target, path) = (q.pod_container()?, q.path()?);
    Ok(Json(files::read(&app.oc, &target, path).await?))
}

/// Writes the request body to a file. For saving in the editor and for uploads. Large
/// files stream through without landing in memory whole.
pub(super) async fn write_file(State(app): State<AppState>, Query(q): Query<Scope>, body: Body) -> ApiResult<Written> {
    let (target, path) = (q.pod_container_to_change(&app.settings)?, q.changeable_path()?);
    Ok(Json(files::write(&app.oc, &target, path, q.expect, q.new, body.into_data_stream()).await?))
}

pub(super) async fn delete_file(State(app): State<AppState>, Json(q): Json<Scope>) -> ApiResult {
    let (target, path) = (q.pod_container_to_change(&app.settings)?, q.changeable_path()?);
    files::delete(&app.oc, &target, path, q.recursive).await?;
    ok()
}

pub(super) async fn make_dir(State(app): State<AppState>, Json(q): Json<Scope>) -> ApiResult {
    let (target, path) = (q.pod_container_to_change(&app.settings)?, q.changeable_path()?);
    files::mkdir(&app.oc, &target, path).await?;
    ok()
}

/// Checks whether the file or folder can be downloaded and hands out a link for it.
pub(super) async fn download_link(State(app): State<AppState>, Json(q): Json<Scope>) -> ApiResult {
    let path = if q.dir { q.changeable_path()? } else { q.path()? };
    let download = files::Download { target: q.pod_container()?, path: path.to_string(), dir: q.dir };
    files::check_download(&app.oc, &download).await?;
    let name = download.file_name();
    let ticket = app.downloads.issue(download);
    Ok(Json(json!({"url": format!("/api/files/download?ticket={ticket}"), "name": name})))
}
