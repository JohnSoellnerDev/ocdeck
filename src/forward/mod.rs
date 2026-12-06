//! Überwacht `oc port-forward`-Prozesse.
//!
//! Jeder Forward bekommt einen eigenen Aufpasser. Der sucht hinter dem Ziel (Service,
//! Deployment ...) einen bereiten Pod, leitet auf genau diesen weiter und beobachtet ihn.
//! Wird der Pod beendet, baut der Aufpasser den Forward sofort zu einem anderen Pod neu auf,
//! statt erst beim nächsten fehlgeschlagenen Zugriff. Ist der lokale Port belegt, wartet er,
//! bis er frei wird.
//!
//! Zeigt ein Forward auf eine Adresse außerhalb, läuft er über den ausgesuchten Pod; wie, steht in `outside`.

mod outside;

use std::{
    collections::HashMap,
    future::Future,
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::Command,
    sync::{broadcast, watch, Notify},
    task::JoinHandle,
};

use crate::{
    events::Event,
    kube::{self, ForwardTarget, PodContainer},
    oc::{classify, now_ms, tidy_line, Oc},
    ports,
    profiles::{Forward, Profile},
    Error, ErrorKind,
};
use outside::PodListener;

const MAX_BACKOFF: Duration = Duration::from_secs(15);
const PORT_BUSY_RETRY: Duration = Duration::from_secs(3);
/// Wartet ein Forward nur darauf, dass ein Pod bereit wird, lohnt häufiges Nachsehen.
const NO_POD_RETRY: Duration = Duration::from_secs(1);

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

/// Wohin der nächste `oc port-forward` zeigt.
enum Plan {
    /// Auf einen ausgesuchten Pod, der dann beobachtet wird.
    Pod { pod: PodContainer, port: u16 },
    /// Auf das Ziel selbst, wie angegeben; `oc` sucht den Pod dann selbst aus.
    AsGiven,
    /// Hinter dem Ziel ist gerade kein Pod bereit.
    NoPod,
}

pub struct ForwardManager {
    shared: Shared,
    running: Mutex<HashMap<Key, Running>>,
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
        Self { shared: Shared { oc, events, states: States::default() }, running: Mutex::default() }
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

/// Kehrt zurück, sobald gestoppt wurde.
async fn stopped(stop: &mut watch::Receiver<bool>) {
    while !*stop.borrow() {
        if stop.changed().await.is_err() {
            return;
        }
    }
}

fn backoff(attempt: u32) -> Duration {
    Duration::from_secs(1u64 << attempt.saturating_sub(1).min(4)).min(MAX_BACKOFF)
}

/// Fehler, bei denen ein neuer Versuch nichts ändert, solange der Nutzer nicht eingreift.
fn is_hopeless(kind: ErrorKind) -> bool {
    matches!(kind, ErrorKind::Unauthorized | ErrorKind::Forbidden | ErrorKind::NotInstalled)
}

/// Sucht den Pod aus, auf den weitergeleitet wird.
async fn plan(oc: &Oc, spec: &Spec) -> Result<Plan, Error> {
    let Some(target) = ForwardTarget::parse(&spec.target) else { return Ok(Plan::AsGiven) };
    let pod_named = |name: &str| PodContainer::new(&spec.context, &spec.namespace, name, None);
    if let ForwardTarget::Pod(name) = target {
        return Ok(Plan::Pod { pod: pod_named(name)?, port: spec.remote_port });
    }
    let object = kube::get_json(oc, &spec.context, &spec.namespace, &[&spec.target]).await?;
    // Ohne Selector kann nur `oc` selbst sagen, wohin es geht, oder warum nicht.
    if kube::selector(&object).is_empty() {
        return Ok(Plan::AsGiven);
    }
    // Ein Service gibt seinen Port an einen Port der Pods weiter. Geht es über den Pod nach außen,
    // dient er nur dazu, einen seiner Pods zu finden.
    let service_port = if matches!(target, ForwardTarget::Service(_)) && spec.host.is_none() {
        let Some(port) = kube::target_port(&object, spec.remote_port) else { return Ok(Plan::AsGiven) };
        Some(port)
    } else {
        None
    };
    let pods = kube::pods_of(oc, &spec.context, &spec.namespace, &object).await?;
    let Some(pod) = kube::candidates(pods, spec.choose).into_iter().next() else { return Ok(Plan::NoPod) };
    let Some(name) = kube::str_at(&pod, "/metadata/name") else { return Ok(Plan::AsGiven) };
    let port = match service_port {
        None => spec.remote_port,
        Some(target) => match target.resolve(kube::pod_ports(&pod)) {
            Some(port) => port,
            // Den benannten Port kann nur `oc` selbst auflösen.
            None => return Ok(Plan::AsGiven),
        },
    };
    Ok(Plan::Pod { pod: pod_named(name)?, port })
}

/// Der Beobachter eines Pods; er schreibt je Änderung eine Zeile "TYP|Löschzeitpunkt|Phase".
fn watch_args(pod: &PodContainer) -> Vec<String> {
    let template = r#"jsonpath={.type}|{.object.metadata.deletionTimestamp}|{.object.status.phase}{"\n"}"#;
    Oc::in_namespace(pod.context(), pod.namespace(), &["get", "pod", pod.pod()], &["--watch", "--output-watch-events", "-o", template])
}

/// Eine Zeile des Beobachters (siehe `watch_args`). Mit `drain` zählt erst das Ende, nicht schon
/// der Beginn des Beendens.
fn pod_is_gone(line: &str, drain: bool) -> bool {
    let mut parts = line.trim().split('|');
    let kind = parts.next().unwrap_or_default();
    let deletion = parts.next().unwrap_or_default();
    let phase = parts.next().unwrap_or_default();
    kind == "DELETED" || (!drain && !deletion.is_empty()) || phase == "Failed" || phase == "Succeeded"
}

/// Lässt den Beobachter `args` laufen und meldet über `gone`, sobald er den Pod beendet sieht.
async fn watch_pod(oc: Arc<Oc>, args: Vec<String>, drain: bool, gone: Arc<Notify>) {
    let mut silent_runs = 0;
    loop {
        let quiet = |cmd: &mut Command| {
            cmd.stderr(Stdio::null());
        };
        let Ok((mut child, mut entry)) = oc.start(&args, quiet) else { return };
        let mut lines = BufReader::new(child.stdout.take().expect("stdout ist umgeleitet")).lines();
        let mut saw_output = false;
        while let Ok(Some(line)) = lines.next_line().await {
            saw_output = true;
            if pod_is_gone(&line, drain) {
                let _ = child.kill().await;
                gone.notify_one();
                return;
            }
        }
        let code = child.wait().await.ok().and_then(|s| s.code());
        entry.finish(code, None);
        // Der Cluster beendet Beobachtungen von Zeit zu Zeit; dann neu aufsetzen.
        // Kommt dagegen gar nichts, fehlt wohl das Recht dazu, und der Forward läuft ohne Beobachter weiter.
        if !saw_output {
            silent_runs += 1;
            if silent_runs >= 3 {
                return;
            }
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

/// Wie ein Versuch endete.
enum Ended {
    Stopped,
    /// Der beobachtete Pod wurde beendet.
    PodGone,
    /// Hinter dem Ziel war kein Pod bereit.
    NoPod,
    /// Aufgeben: Wiederholen ändert nichts, solange der Nutzer nicht eingreift.
    Hopeless(String),
    /// Nach einer Pause neu versuchen.
    Broken(String),
}

impl From<Error> for Ended {
    fn from(e: Error) -> Self {
        if is_hopeless(e.kind) {
            Ended::Hopeless(e.message)
        } else {
            Ended::Broken(e.message)
        }
    }
}

/// Was einen Versuch von außen beendet: Der Forward wird gestoppt, oder sein Pod wird beendet.
struct Halt {
    stop: watch::Receiver<bool>,
    /// Löst `watch_pod` aus. Jeder Versuch bekommt ein neues, damit ein Signal aus einem früheren
    /// nicht nachwirkt.
    gone: Arc<Notify>,
}

impl Halt {
    /// Kehrt zurück, sobald der Versuch von außen endet.
    async fn interrupted(&mut self) -> Ended {
        tokio::select! {
            _ = stopped(&mut self.stop) => Ended::Stopped,
            _ = self.gone.notified() => Ended::PodGone,
        }
    }

    /// Wartet auf `work`, außer der Versuch endet vorher von außen.
    async fn interruptible<T>(&mut self, work: impl Future<Output = T>) -> Result<T, Ended> {
        tokio::select! {
            out = work => Ok(out),
            ended = self.interrupted() => Err(ended),
        }
    }

    /// Wartet `delay` ab. Liefert `true`, wenn währenddessen gestoppt wurde.
    async fn stopped_during(&mut self, delay: Duration) -> bool {
        tokio::select! {
            _ = tokio::time::sleep(delay) => *self.stop.borrow(),
            _ = stopped(&mut self.stop) => true,
        }
    }
}

/// Der Aufpasser eines Forwards. Er baut ihn in Versuchen auf: Jeder sucht einen Pod aus, leitet auf
/// ihn weiter und hält den Forward, bis etwas ihn beendet.
struct Supervisor {
    shared: Shared,
    spec: Spec,
    halt: Halt,
    /// Fehlschläge in Folge, seit der Forward zuletzt stand; danach richtet sich die Pause.
    attempt: u32,
    restarts: u32,
    /// Der Pod des laufenden Versuchs.
    pod: Option<PodContainer>,
    /// Stand der Forward im laufenden Versuch?
    stood: bool,
}

impl Supervisor {
    fn new(shared: Shared, spec: Spec, stop: watch::Receiver<bool>) -> Self {
        let halt = Halt { stop, gone: Arc::default() };
        Self { shared, spec, halt, attempt: 0, restarts: 0, pod: None, stood: false }
    }

    async fn run(mut self) {
        // Warum der Forward (neu) aufgebaut wird; steht dabei als Meldung da.
        let mut reason: Option<String> = None;
        loop {
            if *self.halt.stop.borrow() {
                return;
            }
            if let Some(detail) = ports::in_use(self.spec.local_port).await {
                self.report(FwState::PortBusy, Some(detail));
                if self.halt.stopped_during(PORT_BUSY_RETRY).await {
                    return;
                }
                continue;
            }
            let state = if self.restarts == 0 && self.attempt == 0 { FwState::Starting } else { FwState::Reconnecting };
            self.report(state, reason.clone());
            let ended = self.try_once().await;
            let pod = self.pod.take();
            let delay = match ended {
                Ended::Stopped => return,
                Ended::Hopeless(message) => {
                    self.report(FwState::Failed, Some(message));
                    return;
                }
                Ended::PodGone => {
                    // Kein Zurückhalten: Der Wechsel auf einen anderen Pod soll sofort geschehen.
                    self.attempt = 0;
                    self.restarts += 1;
                    reason = Some(format!("Pod {} wurde beendet", pod.as_ref().map_or("", PodContainer::pod)));
                    continue;
                }
                Ended::NoPod => {
                    self.attempt += 1;
                    reason = Some(format!("Hinter {} ist gerade kein Pod bereit", self.spec.target));
                    NO_POD_RETRY
                }
                Ended::Broken(message) => {
                    self.attempt += 1;
                    if self.stood {
                        self.restarts += 1;
                    }
                    reason = Some(message);
                    backoff(self.attempt)
                }
            };
            self.report(FwState::Reconnecting, reason.clone());
            if self.halt.stopped_during(delay).await {
                return;
            }
        }
    }

    /// Ein Versuch: Pod aussuchen, auf ihn weiterleiten und den Forward halten, bis er endet.
    async fn try_once(&mut self) -> Ended {
        self.stood = false;
        self.halt.gone = Arc::default();
        let planned = tokio::select! {
            planned = plan(&self.shared.oc, &self.spec) => planned,
            _ = stopped(&mut self.halt.stop) => return Ended::Stopped,
        };
        let (target, remote) = match planned {
            Ok(Plan::Pod { pod, port }) => {
                let target = pod.target();
                self.pod = Some(pod);
                (target, port)
            }
            Ok(Plan::AsGiven) => (self.spec.target.clone(), self.spec.remote_port),
            Ok(Plan::NoPod) => return Ended::NoPod,
            Err(e) => return e.into(),
        };
        let watcher = self.pod.as_ref().map(|pod| self.watch(pod));
        let ended = match self.spec.host.clone() {
            None => self.port_forward(&target, remote, None).await,
            Some(host) => self.via_pod(&host).await,
        };
        if let Some(w) = watcher {
            w.abort();
        }
        ended
    }

    /// Beobachtet `pod` im Hintergrund und meldet über `halt.gone`, sobald er beendet wird (mit
    /// `drain`: sobald er weg ist).
    fn watch(&self, pod: &PodContainer) -> JoinHandle<()> {
        let args = watch_args(pod);
        tokio::spawn(watch_pod(self.shared.oc.clone(), args, self.spec.drain, self.halt.gone.clone()))
    }

    /// Meldet den Zustand, mit dem Pod des laufenden Versuchs.
    fn report(&self, state: FwState, detail: Option<String>) {
        let pod = self.pod.as_ref().map(|p| p.pod().to_string());
        let status = ForwardStatus { detail, pod, restarts: self.restarts, ..ForwardStatus::new(self.spec.key.clone(), state) };
        self.shared.publish(status);
    }

    /// Der Forward steht. `detail` ist ein Problem, mit dem er weiterläuft.
    fn active(&mut self, detail: Option<String>) {
        self.attempt = 0;
        self.stood = true;
        self.report(FwState::Active, detail);
    }

    /// Lässt `oc port-forward` laufen, bis es endet oder der Versuch von außen endet.
    /// Mit `listener` läuft der Forward auf ein `socat` im Pod; dessen Ende beendet auch den Forward.
    async fn port_forward(&mut self, target: &str, remote: u16, mut listener: Option<&mut PodListener>) -> Ended {
        let ports = format!("{}:{remote}", self.spec.local_port);
        let args = Oc::in_namespace(&self.spec.context, &self.spec.namespace, &["port-forward"], &[target, &ports]);
        let (mut child, mut entry) = match self.shared.oc.start(&args, |_| {}) {
            Ok(started) => started,
            Err(e) => return Ended::Hopeless(e.message),
        };
        let mut out = BufReader::new(child.stdout.take().expect("stdout ist umgeleitet")).lines();
        let mut err = BufReader::new(child.stderr.take().expect("stderr ist umgeleitet")).lines();
        let (mut out_open, mut err_open) = (true, true);
        let mut last_error: Option<String> = None;
        let exit = loop {
            tokio::select! {
                ended = self.halt.interrupted() => break Err(ended),
                line = out.next_line(), if out_open => match line {
                    Ok(Some(l)) => {
                        if !self.stood && l.starts_with("Forwarding from") {
                            self.active(None);
                        }
                    }
                    _ => out_open = false,
                },
                line = err.next_line(), if err_open => match line {
                    Ok(Some(l)) if !l.trim().is_empty() => {
                        let message = tidy_line(&l);
                        if self.stood {
                            // Der Prozess läuft weiter, aber oc meldet ein Problem (z. B. Zielport im Pod geschlossen).
                            self.active(Some(message.clone()));
                        }
                        last_error = Some(message);
                    }
                    Ok(Some(_)) => {}
                    _ => err_open = false,
                },
                problem = outside::listener_problem(&mut listener) => match problem {
                    Some(problem) => {
                        if self.stood {
                            self.active(Some(problem));
                        }
                    }
                    None => break Err(Ended::Broken("socat im Pod wurde beendet".to_string())),
                },
                status = child.wait() => break Ok(status.ok().and_then(|s| s.code())),
            }
        };
        let code = match exit {
            Ok(code) => code,
            Err(ended) => {
                let _ = child.kill().await;
                return ended;
            }
        };
        // Die eigentliche Fehlermeldung kommt oft erst unmittelbar vor dem Ende.
        while let Ok(Some(l)) = err.next_line().await {
            if !l.trim().is_empty() {
                last_error = Some(tidy_line(&l));
            }
        }
        let message = last_error.unwrap_or_else(|| "oc port-forward wurde beendet".to_string());
        entry.fail(code, Error::new(classify(&message), message)).into()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn backoff_grows_and_is_capped() {
        let secs: Vec<u64> = (1..=7).map(|a| backoff(a).as_secs()).collect();
        assert_eq!(secs, vec![1, 2, 4, 8, 15, 15, 15]);
    }

    #[test]
    fn expired_logins_are_not_retried() {
        assert!(is_hopeless(classify("error: You must be logged in to the server (Unauthorized)")));
        assert!(!is_hopeless(classify("error: lost connection to pod")));
        assert!(!is_hopeless(classify("Error from server (NotFound): services \"x\" not found")));
    }

    #[test]
    fn the_watcher_recognises_a_pod_that_is_going_away() {
        assert!(!pod_is_gone("ADDED||Running", false));
        assert!(!pod_is_gone("MODIFIED||Running\n", false));
        assert!(pod_is_gone("MODIFIED|2026-11-13T11:41:29Z|Running", false));
        assert!(pod_is_gone("DELETED|2026-11-13T11:41:29Z|Failed", false));
        assert!(pod_is_gone("MODIFIED||Failed", false));
        assert!(pod_is_gone("MODIFIED||Succeeded", false));
        // Bis zuletzt: Ein Pod, der beendet wird, bekommt noch Anfragen.
        assert!(!pod_is_gone("MODIFIED|2026-11-13T11:41:29Z|Running", true));
        assert!(pod_is_gone("DELETED|2026-11-13T11:41:29Z|Running", true));
    }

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
