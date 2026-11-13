//! Überwacht `oc port-forward`-Prozesse.
//!
//! Jeder Forward bekommt einen eigenen Aufpasser. Der sucht hinter dem Ziel (Service,
//! Deployment ...) einen bereiten Pod, leitet auf genau diesen weiter und beobachtet ihn.
//! Wird der Pod beendet, baut der Aufpasser den Forward sofort zu einem anderen Pod neu auf,
//! statt erst beim nächsten fehlgeschlagenen Zugriff. Ist der lokale Port belegt, wartet er,
//! bis er frei wird.

use std::{
    collections::HashMap,
    net::TcpListener,
    process::Stdio,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use serde::Serialize;
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::Command,
    sync::{broadcast, watch, Notify},
    task::JoinHandle,
};

use crate::{
    cluster::{self, PortRef},
    events::Event,
    oc::{classify, now_ms, tidy_line, Oc, OcError, OcErrorKind},
    profiles::{Forward, Profile},
};

const MAX_BACKOFF: Duration = Duration::from_secs(15);
const PORT_BUSY_RETRY: Duration = Duration::from_secs(3);
/// Wartet ein Forward nur darauf, dass ein Pod bereit wird, lohnt häufiges Nachsehen.
const NO_POD_RETRY: Duration = Duration::from_secs(1);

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

type Key = (String, String);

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

impl ForwardManager {
    pub fn new(oc: Arc<Oc>, events: broadcast::Sender<Event>) -> Self {
        Self { shared: Shared { oc, events, status: Arc::default() }, running: Mutex::default() }
    }

    pub fn statuses(&self) -> Vec<ForwardStatus> {
        self.shared.status.lock().unwrap().values().cloned().collect()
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
        let key = (profile.id.clone(), forward.id.clone());
        let mut running = self.running.lock().unwrap();
        if running.get(&key).is_some_and(|r| !r.task.is_finished()) {
            return;
        }
        let spec = Spec {
            key: key.clone(),
            context: profile.context.clone(),
            namespace: profile.namespace.clone(),
            target: forward.target.clone(),
            remote_port: forward.remote_port,
            local_port: forward.local_port,
        };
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
            match cluster::parse_service_target(&json, spec.remote_port) {
                Some(target) => (target.selector, Some(target.target_port)),
                None => return Ok(Plan::AsGiven),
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
    let labels = selector.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(",");
    let json = oc.run(context, &["get", "pods", &ns, &format!("--selector={labels}"), "-o", "json"]).await?;
    let Some(pod) = cluster::pick_pod(&json) else {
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

/// Eine Zeile des Beobachters: "TYP|Löschzeitpunkt|Phase".
fn pod_is_gone(line: &str) -> bool {
    let mut parts = line.trim().split('|');
    let kind = parts.next().unwrap_or_default();
    let deletion = parts.next().unwrap_or_default();
    let phase = parts.next().unwrap_or_default();
    kind == "DELETED" || !deletion.is_empty() || phase == "Failed" || phase == "Succeeded"
}

/// Beobachtet einen Pod und meldet über `gone`, sobald er beendet wird.
async fn watch_pod(shared: Shared, context: String, namespace: String, pod: String, gone: Arc<Notify>) {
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
            if pod_is_gone(&line) {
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

enum Ended {
    Stopped,
    /// Der beobachtete Pod wurde beendet.
    PodGone,
    Exited(Option<i32>),
}

async fn supervise(shared: Shared, spec: Spec, mut stop: watch::Receiver<bool>) {
    let ns = format!("--namespace={}", spec.namespace);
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

        let ports = format!("{}:{remote}", spec.local_port);
        let args = Oc::full_args(Some(&spec.context), &["port-forward", &ns, &target, &ports]);
        let log_id = shared.oc.log_start(&args);
        let started = Instant::now();
        let mut child = match shared.oc.command(&args).spawn() {
            Ok(c) => c,
            Err(e) => {
                let message = format!("`{}` ließ sich nicht starten: {e}", shared.oc.bin());
                shared.oc.log_finish(log_id, None, started.elapsed(), Some(message.clone()));
                shared.set(&spec.key, FwState::Failed, Some(message), None, restarts);
                return;
            }
        };
        let gone = Arc::new(Notify::new());
        let watcher = pod.clone().map(|p| {
            tokio::spawn(watch_pod(shared.clone(), spec.context.clone(), spec.namespace.clone(), p, gone.clone()))
        });
        let mut out = BufReader::new(child.stdout.take().expect("stdout ist umgeleitet")).lines();
        let mut err = BufReader::new(child.stderr.take().expect("stderr ist umgeleitet")).lines();
        let (mut out_open, mut err_open, mut active) = (true, true, false);
        let mut run_error: Option<String> = None;

        let ended = loop {
            tokio::select! {
                _ = stopped(&mut stop) => break Ended::Stopped,
                _ = gone.notified() => break Ended::PodGone,
                line = out.next_line(), if out_open => match line {
                    Ok(Some(l)) => {
                        if !active && l.starts_with("Forwarding from") {
                            active = true;
                            attempt = 0;
                            shared.set(&spec.key, FwState::Active, None, pod.as_deref(), restarts);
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
                                shared.set(&spec.key, FwState::Active, run_error.clone(), pod.as_deref(), restarts);
                            }
                        }
                    }
                    _ => err_open = false,
                },
                status = child.wait() => break Ended::Exited(status.ok().and_then(|s| s.code())),
            }
        };
        if let Some(w) = watcher {
            w.abort();
        }
        match ended {
            Ended::Stopped => {
                let _ = child.kill().await;
                shared.oc.log_finish(log_id, None, started.elapsed(), None);
                return;
            }
            Ended::PodGone => {
                let _ = child.kill().await;
                shared.oc.log_finish(log_id, None, started.elapsed(), None);
                // Kein Zurückhalten: Der Wechsel auf einen anderen Pod soll sofort geschehen.
                attempt = 0;
                restarts += 1;
                last_error = Some(format!("Pod {} wurde beendet", pod.as_deref().unwrap_or_default()));
                continue;
            }
            Ended::Exited(code) => {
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
                    shared.set(&spec.key, FwState::Failed, Some(message), None, restarts);
                    return;
                }
                attempt += 1;
                restarts += 1;
                last_error = Some(message);
                shared.set(&spec.key, FwState::Reconnecting, last_error.clone(), None, restarts);
                if stopped_during(&mut stop, backoff(attempt)).await {
                    return;
                }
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
async fn port_owner(port: u16) -> Option<String> {
    let output = tokio::time::timeout(
        Duration::from_secs(2),
        Command::new("lsof").args(["-nP", &format!("-iTCP:{port}"), "-sTCP:LISTEN", "-Fpc"]).output(),
    )
    .await
    .ok()?
    .ok()?;
    parse_lsof(&String::from_utf8_lossy(&output.stdout))
}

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

    #[test]
    fn lsof_output_names_the_process() {
        assert_eq!(parse_lsof("p4312\ncpostgres\nf7\n").as_deref(), Some("postgres (PID 4312)"));
        assert_eq!(parse_lsof("p99\n").as_deref(), Some("PID 99"));
        assert_eq!(parse_lsof(""), None);
    }

    #[tokio::test]
    async fn a_port_held_by_someone_else_is_reported() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let detail = port_in_use(port).await.expect("Port ist belegt");
        assert!(detail.contains(&port.to_string()), "{detail}");
        drop(listener);
        assert_eq!(port_in_use(port).await, None);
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
        assert!(!pod_is_gone("ADDED||Running"));
        assert!(!pod_is_gone("MODIFIED||Running\n"));
        assert!(pod_is_gone("MODIFIED|2026-11-13T11:41:29Z|Running"));
        assert!(pod_is_gone("DELETED|2026-11-13T11:41:29Z|Failed"));
        assert!(pod_is_gone("MODIFIED||Failed"));
        assert!(pod_is_gone("MODIFIED||Succeeded"));
    }
}
