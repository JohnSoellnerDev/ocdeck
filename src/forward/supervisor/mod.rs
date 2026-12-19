//! The supervisor of a forward (see `forward`).

pub(crate) mod outside;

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
/// When a forward only waits for a pod to become ready, checking often is worth it.
const NO_POD_RETRY: Duration = Duration::from_secs(1);

/// Where the next `oc port-forward` points.
enum Plan {
    /// To a chosen pod, which is then watched.
    Pod { pod: PodContainer, port: u16 },
    /// To the target itself, as given. `oc` then picks the pod itself.
    AsGiven,
    /// No pod is ready behind the target right now.
    NoPod,
}

/// Returns as soon as it was stopped.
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

/// Errors where a new attempt changes nothing until the user steps in.
fn is_hopeless(kind: ErrorKind) -> bool {
    matches!(kind, ErrorKind::Unauthorized | ErrorKind::Forbidden | ErrorKind::NotInstalled)
}

/// Picks the pod to forward to.
async fn plan(oc: &Oc, spec: &Spec) -> Result<Plan, Error> {
    let Some(target) = ForwardTarget::parse(&spec.target) else { return Ok(Plan::AsGiven) };
    let pod_named = |name: &str| PodContainer::new(&spec.context, &spec.namespace, name, None);
    if let ForwardTarget::Pod(name) = target {
        return Ok(Plan::Pod { pod: pod_named(name)?, port: spec.remote_port });
    }
    let object = kube::get_json(oc, &spec.context, &spec.namespace, &[&spec.target]).await?;
    // Without a selector, only `oc` itself can say where it goes, or why not.
    if kube::selector(&object).is_empty() {
        return Ok(Plan::AsGiven);
    }
    // A Service passes its port on to a port of the pods. If the forward goes through the pod to an
    // external address, the Service only serves to find one of its pods.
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
            // Only `oc` itself can resolve the named port.
            None => return Ok(Plan::AsGiven),
        },
    };
    Ok(Plan::Pod { pod: pod_named(name)?, port })
}

/// The watcher of a pod. It writes one line "TYPE|deletion time|phase" per change.
fn watch_args(pod: &PodContainer) -> Vec<String> {
    let template = r#"jsonpath={.type}|{.object.metadata.deletionTimestamp}|{.object.status.phase}{"\n"}"#;
    Oc::in_namespace(pod.context(), pod.namespace(), &["get", "pod", pod.pod()], &["--watch", "--output-watch-events", "-o", template])
}

/// A line of the watcher (see `watch_args`). With `drain`, only the end counts, not the start of
/// terminating.
fn pod_is_gone(line: &str, drain: bool) -> bool {
    let mut parts = line.trim().split('|');
    let kind = parts.next().unwrap_or_default();
    let deletion = parts.next().unwrap_or_default();
    let phase = parts.next().unwrap_or_default();
    kind == "DELETED" || (!drain && !deletion.is_empty()) || phase == "Failed" || phase == "Succeeded"
}

/// Runs the watcher `args` and reports through `gone` as soon as it sees the pod ending.
async fn watch_pod(oc: Arc<Oc>, args: Vec<String>, drain: bool, gone: Arc<Notify>) {
    let mut silent_runs = 0;
    loop {
        let quiet = |cmd: &mut Command| {
            cmd.stderr(Stdio::null());
        };
        let Ok((mut child, mut entry)) = oc.start(&args, quiet) else { return };
        let mut lines = BufReader::new(child.stdout.take().expect("stdout is piped")).lines();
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
        // The cluster ends watches from time to time. Then start a new one.
        // If nothing comes at all, the right to watch is probably missing, and the forward goes on without a watcher.
        if !saw_output {
            silent_runs += 1;
            if silent_runs >= 3 {
                return;
            }
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

/// How an attempt ended.
enum Ended {
    Stopped,
    /// The watched pod was terminated.
    PodGone,
    /// No pod was ready behind the target.
    NoPod,
    /// Give up. Trying again changes nothing until the user steps in.
    Hopeless(String),
    /// Try again after a pause.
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

/// What ends an attempt from outside. The forward is stopped, or its pod is terminated.
struct Halt {
    stop: watch::Receiver<bool>,
    /// `watch_pod` triggers it. Every attempt gets a new one, so a signal from an earlier attempt
    /// has no effect.
    gone: Arc<Notify>,
}

impl Halt {
    /// Returns as soon as the attempt ends from outside.
    async fn interrupted(&mut self) -> Ended {
        tokio::select! {
            _ = stopped(&mut self.stop) => Ended::Stopped,
            _ = self.gone.notified() => Ended::PodGone,
        }
    }

    /// Waits for `work`, unless the attempt ends from outside first.
    async fn interruptible<T>(&mut self, work: impl Future<Output = T>) -> Result<T, Ended> {
        tokio::select! {
            out = work => Ok(out),
            ended = self.interrupted() => Err(ended),
        }
    }

    /// Waits for `delay`. Returns `true` if it was stopped in the meantime.
    async fn stopped_during(&mut self, delay: Duration) -> bool {
        tokio::select! {
            _ = tokio::time::sleep(delay) => *self.stop.borrow(),
            _ = stopped(&mut self.stop) => true,
        }
    }
}

/// The supervisor of a forward. It builds the forward in attempts. Each one picks a pod, forwards to
/// it and holds the forward until something ends it.
pub(super) struct Supervisor {
    shared: Shared,
    spec: Spec,
    halt: Halt,
    /// Failures in a row since the forward was last up. The pause depends on it.
    attempt: u32,
    restarts: u32,
    /// The pod of the current attempt.
    pod: Option<PodContainer>,
    /// Was the forward up in the current attempt?
    stood: bool,
}

impl Supervisor {
    pub(super) fn new(shared: Shared, spec: Spec, stop: watch::Receiver<bool>) -> Self {
        let halt = Halt { stop, gone: Arc::default() };
        Self { shared, spec, halt, attempt: 0, restarts: 0, pod: None, stood: false }
    }

    pub(super) async fn run(mut self) {
        // Why the forward is being built (again). Shows as the message meanwhile.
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
                    // No holding back. The switch to another pod should happen right away.
                    self.attempt = 0;
                    self.restarts += 1;
                    reason = Some(format!("Pod {} was terminated", pod.as_ref().map_or("", PodContainer::pod)));
                    continue;
                }
                Ended::NoPod => {
                    self.attempt += 1;
                    reason = Some(format!("No pod is ready behind {} right now", self.spec.target));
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

    /// One attempt. Picks a pod, forwards to it and holds the forward until it ends.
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

    /// Watches `pod` in the background and reports through `halt.gone` as soon as it is being
    /// terminated (with `drain`, as soon as it is gone).
    fn watch(&self, pod: &PodContainer) -> JoinHandle<()> {
        let args = watch_args(pod);
        tokio::spawn(watch_pod(self.shared.oc.clone(), args, self.spec.drain, self.halt.gone.clone()))
    }

    /// Reports the state, with the pod of the current attempt.
    fn report(&self, state: FwState, detail: Option<String>) {
        let pod = self.pod.as_ref().map(|p| p.pod().to_string());
        let status = ForwardStatus { detail, pod, restarts: self.restarts, ..ForwardStatus::new(self.spec.key.clone(), state) };
        self.shared.publish(status);
    }

    /// The forward is up. `detail` is a problem it keeps running with.
    fn active(&mut self, detail: Option<String>) {
        self.attempt = 0;
        self.stood = true;
        self.report(FwState::Active, detail);
    }

    /// Runs `oc port-forward` until it ends or the attempt ends from outside.
    /// With `listener` the forward goes to a `socat` in the pod. When that ends, the forward ends too.
    async fn port_forward(&mut self, target: &str, remote: u16, mut listener: Option<&mut PodListener>) -> Ended {
        let ports = format!("{}:{remote}", self.spec.local_port);
        let args = Oc::in_namespace(&self.spec.context, &self.spec.namespace, &["port-forward"], &[target, &ports]);
        let (mut child, mut entry) = match self.shared.oc.start(&args, |_| {}) {
            Ok(started) => started,
            Err(e) => return Ended::Hopeless(e.message),
        };
        let mut out = BufReader::new(child.stdout.take().expect("stdout is piped")).lines();
        let mut err = BufReader::new(child.stderr.take().expect("stderr is piped")).lines();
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
                            // The process keeps running, but oc reports a problem (for example the target port in the pod is closed).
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
                    None => break Err(Ended::Broken("socat in the pod ended".to_string())),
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
        // The real error message often comes right before the end.
        while let Ok(Some(l)) = err.next_line().await {
            if !l.trim().is_empty() {
                last_error = Some(tidy_line(&l));
            }
        }
        let message = last_error.unwrap_or_else(|| "oc port-forward ended".to_string());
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
        // To the end. A pod that is being terminated still gets requests.
        assert!(!pod_is_gone("MODIFIED|2026-11-13T11:41:29Z|Running", true));
        assert!(pod_is_gone("DELETED|2026-11-13T11:41:29Z|Running", true));
    }
}
