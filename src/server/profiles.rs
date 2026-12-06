//! Einstellungen, Profile und ihre Forwards.

use axum::{
    extract::{Path, State},
    Json,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::{ApiResult, AppState};
use crate::{
    app::App,
    events::Event,
    profiles::{valid_context, valid_namespace, Profile, ProfileInput},
    props,
    settings::Favorite,
    Error,
};

#[derive(Deserialize)]
pub(super) struct SettingsInput {
    protected_contexts: Option<Vec<String>>,
    favorites: Option<Vec<Favorite>>,
    notifications: Option<bool>,
    restore: Option<bool>,
}

/// Die Einstellungen, die die Oberfläche zeigt und ändert.
fn settings_json(app: &App) -> Value {
    let s = app.settings.get();
    json!({
        "protected_contexts": s.protected_contexts,
        "favorites": s.favorites,
        "notifications": s.notifications,
        "restore": s.restore,
    })
}

pub(super) async fn get_settings(State(app): State<AppState>) -> ApiResult {
    Ok(Json(settings_json(&app)))
}

pub(super) async fn put_settings(State(app): State<AppState>, Json(input): Json<SettingsInput>) -> ApiResult {
    let favorites_ok = input.favorites.iter().flatten().all(|f| valid_context(&f.context) && valid_namespace(&f.namespace));
    if !favorites_ok || !input.protected_contexts.iter().flatten().all(|c| valid_context(c)) {
        return Err(Error::invalid("Ungültige Einstellungen."));
    }
    app.settings.update(|s| {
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
    })?;
    let _ = app.events.send(Event::Settings);
    Ok(Json(settings_json(&app)))
}

/// Ein Profil, wie die Oberfläche es zeigt.
#[derive(Serialize)]
pub(super) struct ProfileView {
    #[serde(flatten)]
    profile: Profile,
    /// Der Block für die application.properties; Platzhalter für Secrets und ConfigMaps stehen noch darin.
    properties: String,
    /// Es gibt solche Platzhalter; erst der Cluster füllt sie.
    needs_cluster: bool,
}

impl From<Profile> for ProfileView {
    fn from(profile: Profile) -> Self {
        let properties = profile.properties();
        let needs_cluster = props::lookups(&properties).is_ok_and(|l| !l.is_empty());
        Self { profile, properties, needs_cluster }
    }
}

/// Ein gestartetes Profil, dazu wohin die Properties-Datei geschrieben wurde oder warum nicht.
#[derive(Serialize)]
pub(super) struct Started {
    #[serde(flatten)]
    profile: ProfileView,
    #[serde(skip_serializing_if = "Option::is_none")]
    written: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    warning: Option<String>,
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
    let was_running = app.forwards.is_profile_running(&id);
    let profile = app.store.update(&id, input)?;
    // Laufende Forwards mit den neuen Einstellungen neu aufbauen. Die Zustände auch sonst vergessen:
    // Gelöschte Forwards sollen nicht als „gestoppt“ stehen bleiben.
    if was_running {
        app.forwards.stop_profile(&id).await;
    }
    app.forwards.forget_profile(&id);
    if was_running {
        app.forwards.start_profile(&profile);
    }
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

/// Löst die Platzhalter auf und schreibt die Properties-Datei des Profils.
async fn write_profile_file(app: &App, profile: &Profile) -> Result<String, Error> {
    let resolved = props::resolve(&app.oc, profile).await?;
    let path = props::write_file(&profile.properties_file, &profile.name, &resolved.text, resolved.sensitive)?;
    Ok(path.display().to_string())
}

pub(super) async fn start(State(app): State<AppState>, Path(id): Path<String>) -> ApiResult<Started> {
    let profile = app.store.get(&id)?;
    if profile.forwards.is_empty() {
        return Err(Error::invalid("Dieses Profil hat noch keine Forwards."));
    }
    app.forwards.start_profile(&profile);
    app.profiles_changed();
    let (mut written, mut warning) = (None, None);
    if !profile.properties_file.is_empty() {
        match write_profile_file(&app, &profile).await {
            Ok(path) => written = Some(path),
            Err(e) => warning = Some(format!("Die Properties-Datei wurde nicht geschrieben: {e}")),
        }
    }
    Ok(Json(Started { profile: profile.into(), written, warning }))
}

pub(super) async fn stop(State(app): State<AppState>, Path(id): Path<String>) -> ApiResult<ProfileView> {
    let profile = app.store.get(&id)?;
    app.forwards.stop_profile(&id).await;
    app.profiles_changed();
    Ok(Json(profile.into()))
}

pub(super) async fn start_forward(State(app): State<AppState>, Path((id, forward)): Path<(String, String)>) -> ApiResult {
    let profile = app.store.get(&id)?;
    let target = profile.forwards.iter().find(|f| f.id == forward).ok_or_else(|| Error::missing("Diesen Forward gibt es nicht (mehr)."))?;
    app.forwards.start(&profile, target);
    app.remember_running();
    Ok(Json(json!({"forwards": app.forwards.statuses()})))
}

pub(super) async fn stop_forward(State(app): State<AppState>, Path((id, forward)): Path<(String, String)>) -> ApiResult {
    app.forwards.stop_forward(&id, &forward).await;
    app.remember_running();
    Ok(Json(json!({"forwards": app.forwards.statuses()})))
}

/// Der Properties-Block mit eingesetzten Werten aus Secrets und ConfigMaps.
pub(super) async fn properties(State(app): State<AppState>, Path(id): Path<String>) -> ApiResult {
    let profile = app.store.get(&id)?;
    Ok(Json(json!({"text": props::resolve(&app.oc, &profile).await?.text})))
}

pub(super) async fn write_properties(State(app): State<AppState>, Path(id): Path<String>) -> ApiResult {
    let profile = app.store.get(&id)?;
    if profile.properties_file.is_empty() {
        return Err(Error::invalid("Für dieses Profil ist keine Properties-Datei eingetragen."));
    }
    let path = write_profile_file(&app, &profile).await?;
    Ok(Json(json!({"path": path})))
}

pub(super) async fn forwards(State(app): State<AppState>) -> ApiResult {
    Ok(Json(json!({"forwards": app.forwards.statuses()})))
}
