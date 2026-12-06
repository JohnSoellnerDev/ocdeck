//! Der Aufpasser eines Forwards (siehe `forward`).

mod outside;

use std::{future::Future, process::Stdio, sync::Arc, time::Duration};

use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::Command,
    sync::{watch, Notify},
    task::JoinHandle,
};

use super::{ForwardStatus, FwState, Shared, Spec};
use crate::{
    kube::{self, ForwardTarget, PodContainer},
    oc::{classify, tidy_line, Oc},
    ports, Error, ErrorKind,
};
use outside::PodListener;

const MAX_BACKOFF: Duration = Duration::from_secs(15);
const PORT_BUSY_RETRY: Duration = Duration::from_secs(3);
/// Wartet ein Forward nur darauf, dass ein Pod bereit wird, lohnt häufiges Nachsehen.
const NO_POD_RETRY: Duration = Duration::from_secs(1);

/// Wohin der nächste `oc port-forward` zeigt.
enum Plan {
    /// Auf einen ausgesuchten Pod, der dann beobachtet wird.
    Pod { pod: PodContainer, port: u16 },
    /// Auf das Ziel selbst, wie angegeben; `oc` sucht den Pod dann selbst aus.
    AsGiven,
    /// Hinter dem Ziel ist gerade kein Pod bereit.
    NoPod,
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
pub(super) struct Supervisor {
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
    pub(super) fn new(shared: Shared, spec: Spec, stop: watch::Receiver<bool>) -> Self {
        let halt = Halt { stop, gone: Arc::default() };
        Self { shared, spec, halt, attempt: 0, restarts: 0, pod: None, stood: false }
    }

    pub(super) async fn run(mut self) {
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
}
