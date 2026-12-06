//! Überwacht `oc port-forward`-Prozesse.
//!
//! Jeder Forward bekommt einen eigenen Aufpasser. Der sucht hinter dem Ziel (Service,
//! Deployment ...) einen bereiten Pod, leitet auf genau diesen weiter und beobachtet ihn.
//! Wird der Pod beendet, baut der Aufpasser den Forward sofort zu einem anderen Pod neu auf,
//! statt erst beim nächsten fehlgeschlagenen Zugriff. Ist der lokale Port belegt, wartet er,
//! bis er frei wird.
//!
//! Zeigt ein Forward auf eine Adresse außerhalb, läuft er über den ausgesuchten Pod; wie, steht in `relay`.

use std::{
    collections::HashMap,
    future::Future,
    net::TcpListener,
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};

use serde::Serialize;
use serde_json::Value;
use tokio::{
    io::{AsyncBufReadExt, BufReader, Lines},
    process::{Child, ChildStderr, ChildStdin, ChildStdout, Command},
    sync::{broadcast, mpsc, watch, Notify},
    task::JoinHandle,
};

use crate::{
    events::Event,
    kube::{self, PodContainer},
    oc::{classify, now_ms, tidy_line, tidy_stderr, with_stdin, LogEntry, Oc},
    profiles::{valid_host, Forward, Profile},
    relay::{self, Pipe, Tool},
    Error, ErrorKind,
};

const MAX_BACKOFF: Duration = Duration::from_secs(15);
const PORT_BUSY_RETRY: Duration = Duration::from_secs(3);
/// Wartet ein Forward nur darauf, dass ein Pod bereit wird, lohnt häufiges Nachsehen.
const NO_POD_RETRY: Duration = Duration::from_secs(1);
/// Werkzeug im Pod suchen und die Adresse einmal ansprechen; der Verbindungsversuch selbst ist kürzer begrenzt.
const PROBE_TIMEOUT: Duration = Duration::from_secs(12);
/// So lange darf `socat` im Pod brauchen, bis es lauscht.
const LISTENER_START: Duration = Duration::from_secs(8);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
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

#[derive(Clone, Debug, Serialize)]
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
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(match self {
            Owner::Profile(id) => id,
            Owner::Debug => "debug",
            Owner::Local => "local",
        })
    }
}

/// Ein Forward: sein Besitzer und die Kennung, unter der der Besitzer ihn führt.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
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
    Pod { pod: String, port: u16 },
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
            key: Key::new(Owner::Profile(profile.id.clone()), &forward.id),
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

    /// Stoppt einen einzelnen Forward; die übrigen des Profils laufen weiter.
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
                // Einer aus einem Profil zeigt danach „gestoppt“, einer außerhalb verschwindet ganz.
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
    let Some((kind, name)) = spec.target.split_once('/') else { return Ok(Plan::AsGiven) };
    if kind == "pod" {
        return Ok(Plan::Pod { pod: name.to_string(), port: spec.remote_port });
    }
    let target = kube::get_json(oc, &spec.context, &spec.namespace, &[&spec.target]).await?;
    // Ohne Selector kann nur `oc` selbst sagen, wohin es geht, oder warum nicht.
    if kube::selector(&target).is_empty() {
        return Ok(Plan::AsGiven);
    }
    // Ein Service gibt seinen Port an einen Port der Pods weiter. Geht es über den Pod nach außen,
    // dient er nur dazu, einen seiner Pods zu finden.
    let service_port = if matches!(kind, "svc" | "service") && spec.host.is_none() {
        let Some(port) = kube::target_port(&target, spec.remote_port) else { return Ok(Plan::AsGiven) };
        Some(port)
    } else {
        None
    };
    let pods = kube::pods_of(oc, &spec.context, &spec.namespace, &target).await?;
    let Some(pod) = kube::candidates(pods, spec.choose).into_iter().next() else { return Ok(Plan::NoPod) };
    let Some(name) = kube::text(&pod, "/metadata/name") else { return Ok(Plan::AsGiven) };
    let port = match service_port {
        None => spec.remote_port,
        Some(target) => match target.resolve(kube::pod_ports(&pod)) {
            Some(port) => port,
            // Den benannten Port kann nur `oc` selbst auflösen.
            None => return Ok(Plan::AsGiven),
        },
    };
    Ok(Plan::Pod { pod: name, port })
}

/// Eine Zeile des Beobachters (siehe `Supervisor::watch`): "TYP|Löschzeitpunkt|Phase". Mit `drain`
/// zählt erst das Ende, nicht schon der Beginn des Beendens.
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
    pod: Option<String>,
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
            if let Some(detail) = port_in_use(self.spec.local_port).await {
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
                    reason = Some(format!("Pod {} wurde beendet", pod.unwrap_or_default()));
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
                let target = format!("pod/{pod}");
                self.pod = Some(pod);
                (target, port)
            }
            Ok(Plan::AsGiven) => (self.spec.target.clone(), self.spec.remote_port),
            Ok(Plan::NoPod) => return Ended::NoPod,
            Err(e) => return e.into(),
        };
        let watcher = self.pod.as_deref().map(|pod| self.watch(pod));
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
    fn watch(&self, pod: &str) -> JoinHandle<()> {
        let template = r#"jsonpath={.type}|{.object.metadata.deletionTimestamp}|{.object.status.phase}{"\n"}"#;
        let flags = ["--watch", "--output-watch-events", "-o", template];
        let args = Oc::in_namespace(&self.spec.context, &self.spec.namespace, &["get", "pod", pod], &flags);
        tokio::spawn(watch_pod(self.shared.oc.clone(), args, self.spec.drain, self.halt.gone.clone()))
    }

    /// Meldet den Zustand, mit dem Pod des laufenden Versuchs.
    fn report(&self, state: FwState, detail: Option<String>) {
        let status = ForwardStatus { detail, pod: self.pod.clone(), restarts: self.restarts, ..ForwardStatus::new(self.spec.key.clone(), state) };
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
                line = listener_line(&mut listener) => match line {
                    // socat meldet, dass eine Verbindung zur Adresse nicht zustande kam.
                    Some(l) => {
                        if self.stood && !l.trim().is_empty() {
                            let host = self.spec.host.as_deref().unwrap_or_default();
                            self.active(Some(format!("{host}:{}: {}", self.spec.remote_port, relay::reason(&l))));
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
        entry.finish(code, Some(message.clone()));
        Error::new(classify(&message), message).into()
    }

    /// Forward auf eine Adresse außerhalb: prüft, womit der Pod sie erreicht, und wählt danach den Weg.
    async fn via_pod(&mut self, host: &str) -> Ended {
        // Die Adresse wird Teil eines Befehls im Pod. Geprüft ist sie beim Speichern; eine von Hand geänderte
        // Profildatei kommt daran aber vorbei.
        if !valid_host(host) {
            return Ended::Hopeless(format!("„{host}“ ist keine gültige Adresse"));
        }
        let Some(pod) = self.pod.clone() else {
            return Ended::Hopeless(format!("Für {} ließ sich kein Pod bestimmen, über den die Verbindung laufen kann", self.spec.target));
        };
        let in_pod = PodContainer { context: self.spec.context.clone(), namespace: self.spec.namespace.clone(), pod, container: None };
        let tool = match self.probe(&in_pod, host).await {
            Ok(tool) => tool,
            Err(ended) => return ended,
        };
        match tool {
            Tool::Socat => {
                let started = self.halt.interruptible(start_listener(&self.shared.oc, &in_pod, host, self.spec.remote_port)).await;
                let mut listener = match started {
                    Ok(Ok(listener)) => listener,
                    Ok(Err(e)) => return e.into(),
                    Err(ended) => return ended,
                };
                let ended = self.port_forward(&format!("pod/{}", in_pod.pod), listener.port, Some(&mut listener)).await;
                listener.stop().await;
                ended
            }
            Tool::Pipe(pipe) => self.stream(&in_pod, pipe, host).await,
        }
    }

    /// Fragt den Pod, womit er die Adresse erreicht, und ob sie von dort aus antwortet.
    async fn probe(&mut self, pod: &PodContainer, host: &str) -> Result<Tool, Ended> {
        let (name, address) = (&pod.pod, format!("{host}:{}", self.spec.remote_port));
        let args = pod.exec(&[], &["sh", "-c", &relay::probe_script(host, self.spec.remote_port)]);
        let output = match self.halt.interruptible(self.shared.oc.run_within(PROBE_TIMEOUT, &args)).await? {
            Ok(output) => output,
            Err(e) if !is_hopeless(e.kind) && is_missing_shell(&e.message) => {
                return Err(Ended::Hopeless(format!("In {name} gibt es keine Shell; über diesen Pod ist {address} nicht erreichbar")));
            }
            Err(e) => return Err(e.into()),
        };
        let Some(probe) = relay::parse_probe(&output) else {
            return Err(Ended::Hopeless(format!("In {name} fehlen socat, bash und nc; über diesen Pod ist {address} nicht erreichbar")));
        };
        match probe.reachable {
            Ok(()) => Ok(probe.tool),
            Err(why) => Err(Ended::Broken(format!("{address} ist von {name} aus nicht erreichbar: {why}"))),
        }
    }

    /// Ohne socat: ocdeck lauscht selbst und reicht jede Verbindung über ein eigenes `oc exec` in den Pod.
    async fn stream(&mut self, pod: &PodContainer, pipe: Pipe, host: &str) -> Ended {
        let (local, remote) = (self.spec.local_port, self.spec.remote_port);
        let mut listeners = match tokio::net::TcpListener::bind(("127.0.0.1", local)).await {
            Ok(l) => vec![l],
            Err(e) => return Ended::Broken(format!("Port {local} lässt sich nicht öffnen: {e}")),
        };
        // Wie `oc port-forward` auch auf ::1 lauschen, wo es das gibt.
        if let Ok(l) = tokio::net::TcpListener::bind(("::1", local)).await {
            listeners.push(l);
        }
        let args = pod.exec(&["-i"], &relay::stream_command(pipe, host, remote));
        let (problems_tx, mut problems) = mpsc::unbounded_channel();
        let serving = relay::serve(listeners, self.shared.oc.clone(), args, problems_tx);
        tokio::pin!(serving);
        self.active(None);
        loop {
            tokio::select! {
                ended = self.halt.interrupted() => return ended,
                message = &mut serving => return Ended::Broken(message),
                Some(problem) = problems.recv() => {
                    // Ist der Pod weg, ohne dass der Beobachter es gemeldet hat, wird neu ausgesucht.
                    if is_hopeless(problem.kind) || problem.kind == ErrorKind::NotFound {
                        return problem.into();
                    }
                    self.active(Some(format!("{host}:{remote}: {}", problem.message)));
                }
            }
        }
    }
}

/// `socat` im Pod, gestartet über `oc exec`. Es lauscht nur auf dem 127.0.0.1 des Pods.
struct PodListener {
    child: Child,
    /// Solange die Eingabe offen ist, läuft der Lauscher im Pod.
    stdin: Option<ChildStdin>,
    /// Bleibt offen, damit `oc` nicht an einer geschlossenen Ausgabe scheitert.
    _out: Lines<BufReader<ChildStdout>>,
    err: Lines<BufReader<ChildStderr>>,
    port: u16,
    /// Der Eintrag im Befehlsprotokoll; er endet mit dem Lauscher.
    _entry: LogEntry,
}

impl PodListener {
    /// Schließt die Eingabe, worauf sich der Lauscher im Pod selbst beendet, und räumt `oc exec` ab.
    async fn stop(mut self) {
        drop(self.stdin.take());
        if tokio::time::timeout(Duration::from_millis(1500), self.child.wait()).await.is_err() {
            let _ = self.child.kill().await;
        }
    }
}

/// Nächste Meldung des Lauschers; `None`, sobald er beendet ist. Ohne Lauscher kommt nie etwas.
async fn listener_line(listener: &mut Option<&mut PodListener>) -> Option<String> {
    match listener {
        Some(l) => l.err.next_line().await.ok().flatten(),
        None => std::future::pending().await,
    }
}

fn is_missing_shell(message: &str) -> bool {
    let m = message.to_lowercase();
    m.contains("executable file not found") || (m.contains("exec") && m.contains("no such file or directory"))
}

/// Startet `socat` im Pod, das an `host:port` weiterreicht, und wartet, bis es lauscht. Ist der
/// gewürfelte Port dort belegt, kommt der nächste dran.
async fn start_listener(oc: &Oc, pod: &PodContainer, host: &str, port: u16) -> Result<PodListener, Error> {
    for _ in 0..3 {
        let listen = relay::random_port();
        let script = relay::listener_script(listen, host, port);
        let (mut child, mut entry) = oc.start(&pod.exec(&["-i"], &["sh", "-c", &script]), with_stdin)?;
        let stdin = child.stdin.take();
        let mut out = BufReader::new(child.stdout.take().expect("stdout ist umgeleitet")).lines();
        let mut err = BufReader::new(child.stderr.take().expect("stderr ist umgeleitet")).lines();
        let ready = tokio::time::timeout(LISTENER_START, async {
            while let Ok(Some(line)) = out.next_line().await {
                if line.trim() == relay::READY {
                    return true;
                }
            }
            false
        })
        .await
        .unwrap_or(false);
        if ready {
            return Ok(PodListener { child, stdin, _out: out, err, port: listen, _entry: entry });
        }
        // Nicht gestartet: Der Grund steht in der Fehlerausgabe.
        drop(stdin);
        let _ = child.kill().await;
        let mut text = String::new();
        while let Ok(Ok(Some(line))) = tokio::time::timeout(Duration::from_millis(300), err.next_line()).await {
            text.push_str(&line);
            text.push('\n');
        }
        let cause = match tidy_stderr(&text) {
            c if c.is_empty() => "keine Rückmeldung".to_string(),
            c => c,
        };
        let message = format!("socat ließ sich im Pod nicht starten: {cause}");
        entry.finish(None, Some(message.clone()));
        if !text.contains("Address already in use") {
            return Err(Error::other(message));
        }
    }
    Err(Error::other("Im Pod war kein Port für socat frei"))
}

/// Ein lokaler Port, den gerade niemand hält, für einen Forward, den nur ocdeck selbst anspricht
/// (zum Debug-Agenten, zum Weiterleiter beim Umleiten).
pub fn free_port() -> Result<u16, Error> {
    TcpListener::bind(("127.0.0.1", 0)).and_then(|l| l.local_addr()).map(|a| a.port()).map_err(|e| Error::io(format!("Kein freier lokaler Port: {e}")))
}

/// Prüft, ob der lokale Port frei ist. Liefert sonst eine Beschreibung, wer ihn hält.
async fn port_in_use(port: u16) -> Option<String> {
    match TcpListener::bind(("127.0.0.1", port)) {
        Ok(_) => None,
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => Some(match port_owner(port).await {
            Some(owner) => format!("Port {port} ist belegt von {owner}"),
            None => format!("Port {port} ist belegt"),
        }),
        Err(e) => Some(format!("Port {port} lässt sich nicht öffnen: {e}")),
    }
}

/// Fragt `lsof`, welcher Prozess auf dem Port lauscht. Geht auf macOS und Linux.
#[cfg(not(windows))]
async fn port_owner(port: u16) -> Option<String> {
    let output = quick_output(Command::new("lsof").args(["-nP", &format!("-iTCP:{port}"), "-sTCP:LISTEN", "-Fpc"])).await?;
    parse_lsof(&output)
}

/// Windows: `netstat` nennt die Prozessnummer, `tasklist` den Namen dazu.
#[cfg(windows)]
async fn port_owner(port: u16) -> Option<String> {
    let pid = parse_netstat(&quick_output(Command::new("netstat").args(["-a", "-n", "-o"])).await?, port)?;
    let names = quick_output(Command::new("tasklist").args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])).await;
    Some(match names.as_deref().and_then(parse_tasklist) {
        Some(name) => format!("{name} (PID {pid})"),
        None => format!("PID {pid}"),
    })
}

/// Standardausgabe eines kurzen Hilfsprogramms; `None`, wenn es fehlt oder nicht binnen 2 Sekunden fertig ist.
async fn quick_output(cmd: &mut Command) -> Option<String> {
    cmd.stdin(Stdio::null()).stderr(Stdio::null()).kill_on_drop(true);
    #[cfg(windows)]
    crate::oc::hide_window(cmd);
    let output = tokio::time::timeout(Duration::from_secs(2), cmd.output()).await.ok()?.ok()?;
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Sucht in der Ausgabe von `netstat -ano` den Prozess, der auf dem Port lauscht.
/// Der Zustand („LISTENING“, auf Deutsch „ABHÖREN“) hängt von der Sprache ab; ein lauschender
/// Socket hat aber immer die Gegenstelle 0.0.0.0:0 bzw. [::]:0.
#[cfg(any(windows, test))]
fn parse_netstat(text: &str, port: u16) -> Option<u32> {
    let suffix = format!(":{port}");
    text.lines().find_map(|line| {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let [proto, local, remote, .., pid] = fields.as_slice() else { return None };
        let listening = proto.eq_ignore_ascii_case("TCP") && local.ends_with(&suffix) && matches!(*remote, "0.0.0.0:0" | "[::]:0");
        listening.then(|| pid.parse().ok()).flatten()
    })
}

/// Der Programmname aus `tasklist /FO CSV /NH`: das erste Feld der ersten Zeile.
#[cfg(any(windows, test))]
fn parse_tasklist(text: &str) -> Option<String> {
    let name = text.lines().next()?.strip_prefix('"')?.split('"').next()?;
    (!name.is_empty()).then(|| name.to_string())
}

#[cfg(not(windows))]
fn parse_lsof(text: &str) -> Option<String> {
    let pid = text.lines().find_map(|l| l.strip_prefix('p'))?;
    match text.lines().find_map(|l| l.strip_prefix('c')) {
        Some(name) => Some(format!("{name} (PID {pid})")),
        None => Some(format!("PID {pid}")),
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

    #[cfg(not(windows))]
    #[test]
    fn lsof_output_names_the_process() {
        assert_eq!(parse_lsof("p4312\ncpostgres\nf7\n").as_deref(), Some("postgres (PID 4312)"));
        assert_eq!(parse_lsof("p99\n").as_deref(), Some("PID 99"));
        assert_eq!(parse_lsof(""), None);
    }

    #[test]
    fn netstat_and_tasklist_output_names_the_process() {
        let netstat = "\r\nAktive Verbindungen\r\n\r\n  Proto  Lokale Adresse         Remoteadresse          Status           PID\r\n\
                       \x20 TCP    0.0.0.0:135            0.0.0.0:0              ABHÖREN         1104\r\n\
                       \x20 TCP    127.0.0.1:54321        127.0.0.1:5432         HERGESTELLT     9001\r\n\
                       \x20 TCP    127.0.0.1:5432         0.0.0.0:0              ABHÖREN         4312\r\n\
                       \x20 TCP    [::1]:8080             [::]:0                 LISTENING       77\r\n";
        assert_eq!(parse_netstat(netstat, 5432), Some(4312));
        assert_eq!(parse_netstat(netstat, 8080), Some(77));
        // Nur eine ausgehende Verbindung von diesem Port aus, kein Lauscher.
        assert_eq!(parse_netstat(netstat, 54321), None);
        assert_eq!(parse_netstat(netstat, 35), None);
        assert_eq!(parse_tasklist("\"postgres.exe\",\"4312\",\"Console\",\"1\",\"12.345 K\"\r\n").as_deref(), Some("postgres.exe"));
        assert_eq!(parse_tasklist("INFORMATION: Es werden keine Aufgaben mit den angegebenen Kriterien ausgeführt.\r\n"), None);
    }

    #[tokio::test]
    async fn a_port_held_by_someone_else_is_reported() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let detail = port_in_use(port).await.expect("Port ist belegt");
        assert!(detail.contains(&port.to_string()), "{detail}");
        drop(listener);
        // Ein freier Port gilt als frei. Andere Tests öffnen nebenher Ports und können den eben
        // freigegebenen erwischen; deshalb ein paar Versuche mit neuen Ports.
        let mut free = port_in_use(port).await.is_none();
        for _ in 0..5 {
            if free {
                break;
            }
            let other = TcpListener::bind(("127.0.0.1", 0)).unwrap().local_addr().unwrap().port();
            free = port_in_use(other).await.is_none();
        }
        assert!(free);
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
