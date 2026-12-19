//! Watches `oc port-forward` processes.
//!
//! Every forward gets its own supervisor (`supervisor`). It looks for a ready pod behind the target
//! (Service, Deployment ...), forwards to exactly that pod and watches it. When the pod ends, the
//! supervisor rebuilds the forward to another pod right away, instead of waiting for the next failed
//! access. If the local port is in use, it waits until the port is free.
//!
//! A forward that points to an external address goes through the chosen pod. How is described in
//! `supervisor::outside`.

pub(crate) mod supervisor;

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
    /// Broke off, is being rebuilt right now.
    Reconnecting,
    /// The local port belongs to another program. Retried at regular intervals.
    PortBusy,
    /// Given up, because trying again changes nothing (for example login expired).
    Failed,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ForwardStatus {
    #[serde(flatten)]
    pub key: Key,
    pub state: FwState,
    /// Last message from `oc` or the reason for the state.
    pub detail: Option<String>,
    /// The pod being forwarded to right now.
    pub pod: Option<String>,
    pub since_ms: u64,
    /// How often the forward was rebuilt after it was up or its pod ended.
    pub restarts: u32,
}

impl ForwardStatus {
    fn new(key: Key, state: FwState) -> Self {
        Self { key, state, detail: None, pod: None, since_ms: now_ms(), restarts: 0 }
    }
}

/// Who owns a forward.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Owner {
    /// A profile, with its ID.
    Profile(String),
    /// A debug session (`debug`).
    Debug,
    /// A local run (`localrun`).
    Local,
}

impl Owner {
    /// The profile's ID, if the forward belongs to one.
    pub fn profile(&self) -> Option<&str> {
        match self {
            Owner::Profile(id) => Some(id),
            Owner::Debug | Owner::Local => None,
        }
    }
}

/// As `profile_id`. The UI and `ocdeck local` use it to tell the forwards outside the profiles.
impl Serialize for Owner {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(match self {
            Owner::Profile(id) => id,
            Owner::Debug => "debug",
            Owner::Local => "local",
        })
    }
}

/// Unambiguous, because ocdeck gives profiles hexadecimal IDs (`profiles::new_id`).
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

/// A forward. Its owner and the ID the owner keeps it under.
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

    /// A forward of a profile.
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
    /// Records the state of a forward and reports it to the UI. As long as the state doesn't change,
    /// `since_ms` stays.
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

/// A forward as its supervisor builds it.
pub struct Spec {
    pub key: Key,
    pub context: String,
    pub namespace: String,
    /// As `oc port-forward` takes it, like `svc/name`, `deployment/name`, `pod/name` ...
    pub target: String,
    pub remote_port: u16,
    pub local_port: u16,
    /// External address. Then `target` is the pod the connection goes through.
    pub host: Option<String>,
    /// Which pods qualify. The newest of them is taken. Mostly `kube::is_ready`.
    pub choose: fn(&Value) -> bool,
    /// Stay with the pod to the end, even while it is being terminated. As long as requests still
    /// reach it, it needs the forward (the tunnel to the relay).
    pub drain: bool,
}

#[derive(Clone)]
pub struct ForwardManager {
    shared: Shared,
    running: Arc<Mutex<HashMap<Key, Running>>>,
}

/// Reads the states of the forwards, also from a task of its own.
#[derive(Clone, Default)]
pub struct States(Arc<Mutex<HashMap<Key, ForwardStatus>>>);

impl States {
    /// Is the forward up right now?
    pub fn active(&self, key: &Key) -> bool {
        self.0.lock().unwrap().get(key).is_some_and(|s| s.state == FwState::Active)
    }

    /// For tests. States without a manager, with `active` up.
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

    /// Is at least one supervisor running for this profile right now?
    pub fn is_profile_running(&self, profile_id: &str) -> bool {
        self.running.lock().unwrap().iter().any(|(k, r)| k.owner.profile() == Some(profile_id) && !r.task.is_finished())
    }

    /// All forwards that are on.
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

    /// Starts a forward if it isn't running already.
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

    /// Stops a single forward. The others of the profile keep running. One from a profile stays as
    /// “stopped”, one outside the profiles goes away.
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
            // If the forward runs again by now, the state belongs to the new run. Under the lock,
            // so no start falls between checking and setting.
            let running = self.running.lock().unwrap();
            if !running.contains_key(&key) {
                self.shared.publish(ForwardStatus::new(key.clone(), FwState::Stopped));
                if key.owner.profile().is_none() {
                    self.shared.states.0.lock().unwrap().remove(&key);
                }
            }
        }
    }

    /// Forgets the states of a deleted profile.
    pub fn forget_profile(&self, profile_id: &str) {
        self.shared.states.0.lock().unwrap().retain(|k, _| k.owner.profile() != Some(profile_id));
    }

    /// Takes over a changed profile. If its forwards were running, ocdeck rebuilds them with the new
    /// settings. The old states are dropped in any case, so forwards that were deleted from the
    /// profile don't stay as “stopped”.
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
        let key = Key::new(Owner::Profile("profile".into()), "forward");
        let (release, released) = tokio::sync::oneshot::channel::<()>();
        let old = Running { stop: watch::channel(false).0, task: tokio::spawn(async { _ = released.await }) };
        let stopping = manager.finish(vec![(key.clone(), old)]);
        // Started again while the old run is still ending.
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
