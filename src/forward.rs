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
    net::TcpListener,
    process::Stdio,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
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
    cluster::{self, PortRef},
    events::Event,
    oc::{classify, now_ms, tidy_line, tidy_stderr, Oc, OcError, OcErrorKind},
    profiles::{valid_host, Forward, Profile},
    relay::{self, Tool},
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
    pub profile_id: String,
    pub forward_id: String,
    pub state: FwState,
    /// Letzte Meldung von `oc` oder der Grund für den Zustand.
    pub detail: Option<String>,
    /// Der Pod, auf den gerade weitergeleitet wird.
    pub pod: Option<String>,
    pub since_ms: u64,
    /// Wie oft der Forward seit dem Start neu aufgebaut wurde.
    pub restarts: u32,
}

/// (Profil, Forward).
pub type Key = (String, String);

struct Running {
    stop: watch::Sender<bool>,
    task: JoinHandle<()>,
}

#[derive(Clone)]
struct Shared {
    oc: Arc<Oc>,
    events: broadcast::Sender<Event>,
    status: Arc<Mutex<HashMap<Key, ForwardStatus>>>,
}

impl Shared {
    fn set(&self, key: &Key, state: FwState, detail: Option<String>, pod: Option<&str>, restarts: u32) {
        let mut map = self.status.lock().unwrap();
        let since_ms = match map.get(key) {
            Some(old) if old.state == state => old.since_ms,
            _ => now_ms(),
        };
        let status = ForwardStatus {
            profile_id: key.0.clone(),
            forward_id: key.1.clone(),
            state,
            detail,
            pod: pod.map(str::to_string),
            since_ms,
            restarts,
        };
        map.insert(key.clone(), status.clone());
        drop(map);
        let _ = self.events.send(Event::Forward(status));
    }
}

struct Spec {
    key: Key,
    context: String,
    namespace: String,
    target: String,
    remote_port: u16,
    local_port: u16,
    /// Adresse außerhalb; dann ist `target` der Pod, über den es läuft.
    host: Option<String>,
    /// Statt des jüngsten bereiten Pods: der jüngste, für den das gilt, bereit oder nicht.
    choose: Option<fn(&Value) -> bool>,
    /// Bis zuletzt beim Pod bleiben, auch wenn er schon beendet wird: Solange ihn noch Anfragen
    /// erreichen, braucht er den Forward (der Tunnel zum Weiterleiter).
    drain: bool,
}

/// Wohin der nächste `oc port-forward` zeigt.
enum Plan {
    /// Auf einen ausgesuchten Pod, der dann beobachtet wird.
    Pod { pod: String, port: u16 },
    /// Auf das Ziel selbst, wie angegeben; `oc` sucht den Pod dann selbst aus.
    AsGiven,
}

pub struct ForwardManager {
    shared: Shared,
    running: Mutex<HashMap<Key, Running>>,
}

/// Liest die Zustände der Forwards, auch aus einer eigenen Aufgabe heraus.
#[derive(Clone)]
pub struct States(Arc<Mutex<HashMap<Key, ForwardStatus>>>);

impl States {
    /// Steht der Forward gerade?
    pub fn active(&self, key: &Key) -> bool {
        self.0.lock().unwrap().get(key).is_some_and(|s| s.state == FwState::Active)
    }

    /// Für Tests: Zustände ohne Manager, `active` steht.
    #[cfg(test)]
    pub fn with_active(key: &Key) -> Self {
        let status = ForwardStatus {
            profile_id: key.0.clone(),
            forward_id: key.1.clone(),
            state: FwState::Active,
            detail: None,
            pod: None,
            since_ms: 0,
            restarts: 0,
        };
        Self(Arc::new(Mutex::new(HashMap::from([(key.clone(), status)]))))
    }
}

impl ForwardManager {
    pub fn new(oc: Arc<Oc>, events: broadcast::Sender<Event>) -> Self {
        Self { shared: Shared { oc, events, status: Arc::default() }, running: Mutex::default() }
    }

    pub fn statuses(&self) -> Vec<ForwardStatus> {
        self.shared.status.lock().unwrap().values().cloned().collect()
    }

    pub fn states(&self) -> States {
        States(self.shared.status.clone())
    }

    /// Läuft für dieses Profil gerade mindestens ein Aufpasser?
    pub fn is_profile_running(&self, profile_id: &str) -> bool {
        self.running.lock().unwrap().iter().any(|(k, r)| k.0 == profile_id && !r.task.is_finished())
    }

    /// Alle eingeschalteten Forwards als (Profil, Forward).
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
            key: (profile.id.clone(), forward.id.clone()),
            context: profile.context.clone(),
            namespace: profile.namespace.clone(),
            target: forward.target.clone(),
            remote_port: forward.remote_port,
            local_port: forward.local_port,
            host: (!forward.host.is_empty()).then(|| forward.host.clone()),
            choose: None,
            drain: false,
        });
    }

    /// Ein Forward außerhalb der Profile, etwa zum Debug-Agenten. `key` darf keinem Profil gehören.
    /// Mit `choose` zeigt er auf den jüngsten Pod, für den es gilt, auch wenn der noch nicht bereit
    /// ist; ohne auf einen bereiten Pod wie ein Forward eines Profils.
    #[allow(clippy::too_many_arguments)]
    pub fn start_extra(
        &self,
        key: Key,
        context: &str,
        namespace: &str,
        target: &str,
        remote_port: u16,
        local_port: u16,
        choose: Option<fn(&Value) -> bool>,
    ) {
        self.launch(Spec {
            key,
            context: context.to_string(),
            namespace: namespace.to_string(),
            target: target.to_string(),
            remote_port,
            local_port,
            host: None,
            choose,
            drain: false,
        });
    }

    /// Wie `start_extra` mit `choose`, bleibt aber bis zuletzt bei einem Pod, der beendet wird (siehe `Spec::drain`).
    pub fn start_draining(&self, key: Key, context: &str, namespace: &str, target: &str, remote_port: u16, local_port: u16, choose: fn(&Value) -> bool) {
        self.launch(Spec {
            key,
            context: context.to_string(),
            namespace: namespace.to_string(),
            target: target.to_string(),
            remote_port,
            local_port,
            host: None,
            choose: Some(choose),
            drain: true,
        });
    }

    fn launch(&self, spec: Spec) {
        let mut running = self.running.lock().unwrap();
        if running.get(&spec.key).is_some_and(|r| !r.task.is_finished()) {
            return;
        }
        let key = spec.key.clone();
        let (stop, stop_rx) = watch::channel(false);
        let task = tokio::spawn(supervise(self.shared.clone(), spec, stop_rx));
        running.insert(key, Running { stop, task });
    }

    /// Stoppt einen einzelnen Forward; die übrigen des Profils laufen weiter.
    pub async fn stop_forward(&self, profile_id: &str, forward_id: &str) {
        let key = (profile_id.to_string(), forward_id.to_string());
        let stopped: Vec<(Key, Running)> =
            self.running.lock().unwrap().remove(&key).map(|r| (key, r)).into_iter().collect();
        self.finish(stopped).await;
    }

    pub async fn stop_profile(&self, profile_id: &str) {
        let stopped: Vec<(Key, Running)> = {
            let mut running = self.running.lock().unwrap();
            let keys: Vec<Key> = running.keys().filter(|k| k.0 == profile_id).cloned().collect();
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
            self.shared.set(&key, FwState::Stopped, None, None, 0);
        }
    }

    /// Vergisst den Zustand eines einzelnen Forwards.
    pub fn forget_forward(&self, profile_id: &str, forward_id: &str) {
        self.shared.status.lock().unwrap().remove(&(profile_id.to_string(), forward_id.to_string()));
    }

    /// Vergisst die Zustände eines gelöschten Profils.
    pub fn forget_profile(&self, profile_id: &str) {
        self.shared.status.lock().unwrap().retain(|k, _| k.0 != profile_id);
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

/// Wartet `delay` ab. Liefert `true`, wenn währenddessen gestoppt wurde.
async fn stopped_during(stop: &mut watch::Receiver<bool>, delay: Duration) -> bool {
    tokio::select! {
        _ = tokio::time::sleep(delay) => *stop.borrow(),
        _ = stopped(stop) => true,
    }
}

fn backoff(attempt: u32) -> Duration {
    Duration::from_secs(1u64 << attempt.saturating_sub(1).min(4)).min(MAX_BACKOFF)
}

/// Fehler, bei denen ein neuer Versuch nichts ändert, solange der Nutzer nicht eingreift.
fn is_hopeless(kind: OcErrorKind) -> bool {
    matches!(kind, OcErrorKind::Unauthorized | OcErrorKind::Forbidden | OcErrorKind::NotInstalled)
}

/// Sucht den Pod aus, auf den weitergeleitet wird.
async fn plan(oc: &Oc, spec: &Spec) -> Result<Plan, OcError> {
    let Some((kind, name)) = spec.target.split_once('/') else { return Ok(Plan::AsGiven) };
    let ns = format!("--namespace={}", spec.namespace);
    let context = Some(spec.context.as_str());
    let (selector, port) = match kind {
        "pod" => return Ok(Plan::Pod { pod: name.to_string(), port: spec.remote_port }),
        "svc" | "service" => {
            let json = oc.run(context, &["get", "service", name, &ns, "-o", "json"]).await?;
            if spec.host.is_some() {
                // Der Service dient hier nur dazu, einen seiner Pods zu finden; seine Ports spielen keine Rolle.
                (cluster::parse_service_selector(&json), None)
            } else {
                match cluster::parse_service_target(&json, spec.remote_port) {
                    Some(target) => (target.selector, Some(target.target_port)),
                    None => return Ok(Plan::AsGiven),
                }
            }
        }
        _ => {
            let resource = match kind {
                "deploy" | "deployment" => "deployment",
                "sts" | "statefulset" => "statefulset",
                "dc" | "deploymentconfig" => "deploymentconfig",
                _ => return Ok(Plan::AsGiven),
            };
            let json = oc.run(context, &["get", resource, name, &ns, "-o", "json"]).await?;
            (cluster::parse_workload_selector(&json), None)
        }
    };
    if selector.is_empty() {
        return Ok(Plan::AsGiven);
    }
    let json = cluster::selected_pods(oc, &spec.context, &spec.namespace, &selector).await?;
    let picked = match spec.choose {
        Some(choose) => cluster::pick_pod_choosing(&json, choose),
        None => cluster::pick_pod(&json),
    };
    let Some(pod) = picked else {
        return Err(OcError { kind: OcErrorKind::NoPod, message: format!("Hinter {} ist gerade kein Pod bereit", spec.target) });
    };
    let port = match port {
        None => spec.remote_port,
        Some(PortRef::Number(n)) => n,
        Some(PortRef::Name(wanted)) => match pod.ports.iter().find(|(n, _)| *n == wanted) {
            Some((_, n)) => *n,
            // Den benannten Port kann nur `oc` selbst auflösen.
            None => return Ok(Plan::AsGiven),
        },
    };
    Ok(Plan::Pod { pod: pod.name, port })
}

/// Eine Zeile des Beobachters: "TYP|Löschzeitpunkt|Phase". Mit `drain` zählt erst das Ende, nicht
/// schon der Beginn des Beendens.
fn pod_is_gone(line: &str, drain: bool) -> bool {
    let mut parts = line.trim().split('|');
    let kind = parts.next().unwrap_or_default();
    let deletion = parts.next().unwrap_or_default();
    let phase = parts.next().unwrap_or_default();
    kind == "DELETED" || (!drain && !deletion.is_empty()) || phase == "Failed" || phase == "Succeeded"
}

/// Beobachtet einen Pod und meldet über `gone`, sobald er beendet wird (mit `drain`: sobald er weg ist).
async fn watch_pod(shared: Shared, context: String, namespace: String, pod: String, drain: bool, gone: Arc<Notify>) {
    let ns = format!("--namespace={namespace}");
    let template = r#"jsonpath={.type}|{.object.metadata.deletionTimestamp}|{.object.status.phase}{"\n"}"#;
    let args = Oc::full_args(Some(&context), &["get", "pod", &pod, &ns, "--watch", "--output-watch-events", "-o", template]);
    let mut silent_runs = 0;
    loop {
        let log_id = shared.oc.log_start(&args);
        let started = Instant::now();
        let mut cmd = shared.oc.command(&args);
        cmd.stderr(Stdio::null());
        let Ok(mut child) = cmd.spawn() else {
            shared.oc.log_finish(log_id, None, started.elapsed(), Some("ließ sich nicht starten".into()));
            return;
        };
        let mut lines = BufReader::new(child.stdout.take().expect("stdout ist umgeleitet")).lines();
        let mut saw_output = false;
        while let Ok(Some(line)) = lines.next_line().await {
            saw_output = true;
            if pod_is_gone(&line, drain) {
                let _ = child.kill().await;
                shared.oc.log_finish(log_id, None, started.elapsed(), None);
                gone.notify_one();
                return;
            }
        }
        let code = child.wait().await.ok().and_then(|s| s.code());
        shared.oc.log_finish(log_id, code, started.elapsed(), None);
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

/// Wie ein Lauf zu Ende ging.
enum Ended {
    Stopped,
    /// Der beobachtete Pod wurde beendet.
    PodGone,
    /// Aufgeben: Wiederholen ändert nichts, solange der Nutzer nicht eingreift.
    Hopeless(String),
    /// Nach einer Pause neu versuchen. `ran`: Es ist ein Neuaufbau und zählt als solcher.
    Broken { message: String, ran: bool },
}

/// Was ein Lauf braucht: der ausgesuchte Pod und die Wege, auf denen er unterbrochen wird.
struct Run<'a> {
    shared: &'a Shared,
    spec: &'a Spec,
    pod: Option<&'a str>,
    restarts: u32,
    attempt: &'a mut u32,
    stop: &'a mut watch::Receiver<bool>,
    gone: &'a Notify,
}

async fn supervise(shared: Shared, spec: Spec, mut stop: watch::Receiver<bool>) {
    let mut attempt: u32 = 0;
    let mut restarts: u32 = 0;
    let mut last_error: Option<String> = None;

    loop {
        if *stop.borrow() {
            return;
        }
        if let Some(detail) = port_in_use(spec.local_port).await {
            shared.set(&spec.key, FwState::PortBusy, Some(detail), None, restarts);
            if stopped_during(&mut stop, PORT_BUSY_RETRY).await {
                return;
            }
            continue;
        }
        let state = if restarts == 0 && attempt == 0 { FwState::Starting } else { FwState::Reconnecting };
        shared.set(&spec.key, state, last_error.clone(), None, restarts);

        let planned = tokio::select! {
            p = plan(&shared.oc, &spec) => p,
            _ = stopped(&mut stop) => return,
        };
        let (target, remote, pod) = match planned {
            Ok(Plan::Pod { pod, port }) => (format!("pod/{pod}"), port, Some(pod)),
            Ok(Plan::AsGiven) => (spec.target.clone(), spec.remote_port, None),
            Err(e) if is_hopeless(e.kind) => {
                shared.set(&spec.key, FwState::Failed, Some(e.message), None, restarts);
                return;
            }
            Err(e) => {
                attempt += 1;
                let delay = if e.kind == OcErrorKind::NoPod { NO_POD_RETRY } else { backoff(attempt) };
                last_error = Some(e.message);
                shared.set(&spec.key, FwState::Reconnecting, last_error.clone(), None, restarts);
                if stopped_during(&mut stop, delay).await {
                    return;
                }
                continue;
            }
        };

        let gone = Arc::new(Notify::new());
        let watcher = pod.clone().map(|p| {
            tokio::spawn(watch_pod(shared.clone(), spec.context.clone(), spec.namespace.clone(), p, spec.drain, gone.clone()))
        });
        let mut run =
            Run { shared: &shared, spec: &spec, pod: pod.as_deref(), restarts, attempt: &mut attempt, stop: &mut stop, gone: &gone };
        let ended = match &spec.host {
            None => port_forward(&mut run, &target, remote, None).await,
            Some(host) => via_pod(&mut run, host).await,
        };
        if let Some(w) = watcher {
            w.abort();
        }
        match ended {
            Ended::Stopped => return,
            Ended::PodGone => {
                // Kein Zurückhalten: Der Wechsel auf einen anderen Pod soll sofort geschehen.
                attempt = 0;
                restarts += 1;
                last_error = Some(format!("Pod {} wurde beendet", pod.as_deref().unwrap_or_default()));
            }
            Ended::Hopeless(message) => {
                shared.set(&spec.key, FwState::Failed, Some(message), None, restarts);
                return;
            }
            Ended::Broken { message, ran } => {
                attempt += 1;
                if ran {
                    restarts += 1;
                }
                last_error = Some(message);
                shared.set(&spec.key, FwState::Reconnecting, last_error.clone(), None, restarts);
                if stopped_during(&mut stop, backoff(attempt)).await {
                    return;
                }
            }
        }
    }
}

/// Lässt `oc port-forward` laufen, bis es endet, der Pod verschwindet oder gestoppt wird.
/// Mit `listener` läuft der Forward auf ein `socat` im Pod; dessen Ende beendet auch den Forward.
async fn port_forward(run: &mut Run<'_>, target: &str, remote: u16, mut listener: Option<&mut PodListener>) -> Ended {
    let (shared, spec) = (run.shared, run.spec);
    let ns = format!("--namespace={}", spec.namespace);
    let ports = format!("{}:{remote}", spec.local_port);
    let args = Oc::full_args(Some(&spec.context), &["port-forward", &ns, target, &ports]);
    let log_id = shared.oc.log_start(&args);
    let started = Instant::now();
    let mut child = match shared.oc.command(&args).spawn() {
        Ok(c) => c,
        Err(e) => {
            let message = format!("`{}` ließ sich nicht starten: {e}", shared.oc.bin());
            shared.oc.log_finish(log_id, None, started.elapsed(), Some(message.clone()));
            return Ended::Hopeless(message);
        }
    };
    let mut out = BufReader::new(child.stdout.take().expect("stdout ist umgeleitet")).lines();
    let mut err = BufReader::new(child.stderr.take().expect("stderr ist umgeleitet")).lines();
    let (mut out_open, mut err_open, mut active) = (true, true, false);
    let mut run_error: Option<String> = None;

    enum Why {
        Stopped,
        PodGone,
        ListenerEnded,
        Exited(Option<i32>),
    }
    let has_listener = listener.is_some();
    let why = loop {
        tokio::select! {
            _ = stopped(run.stop) => break Why::Stopped,
            _ = run.gone.notified() => break Why::PodGone,
            line = out.next_line(), if out_open => match line {
                Ok(Some(l)) => {
                    if !active && l.starts_with("Forwarding from") {
                        active = true;
                        *run.attempt = 0;
                        shared.set(&spec.key, FwState::Active, None, run.pod, run.restarts);
                    }
                }
                _ => out_open = false,
            },
            line = err.next_line(), if err_open => match line {
                Ok(Some(l)) => {
                    if !l.trim().is_empty() {
                        run_error = Some(tidy_line(&l));
                        if active {
                            // Der Prozess läuft weiter, aber oc meldet ein Problem (z. B. Zielport im Pod geschlossen).
                            shared.set(&spec.key, FwState::Active, run_error.clone(), run.pod, run.restarts);
                        }
                    }
                }
                _ => err_open = false,
            },
            line = listener_line(&mut listener), if has_listener => match line {
                // socat meldet, dass eine Verbindung zur Adresse nicht zustande kam.
                Some(l) => {
                    if !l.trim().is_empty() && active {
                        let detail = format!("{}:{}: {}", spec.host.as_deref().unwrap_or_default(), spec.remote_port, relay::reason(&l));
                        shared.set(&spec.key, FwState::Active, Some(detail), run.pod, run.restarts);
                    }
                }
                None => break Why::ListenerEnded,
            },
            status = child.wait() => break Why::Exited(status.ok().and_then(|s| s.code())),
        }
    };
    match why {
        Why::Stopped => {
            let _ = child.kill().await;
            shared.oc.log_finish(log_id, None, started.elapsed(), None);
            Ended::Stopped
        }
        Why::PodGone => {
            let _ = child.kill().await;
            shared.oc.log_finish(log_id, None, started.elapsed(), None);
            Ended::PodGone
        }
        Why::ListenerEnded => {
            let _ = child.kill().await;
            shared.oc.log_finish(log_id, None, started.elapsed(), None);
            Ended::Broken { message: "socat im Pod wurde beendet".to_string(), ran: true }
        }
        Why::Exited(code) => {
            // Die eigentliche Fehlermeldung kommt oft erst unmittelbar vor dem Ende.
            while err_open {
                match err.next_line().await {
                    Ok(Some(l)) if !l.trim().is_empty() => run_error = Some(tidy_line(&l)),
                    Ok(Some(_)) => {}
                    _ => err_open = false,
                }
            }
            let message = run_error.unwrap_or_else(|| "oc port-forward wurde beendet".to_string());
            shared.oc.log_finish(log_id, code, started.elapsed(), Some(message.clone()));
            if is_hopeless(classify(&message)) {
                Ended::Hopeless(message)
            } else {
                Ended::Broken { message, ran: true }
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
    log_id: u64,
    started: Instant,
}

impl PodListener {
    /// Schließt die Eingabe, worauf sich der Lauscher im Pod selbst beendet, und räumt `oc exec` ab.
    async fn stop(mut self, oc: &Oc) {
        drop(self.stdin.take());
        if tokio::time::timeout(Duration::from_millis(1500), self.child.wait()).await.is_err() {
            let _ = self.child.kill().await;
        }
        oc.log_finish(self.log_id, None, self.started.elapsed(), None);
    }
}

/// Nächste Meldung des Lauschers; `None`, sobald er beendet ist.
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

/// Forward auf eine Adresse außerhalb: prüft, womit der Pod sie erreicht, und wählt danach den Weg.
async fn via_pod(run: &mut Run<'_>, host: &str) -> Ended {
    let (shared, spec) = (run.shared, run.spec);
    // Die Adresse wird Teil eines Befehls im Pod. Geprüft ist sie beim Speichern; eine von Hand geänderte
    // Profildatei kommt daran aber vorbei.
    if !valid_host(host) {
        return Ended::Hopeless(format!("„{host}“ ist keine gültige Adresse"));
    }
    let Some(pod) = run.pod else {
        return Ended::Hopeless(format!("Für {} ließ sich kein Pod bestimmen, über den die Verbindung laufen kann", spec.target));
    };
    let address = format!("{host}:{}", spec.remote_port);
    let ns = format!("--namespace={}", spec.namespace);
    let pod_ref = format!("pod/{pod}");
    let script = relay::probe_script(host, spec.remote_port);
    let probe_args = ["exec", &ns, &pod_ref, "--", "sh", "-c", &script];
    let probed = tokio::select! {
        r = shared.oc.run_within(PROBE_TIMEOUT, Some(&spec.context), &probe_args) => r,
        _ = stopped(run.stop) => return Ended::Stopped,
        _ = run.gone.notified() => return Ended::PodGone,
    };
    let probe = match probed {
        Ok(output) => match relay::parse_probe(&output) {
            Some(probe) => probe,
            None => {
                return Ended::Hopeless(format!("In {pod} fehlen socat, bash und nc; über diesen Pod ist {address} nicht erreichbar"));
            }
        },
        Err(e) if is_hopeless(e.kind) => return Ended::Hopeless(e.message),
        Err(e) if is_missing_shell(&e.message) => {
            return Ended::Hopeless(format!("In {pod} gibt es keine Shell; über diesen Pod ist {address} nicht erreichbar"));
        }
        Err(e) => return Ended::Broken { message: e.message, ran: false },
    };
    if let Err(why) = probe.reachable {
        return Ended::Broken { message: format!("{address} ist von {pod} aus nicht erreichbar: {why}"), ran: false };
    }
    match probe.tool {
        Tool::Socat => {
            let started = tokio::select! {
                l = start_listener(shared, spec, &pod_ref, host) => l,
                _ = stopped(run.stop) => return Ended::Stopped,
                _ = run.gone.notified() => return Ended::PodGone,
            };
            let mut listener = match started {
                Ok(l) => l,
                Err(message) => return Ended::Broken { message, ran: false },
            };
            let ended = port_forward(run, &pod_ref, listener.port, Some(&mut listener)).await;
            listener.stop(&shared.oc).await;
            ended
        }
        tool => stream(run, pod, &pod_ref, tool, host).await,
    }
}

/// Startet `socat` im Pod und wartet, bis es lauscht. Ist der gewürfelte Port dort belegt, kommt der nächste dran.
async fn start_listener(shared: &Shared, spec: &Spec, pod_ref: &str, host: &str) -> Result<PodListener, String> {
    let ns = format!("--namespace={}", spec.namespace);
    for _ in 0..3 {
        let port = relay::random_port();
        let script = relay::listener_script(port, host, spec.remote_port);
        let args = Oc::full_args(Some(&spec.context), &["exec", "-i", &ns, pod_ref, "--", "sh", "-c", &script]);
        let log_id = shared.oc.log_start(&args);
        let started = Instant::now();
        let mut cmd = shared.oc.command(&args);
        cmd.stdin(Stdio::piped());
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                let message = format!("`{}` ließ sich nicht starten: {e}", shared.oc.bin());
                shared.oc.log_finish(log_id, None, started.elapsed(), Some(message.clone()));
                return Err(message);
            }
        };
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
            return Ok(PodListener { child, stdin, _out: out, err, port, log_id, started });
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
        shared.oc.log_finish(log_id, None, started.elapsed(), Some(message.clone()));
        if !text.contains("Address already in use") {
            return Err(message);
        }
    }
    Err("Im Pod war kein Port für socat frei".to_string())
}

/// Ohne socat: ocdeck lauscht selbst und reicht jede Verbindung über ein eigenes `oc exec` in den Pod.
async fn stream(run: &mut Run<'_>, pod: &str, pod_ref: &str, tool: Tool, host: &str) -> Ended {
    let (shared, spec) = (run.shared, run.spec);
    let mut listeners = match tokio::net::TcpListener::bind(("127.0.0.1", spec.local_port)).await {
        Ok(l) => vec![l],
        Err(e) => {
            return Ended::Broken { message: format!("Port {} lässt sich nicht öffnen: {e}", spec.local_port), ran: false };
        }
    };
    // Wie `oc port-forward` auch auf ::1 lauschen, wo es das gibt.
    if let Ok(l) = tokio::net::TcpListener::bind(("::1", spec.local_port)).await {
        listeners.push(l);
    }
    let ns = format!("--namespace={}", spec.namespace);
    let mut args = Oc::full_args(Some(&spec.context), &["exec", "-i", &ns, pod_ref, "--"]);
    args.extend(relay::stream_command(tool, host, spec.remote_port));
    let (problems_tx, mut problems) = mpsc::unbounded_channel();
    let serving = relay::serve(listeners, shared.oc.clone(), args, problems_tx);
    tokio::pin!(serving);
    *run.attempt = 0;
    shared.set(&spec.key, FwState::Active, None, Some(pod), run.restarts);
    loop {
        tokio::select! {
            _ = stopped(run.stop) => return Ended::Stopped,
            _ = run.gone.notified() => return Ended::PodGone,
            message = &mut serving => return Ended::Broken { message, ran: true },
            Some(problem) = problems.recv() => {
                if is_hopeless(problem.kind) {
                    return Ended::Hopeless(problem.message);
                }
                if problem.kind == OcErrorKind::NotFound {
                    // Der Pod ist weg, ohne dass der Beobachter es gemeldet hat: neu aussuchen.
                    return Ended::Broken { message: problem.message, ran: true };
                }
                let detail = format!("{host}:{}: {}", spec.remote_port, problem.message);
                shared.set(&spec.key, FwState::Active, Some(detail), Some(pod), run.restarts);
            }
        }
    }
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
        assert!(!is_hopeless(OcErrorKind::NoPod));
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
}
