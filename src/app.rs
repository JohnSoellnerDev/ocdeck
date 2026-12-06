//! Das laufende ocdeck: was die Schnittstelle und die Abläufe im Hintergrund gemeinsam brauchen.

use std::{path::PathBuf, sync::Arc, time::Duration};

use tokio::sync::{broadcast, Notify};

use crate::{
    actuator, cluster, debug, events::Event, files, forward::ForwardManager, localrun, notify, oc::Oc, profiles::Store,
    settings::SettingsStore,
};

pub struct App {
    pub oc: Arc<Oc>,
    pub store: Store,
    pub settings: SettingsStore,
    pub forwards: ForwardManager,
    pub events: broadcast::Sender<Event>,
    /// Das Start-Token, das jede Anfrage an die Schnittstelle tragen muss (siehe `server`).
    pub token: String,
    /// Port der Schnittstelle auf 127.0.0.1.
    pub port: u16,
    pub config_dir: PathBuf,
    pub openshift: cluster::OpenShift,
    /// Wird ausgelöst, wenn ocdeck sich beenden soll (`ocdeck quit`).
    pub quit: Notify,
    /// Offene Download-Links für Dateien aus Containern.
    pub downloads: files::Tickets,
    /// Forwards zu Debug-Agenten in Pods.
    pub debug: debug::Sessions,
    pub actuators: actuator::Endpoints,
    /// Lokale Starts mit ihren Forwards und Umleitungen.
    pub local: localrun::Runs,
}

impl App {
    /// Merkt sich, welche Forwards eingeschaltet sind, damit der nächste Start sie fortsetzen kann.
    pub fn remember_running(&self) {
        // Forwards zum Debuggen und für lokale Starts gehören zu keinem Profil; sie startet der Nutzer jedes Mal selbst.
        let on: Vec<(String, String)> = self
            .forwards
            .switched_on()
            .into_iter()
            .filter_map(|key| Some((key.owner.profile()?.to_string(), key.forward)))
            .collect();
        let _ = self.settings.update(|s| s.running = on);
    }

    /// Nach einer Änderung an Profilen oder daran, welche laufen: merken und die Oberfläche neu laden lassen.
    pub fn profiles_changed(&self) {
        self.remember_running();
        let _ = self.events.send(Event::Profiles);
    }

    /// Weist auf ein Problem hin: in der Oberfläche und, wenn eingeschaltet, als Mitteilung des Systems.
    pub fn alert(&self, text: String) {
        let _ = self.events.send(Event::Notice { text: text.clone(), problem: true });
        if self.settings.get().notifications {
            notify::send("ocdeck", &text);
        }
    }
}

/// Eine Frist aus der Umgebungsvariablen `var` (in Sekunden), sonst `default`. So verkürzen die
/// Integrationstests, worauf sie sonst lange warten müssten.
pub fn duration_from_env(var: &str, default: Duration) -> Duration {
    std::env::var(var).ok().and_then(|v| v.parse().ok()).map_or(default, Duration::from_secs)
}
