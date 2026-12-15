//! The running ocdeck, with what the API and the background tasks share.

use std::{path::PathBuf, sync::Arc, time::Duration};

use tokio::sync::{broadcast, Notify};

use crate::{
    actuator, cluster, debug,
    events::Event,
    files,
    forward::ForwardManager,
    localrun, notify,
    oc::Oc,
    profiles::{Started, Store},
    props,
    settings::SettingsStore,
    Error,
};

pub struct App {
    pub oc: Arc<Oc>,
    pub store: Store,
    pub settings: SettingsStore,
    pub forwards: ForwardManager,
    pub events: broadcast::Sender<Event>,
    /// The start token every request to the API must carry (see `server`).
    pub token: String,
    /// Port of the API on 127.0.0.1.
    pub port: u16,
    pub config_dir: PathBuf,
    pub openshift: cluster::OpenShift,
    /// Fires when ocdeck should quit (`ocdeck quit`).
    pub quit: Notify,
    /// Open download links for files from containers.
    pub downloads: files::Tickets,
    /// Forwards to debug agents in pods.
    pub debug: debug::Sessions,
    pub actuators: actuator::Endpoints,
    /// Local runs with their forwards and redirects.
    pub local: localrun::Runs,
}

impl App {
    /// Remembers which forwards are switched on, so the next start can resume them.
    pub fn remember_running(&self) {
        // Forwards for debugging and for local runs belong to no profile. The user starts them each time.
        let on: Vec<(String, String)> = self
            .forwards
            .switched_on()
            .into_iter()
            .filter_map(|key| Some((key.owner.profile()?.to_string(), key.forward)))
            .collect();
        let _ = self.settings.update(|s| s.running = on);
    }

    /// After a change to profiles or to which ones run, remember it and have the UI reload.
    pub fn profiles_changed(&self) {
        self.remember_running();
        let _ = self.events.send(Event::Profiles);
    }

    /// Starts a profile's forwards and writes its properties file if one is set.
    /// If only the file fails, the profile still runs, and `warning` holds the reason.
    pub async fn start_profile(&self, id: &str) -> Result<Started, Error> {
        let profile = self.store.get(id)?;
        if profile.forwards.is_empty() {
            return Err(Error::invalid("This profile has no forwards yet."));
        }
        self.forwards.start_profile(&profile);
        self.profiles_changed();
        let file = if profile.properties_file.is_empty() { None } else { Some(props::write(&self.oc, &profile).await) };
        let (written, warning) = match file {
            Some(Ok(path)) => (Some(path.display().to_string()), None),
            Some(Err(e)) => (None, Some(format!("The properties file was not written: {e}"))),
            None => (None, None),
        };
        Ok(Started { profile: profile.into(), written, warning })
    }

    /// Points out a problem in the UI and, if switched on, as a system notification.
    pub fn alert(&self, text: String) {
        alert(&self.events, &self.settings, text);
    }
}

/// Like `App::alert`, for tasks that only hold the events and the settings.
pub fn alert(events: &broadcast::Sender<Event>, settings: &SettingsStore, text: String) {
    let _ = events.send(Event::Notice { text: text.clone() });
    if settings.get().prefs.notifications {
        notify::send("ocdeck", &text);
    }
}

/// A timeout from the environment variable `var` (in seconds), otherwise `default`. This lets the
/// integration tests shorten waits that would otherwise take long.
pub fn duration_from_env(var: &str, default: Duration) -> Duration {
    std::env::var(var).ok().and_then(|v| v.parse().ok()).map_or(default, Duration::from_secs)
}
