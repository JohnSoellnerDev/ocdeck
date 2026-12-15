//! Settings, profiles and their forwards.

use axum::{
    extract::{Path, State},
    Json,
};
use serde_json::json;

use super::{ApiResult, AppState};
use crate::{
    events::Event,
    forward::{Key, Owner},
    profiles::{ProfileInput, ProfileView, Started},
    props,
    settings::{Prefs, PrefsPatch},
    Error,
};

pub(super) async fn get_settings(State(app): State<AppState>) -> ApiResult<Prefs> {
    Ok(Json(app.settings.get().prefs))
}

pub(super) async fn put_settings(State(app): State<AppState>, Json(patch): Json<PrefsPatch>) -> ApiResult<Prefs> {
    let prefs = app.settings.apply(patch)?;
    let _ = app.events.send(Event::Settings);
    Ok(Json(prefs))
}

pub(super) async fn list(State(app): State<AppState>) -> ApiResult {
    let list: Vec<ProfileView> = app.store.list().into_iter().map(ProfileView::from).collect();
    Ok(Json(json!({"profiles": list})))
}

pub(super) async fn create(State(app): State<AppState>, Json(input): Json<ProfileInput>) -> ApiResult<ProfileView> {
    let profile = app.store.create(input)?;
    let _ = app.events.send(Event::Profiles);
    Ok(Json(profile.into()))
}

pub(super) async fn update(State(app): State<AppState>, Path(id): Path<String>, Json(input): Json<ProfileInput>) -> ApiResult<ProfileView> {
    let profile = app.store.update(&id, input)?;
    app.forwards.reload_profile(&profile).await;
    app.profiles_changed();
    Ok(Json(profile.into()))
}

pub(super) async fn delete(State(app): State<AppState>, Path(id): Path<String>) -> ApiResult {
    app.forwards.stop_profile(&id).await;
    app.store.delete(&id)?;
    app.forwards.forget_profile(&id);
    app.profiles_changed();
    Ok(Json(json!({"deleted": id})))
}

pub(super) async fn start(State(app): State<AppState>, Path(id): Path<String>) -> ApiResult<Started> {
    Ok(Json(app.start_profile(&id).await?))
}

pub(super) async fn stop(State(app): State<AppState>, Path(id): Path<String>) -> ApiResult<ProfileView> {
    let profile = app.store.get(&id)?;
    app.forwards.stop_profile(&id).await;
    app.profiles_changed();
    Ok(Json(profile.into()))
}

pub(super) async fn start_forward(State(app): State<AppState>, Path((id, forward)): Path<(String, String)>) -> ApiResult {
    let profile = app.store.get(&id)?;
    let target =
        profile.forwards.iter().find(|f| f.id == forward).ok_or_else(|| Error::missing("This forward doesn't exist (any more)."))?;
    app.forwards.start(&profile, target);
    app.remember_running();
    Ok(Json(json!({"forwards": app.forwards.statuses()})))
}

pub(super) async fn stop_forward(State(app): State<AppState>, Path((id, forward)): Path<(String, String)>) -> ApiResult {
    app.forwards.stop(&Key::new(Owner::Profile(id), forward)).await;
    app.remember_running();
    Ok(Json(json!({"forwards": app.forwards.statuses()})))
}

/// The properties block with the values from Secrets and ConfigMaps filled in.
pub(super) async fn properties(State(app): State<AppState>, Path(id): Path<String>) -> ApiResult {
    let profile = app.store.get(&id)?;
    Ok(Json(json!({"text": props::resolve(&app.oc, &profile).await?.text})))
}

pub(super) async fn write_properties(State(app): State<AppState>, Path(id): Path<String>) -> ApiResult {
    let path = props::write(&app.oc, &app.store.get(&id)?).await?;
    Ok(Json(json!({"path": path.display().to_string()})))
}

pub(super) async fn forwards(State(app): State<AppState>) -> ApiResult {
    Ok(Json(json!({"forwards": app.forwards.statuses()})))
}
