//! Überwacht `oc port-forward`-Prozesse.
//!
//! Jeder Forward bekommt einen eigenen Aufpasser (`supervisor`). Der sucht hinter dem Ziel (Service,
//! Deployment ...) einen bereiten Pod, leitet auf genau diesen weiter und beobachtet ihn.
//! Wird der Pod beendet, baut der Aufpasser den Forward sofort zu einem anderen Pod neu auf,
//! statt erst beim nächsten fehlgeschlagenen Zugriff. Ist der lokale Port belegt, wartet er,
//! bis er frei wird.
//!
//! Zeigt ein Forward auf eine Adresse außerhalb, läuft er über den ausgesuchten Pod; wie, steht in
//! `supervisor::outside`.

mod supervisor;

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;
use tokio::{
    sync::{broadcast, watch},
    task::JoinHandle,
};

use crate::{
    events::Event,
    kube,
    oc::{now_ms, Oc},
    profiles::{Forward, Profile},
};
use supervisor::Supervisor;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FwState {
    Stopped,
    Starting,
    Active,
    /// Abgebrochen, wird gerade neu aufgebaut.
    Reconnecting,
    /// Der lokale Port gehört einem anderen Programm; wird regelmäßig neu versucht.
    PortBusy,
    /// Aufgegeben, weil Wiederholen nichts ändert (z. B. Anmeldung abgelaufen).
    Failed,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ForwardStatus {
    #[serde(flatten)]
    pub key: Key,
    pub state: FwState,
    /// Letzte Meldung von `oc` oder der Grund für den Zustand.
    pub detail: Option<String>,
    /// Der Pod, auf den gerade weitergeleitet wird.
    pub pod: Option<String>,
    pub since_ms: u64,
    /// Wie oft der Forward neu aufgebaut wurde, nachdem er stand oder sein Pod beendet wurde.
    pub restarts: u32,
}

impl ForwardStatus {
    fn new(key: Key, state: FwState) -> Self {
        Self { key, state, detail: None, pod: None, since_ms: now_ms(), restarts: 0 }
    }
}

/// Wem ein Forward gehört.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Owner {
    /// Ein Profil, mit seiner Kennung.
    Profile(String),
    /// Eine Debug-Sitzung (`debug`).
    Debug,
    /// Ein lokaler Start (`localrun`).
    Local,
}

impl Owner {
    /// Die Kennung des Profils, falls der Forward zu einem gehört.
    pub fn profile(&self) -> Option<&str> {
        match self {
            Owner::Profile(id) => Some(id),
            Owner::Debug | Owner::Local => None,
        }
    }
}

/// Als `profile_id`: Daran erkennen Oberfläche und `ocdeck local` die Forwards außerhalb der Profile.
impl Serialize for Owner {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(match self {
            Owner::Profile(id) => id,
            Owner::Debug => "debug",
            Owner::Local => "local",
        })
    }
}

/// Eindeutig, weil ocdeck Profilen hexadezimale Kennungen gibt (`profiles::new_id`).
impl<'de> Deserialize<'de> for Owner {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let id = String::deserialize(deserializer)?;
        Ok(match id.as_str() {
            "debug" => Owner::Debug,
            "local" => Owner::Local,
            _ => Owner::Profile(id),
        })
    }
}

/// Ein Forward: sein Besitzer und die Kennung, unter der der Besitzer ihn führt.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Key {
    #[serde(rename = "profile_id")]
    pub owner: Owner,
    #[serde(rename = "forward_id")]
    pub forward: String,
}

impl Key {
    pub fn new(owner: Owner, forward: impl Into<String>) -> Self {
        Self { owner, forward: forward.into() }
    }

    /// Ein Forward eines Profils.
    pub fn of(profile: &Profile, forward: &Forward) -> Self {
        Self::new(Owner::Profile(profile.id.clone()), &forward.id)
    }
}

struct Running {
    stop: watch::Sender<bool>,
    task: JoinHandle<()>,
}

#[derive(Clone)]
struct Shared {
    oc: Arc<Oc>,
    events: broadcast::Sender<Event>,
    states: States,
}

impl Shared {
    /// Trägt den Zustand eines Forwards ein und meldet ihn der Oberfläche. Solange sich der Zustand
    /// nicht ändert, bleibt `since_ms`.
    fn publish(&self, mut status: ForwardStatus) {
        let mut map = self.states.0.lock().unwrap();
        if let Some(old) = map.get(&status.key).filter(|old| old.state == status.state) {
            status.since_ms = old.since_ms;
        }
        map.insert(status.key.clone(), status.clone());
        drop(map);
        let _ = self.events.send(Event::Forward(status));
    }
}

/// Ein Forward, wie ihn sein Aufpasser aufbaut.
pub struct Spec {
    pub key: Key,
    pub context: String,
    pub namespace: String,
    /// Wie `oc port-forward` es nimmt: `svc/name`, `deployment/name`, `pod/name` ...
    pub target: String,
    pub remote_port: u16,
    pub local_port: u16,
    /// Adresse außerhalb; dann ist `target` der Pod, über den es läuft.
    pub host: Option<String>,
    /// Welche Pods in Frage kommen; der jüngste davon wird genommen. Meist `kube::is_ready`.
    pub choose: fn(&Value) -> bool,
    /// Bis zuletzt beim Pod bleiben, auch wenn er schon beendet wird: Solange ihn noch Anfragen
    /// erreichen, braucht er den Forward (der Tunnel zum Weiterleiter).
    pub drain: bool,
}

#[derive(Clone)]
pub struct ForwardManager {
    shared: Shared,
    running: Arc<Mutex<HashMap<Key, Running>>>,
}

/// Liest die Zustände der Forwards, auch aus einer eigenen Aufgabe heraus.
#[derive(Clone, Default)]
pub struct States(Arc<Mutex<HashMap<Key, ForwardStatus>>>);

impl States {
    /// Steht der Forward gerade?
    pub fn active(&self, key: &Key) -> bool {
        self.0.lock().unwrap().get(key).is_some_and(|s| s.state == FwState::Active)
    }

    /// Für Tests: Zustände ohne Manager, `active` steht.
    #[cfg(test)]
    pub fn with_active(key: &Key) -> Self {
        let status = ForwardStatus::new(key.clone(), FwState::Active);
        Self(Arc::new(Mutex::new(HashMap::from([(key.clone(), status)]))))
    }
}

impl ForwardManager {
    pub fn new(oc: Arc<Oc>, events: broadcast::Sender<Event>) -> Self {
        Self { shared: Shared { oc, events, states: States::default() }, running: Arc::new(Mutex::default()) }
    }

    pub fn statuses(&self) -> Vec<ForwardStatus> {
        self.shared.states.0.lock().unwrap().values().cloned().collect()
    }

    pub fn status(&self, key: &Key) -> Option<ForwardStatus> {
        self.shared.states.0.lock().unwrap().get(key).cloned()
    }

    pub fn states(&self) -> States {
        self.shared.states.clone()
    }

    /// Läuft für dieses Profil gerade mindestens ein Aufpasser?
    pub fn is_profile_running(&self, profile_id: &str) -> bool {
        self.running.lock().unwrap().iter().any(|(k, r)| k.owner.profile() == Some(profile_id) && !r.task.is_finished())
    }

    /// Alle eingeschalteten Forwards.
    pub fn switched_on(&self) -> Vec<Key> {
        let mut keys: Vec<Key> =
            self.running.lock().unwrap().iter().filter(|(_, r)| !r.task.is_finished()).map(|(k, _)| k.clone()).collect();
        keys.sort();
        keys
    }

    pub fn start_profile(&self, profile: &Profile) {
        for forward in &profile.forwards {
            self.start(profile, forward);
        }
    }

    pub fn start(&self, profile: &Profile, forward: &Forward) {
        self.launch(Spec {
            key: Key::of(profile, forward),
            context: profile.context.clone(),
            namespace: profile.namespace.clone(),
            target: forward.target.clone(),
            remote_port: forward.remote_port,
            local_port: forward.local_port,
            host: (!forward.host.is_empty()).then(|| forward.host.clone()),
            choose: kube::is_ready,
            drain: false,
        });
    }

    /// Startet einen Forward, falls er nicht schon läuft.
    pub fn launch(&self, spec: Spec) {
        let mut running = self.running.lock().unwrap();
        if running.get(&spec.key).is_some_and(|r| !r.task.is_finished()) {
            return;
        }
        let key = spec.key.clone();
        let (stop, stop_rx) = watch::channel(false);
        let task = tokio::spawn(Supervisor::new(self.shared.clone(), spec, stop_rx).run());
        running.insert(key, Running { stop, task });
    }

    /// Stoppt einen einzelnen Forward; die übrigen des Profils laufen weiter. Einer aus einem Profil
    /// bleibt als „gestoppt“ stehen, einer außerhalb der Profile verschwindet.
    pub async fn stop(&self, key: &Key) {
        let stopped: Vec<(Key, Running)> = self.running.lock().unwrap().remove(key).map(|r| (key.clone(), r)).into_iter().collect();
        self.finish(stopped).await;
    }

    pub async fn stop_profile(&self, profile_id: &str) {
        let stopped: Vec<(Key, Running)> = {
            let mut running = self.running.lock().unwrap();
            let keys: Vec<Key> = running.keys().filter(|k| k.owner.profile() == Some(profile_id)).cloned().collect();
            keys.into_iter().filter_map(|k| running.remove(&k).map(|r| (k, r))).collect()
        };
        self.finish(stopped).await;
    }

    pub async fn stop_all(&self) {
        let stopped: Vec<(Key, Running)> = self.running.lock().unwrap().drain().collect();
        self.finish(stopped).await;
    }

    async fn finish(&self, stopped: Vec<(Key, Running)>) {
        for (_, r) in &stopped {
            let _ = r.stop.send(true);
        }
        for (key, r) in stopped {
            let _ = r.task.await;
            // Läuft der Forward inzwischen wieder, gehört der Zustand dem neuen Lauf. Unter der
            // Sperre, damit kein Start zwischen Prüfen und Setzen fällt.
            let running = self.running.lock().unwrap();
            if !running.contains_key(&key) {
                self.shared.publish(ForwardStatus::new(key.clone(), FwState::Stopped));
                if key.owner.profile().is_none() {
                    self.shared.states.0.lock().unwrap().remove(&key);
                }
            }
        }
    }

    /// Vergisst die Zustände eines gelöschten Profils.
    pub fn forget_profile(&self, profile_id: &str) {
        self.shared.states.0.lock().unwrap().retain(|k, _| k.owner.profile() != Some(profile_id));
    }

    /// Übernimmt ein geändertes Profil: Liefen seine Forwards, baut ocdeck sie mit den neuen
    /// Einstellungen neu auf. Die alten Zustände fallen auch sonst weg, damit Forwards, die aus dem
    /// Profil gelöscht wurden, nicht als „gestoppt“ stehen bleiben.
    pub async fn reload_profile(&self, profile: &Profile) {
        let was_running = self.is_profile_running(&profile.id);
        if was_running {
            self.stop_profile(&profile.id).await;
        }
        self.forget_profile(&profile.id);
        if was_running {
            self.start_profile(profile);
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[tokio::test]
    async fn a_forward_started_again_while_it_stops_keeps_its_new_state() {
        let (events, _) = broadcast::channel(16);
        let manager = ForwardManager::new(Arc::new(Oc::new("oc".into(), events.clone())), events);
        let key = Key::new(Owner::Profile("profil".into()), "forward");
        let (release, released) = tokio::sync::oneshot::channel::<()>();
        let old = Running { stop: watch::channel(false).0, task: tokio::spawn(async { _ = released.await }) };
        let stopping = manager.finish(vec![(key.clone(), old)]);
        // Neu gestartet, während der alte Lauf noch endet.
        let restart = async {
            let new = Running { stop: watch::channel(false).0, task: tokio::spawn(std::future::pending()) };
            manager.running.lock().unwrap().insert(key.clone(), new);
            manager.shared.publish(ForwardStatus::new(key.clone(), FwState::Starting));
            release.send(()).unwrap();
        };
        tokio::join!(stopping, restart);
        assert_eq!(manager.statuses()[0].state, FwState::Starting);
    }

    #[tokio::test]
    async fn a_forward_outside_the_profiles_is_gone_once_stopped() {
        let (events, _) = broadcast::channel(16);
        let manager = ForwardManager::new(Arc::new(Oc::new("oc".into(), events.clone())), events);
        let profile = Key::new(Owner::Profile("a1b2c3d4e5f6".into()), "f1");
        let local = Key::new(Owner::Local, "ctx|ns|service/db:5432");
        for key in [&profile, &local] {
            let ended = Running { stop: watch::channel(false).0, task: tokio::spawn(async {}) };
            manager.running.lock().unwrap().insert(key.clone(), ended);
            manager.stop(key).await;
        }
        let states = manager.statuses();
        assert_eq!(states.len(), 1);
        assert_eq!(states[0].state, FwState::Stopped);
        let shown = serde_json::to_value(&states[0]).unwrap();
        assert_eq!((&shown["profile_id"], &shown["forward_id"]), (&json!("a1b2c3d4e5f6"), &json!("f1")));
        assert_eq!(serde_json::to_value(ForwardStatus::new(local, FwState::Active)).unwrap()["profile_id"], "local");
    }
}
