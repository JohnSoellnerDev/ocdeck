//! Pods. Their state as in `oc get pods`, their containers and events, and deleting them.

use serde::Serialize;
use serde_json::Value;

use super::diagnose::{self, Diagnosis};
use crate::{
    kube::{self, condition, i64_at, is_true, items, list, str_at, text, u64_at, PodContainer},
    oc::Oc,
    Error,
};

/// How the UI colors a state.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Ok,
    Warn,
    Error,
}

/// The columns STATUS, READY and RESTARTS of `oc get pods`.
#[derive(Debug, PartialEq, Serialize)]
pub struct PodState {
    /// Running, CrashLoopBackOff, Init:0/1 ...
    pub status: String,
    pub severity: Severity,
    /// Ready containers out of all, for example "1/2".
    pub ready: String,
    pub restarts: u64,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct PodInfo {
    pub name: String,
    #[serde(flatten)]
    pub state: PodState,
    pub created: Option<String>,
    pub images: Vec<String>,
    /// Name of the Deployment or StatefulSet the pod belongs to.
    pub workload: Option<String>,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct Termination {
    pub reason: String,
    pub exit_code: Option<i64>,
    pub finished: Option<String>,
    pub message: Option<String>,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct ContainerDetail {
    pub name: String,
    pub image: String,
    pub init: bool,
    pub ready: bool,
    pub restarts: u64,
    /// Readable state, for example "running" or "waiting: CrashLoopBackOff".
    pub state: String,
    /// A container is fine when it runs or finished normally.
    pub severity: Severity,
    /// How the previous run of this container ended.
    pub last: Option<Termination>,
}

/// A pod with everything the list shows, and its containers.
#[derive(Debug, PartialEq, Serialize)]
pub struct PodDetail {
    #[serde(flatten)]
    pub pod: PodInfo,
    pub node: Option<String>,
    pub containers: Vec<ContainerDetail>,
}

#[derive(Debug, Serialize)]
pub struct PodReport {
    pub pod: PodDetail,
    pub events: Vec<EventInfo>,
    pub diagnosis: Option<Diagnosis>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct EventInfo {
    pub warning: bool,
    pub reason: String,
    pub message: String,
    pub count: u64,
    pub time: Option<String>,
}

fn pod_state(pod: &Value) -> PodState {
    let mut reason =
        text(pod, "/status/reason").filter(|s| !s.is_empty()).or_else(|| text(pod, "/status/phase")).unwrap_or_else(|| "Unknown".into());

    let init: Vec<&Value> = list(pod, "/status/initContainerStatuses").collect();
    let mut initializing = false;
    for (i, c) in init.iter().enumerate() {
        if i64_at(c, "/state/terminated/exitCode") == Some(0) {
            continue;
        }
        // Sidecars (restartPolicy Always) keep running and don't count as "still initializing".
        if c.pointer("/state/running").is_some() && is_true(c, "/started") {
            continue;
        }
        initializing = true;
        reason = if let Some(t) = c.pointer("/state/terminated") {
            match str_at(t, "/reason").filter(|s| !s.is_empty()) {
                Some(r) => format!("Init:{r}"),
                None => format!("Init:ExitCode:{}", i64_at(t, "/exitCode").unwrap_or(-1)),
            }
        } else {
            match str_at(c, "/state/waiting/reason").filter(|r| !r.is_empty() && *r != "PodInitializing") {
                Some(r) => format!("Init:{r}"),
                None => format!("Init:{i}/{}", init.len()),
            }
        };
        break;
    }

    let containers: Vec<&Value> = list(pod, "/status/containerStatuses").collect();
    let total = list(pod, "/spec/containers").count().max(containers.len());
    let mut ready = 0;
    let mut restarts = 0;
    let mut has_running = false;
    // Backwards like `kubectl get pods`. The reason of the first container overrides those of the others.
    for c in containers.iter().rev() {
        restarts += u64_at(c, "/restartCount").unwrap_or(0);
        let is_ready = is_true(c, "/ready");
        if is_ready {
            ready += 1;
        }
        if initializing {
            continue;
        }
        if let Some(r) = text(c, "/state/waiting/reason").filter(|s| !s.is_empty()) {
            reason = r;
        } else if let Some(t) = c.pointer("/state/terminated") {
            reason = text(t, "/reason")
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("ExitCode:{}", i64_at(t, "/exitCode").unwrap_or(-1)));
        } else if is_ready && c.pointer("/state/running").is_some() {
            has_running = true;
        }
    }
    if !initializing && reason == "Completed" && has_running {
        reason = if condition(pod, "Ready", "True").is_some() { "Running".into() } else { "NotReady".into() };
    }
    if pod.pointer("/metadata/deletionTimestamp").is_some() {
        reason = "Terminating".into();
    }
    PodState { severity: severity(&reason, ready == total), status: reason, ready: format!("{ready}/{total}"), restarts }
}

fn severity(status: &str, all_ready: bool) -> Severity {
    if status == "Running" && all_ready {
        Severity::Ok
    } else {
        reason_severity(status)
    }
}

/// How a state or reason (`Completed`, `CrashLoopBackOff` …) is colored, without knowing whether
/// all containers are ready.
fn reason_severity(reason: &str) -> Severity {
    match reason {
        "Completed" | "Succeeded" => Severity::Ok,
        "Running" | "Pending" | "ContainerCreating" | "PodInitializing" | "Terminating" | "NotReady" => Severity::Warn,
        // Init:0/1 only waits for the init containers. Init:Error and Init:CrashLoopBackOff are errors.
        s if s.strip_prefix("Init:").is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit())) => Severity::Warn,
        _ => Severity::Error,
    }
}

/// Derives the name of the Deployment or StatefulSet from the pod's owner.
fn owner_workload(pod: &Value) -> Option<String> {
    let owner = list(pod, "/metadata/ownerReferences").next()?;
    let name = text(owner, "/name")?;
    match str_at(owner, "/kind") {
        // ReplicaSets are named "<deployment>-<hash>".
        Some("ReplicaSet" | "ReplicationController") => Some(name.rsplit_once('-').map(|(base, _)| base.to_string()).unwrap_or(name)),
        _ => Some(name),
    }
}

fn pod_info(p: &Value) -> PodInfo {
    PodInfo {
        name: text(p, "/metadata/name").unwrap_or_default(),
        state: pod_state(p),
        created: text(p, "/metadata/creationTimestamp"),
        images: list(p, "/spec/containers").filter_map(|c| text(c, "/image")).collect(),
        workload: owner_workload(p),
    }
}

pub(crate) fn parse_pods(v: &Value) -> Vec<PodInfo> {
    let mut out: Vec<PodInfo> = items(v).map(pod_info).filter(|p| !p.name.is_empty()).collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

fn termination(t: &Value) -> Termination {
    Termination {
        reason: text(t, "/reason").filter(|r| !r.is_empty()).unwrap_or_else(|| "Terminated".into()),
        exit_code: i64_at(t, "/exitCode"),
        finished: text(t, "/finishedAt"),
        message: str_at(t, "/message").map(str::trim).filter(|m| !m.is_empty()).map(str::to_string),
    }
}

/// The state of a container for display, and how it is colored.
fn container_state(c: &Value) -> (String, Severity) {
    if c.pointer("/state/running").is_some() {
        ("running".into(), Severity::Ok)
    } else if let Some(w) = c.pointer("/state/waiting") {
        let reason = str_at(w, "/reason").unwrap_or("unknown");
        (format!("waiting: {reason}"), reason_severity(reason))
    } else if let Some(t) = c.pointer("/state/terminated") {
        let reason = termination(t).reason;
        (format!("terminated: {reason}"), reason_severity(&reason))
    } else {
        ("unknown".into(), Severity::Warn)
    }
}

/// A pod (output of `oc get pod NAME -o json`) with its containers, also those that haven't
/// started yet.
pub(crate) fn pod_detail(p: &Value) -> PodDetail {
    let containers = kube::containers(p)
        .map(|c| {
            let (state, severity) = c.status.map_or_else(|| ("not started yet".into(), Severity::Warn), container_state);
            ContainerDetail {
                name: c.name.to_string(),
                image: c.image().to_string(),
                init: c.init,
                ready: c.ready(),
                restarts: c.status.and_then(|s| u64_at(s, "/restartCount")).unwrap_or(0),
                state,
                severity,
                last: c.status_at("/lastState/terminated").map(termination),
            }
        })
        .collect();
    PodDetail { pod: pod_info(p), node: text(p, "/spec/nodeName"), containers }
}

/// Events, newest first, at most 40.
pub(crate) fn parse_events(v: &Value) -> Vec<EventInfo> {
    let mut out: Vec<EventInfo> = items(v)
        .map(|e| EventInfo {
            warning: str_at(e, "/type") == Some("Warning"),
            reason: text(e, "/reason").unwrap_or_default(),
            message: str_at(e, "/message").unwrap_or_default().trim().to_string(),
            count: u64_at(e, "/count").or_else(|| u64_at(e, "/series/count")).unwrap_or(1),
            time: text(e, "/lastTimestamp")
                .or_else(|| text(e, "/series/lastObservedTime"))
                .or_else(|| text(e, "/eventTime"))
                .or_else(|| text(e, "/metadata/creationTimestamp")),
        })
        .collect();
    out.sort_by(|a, b| b.time.cmp(&a.time));
    out.truncate(40);
    out
}

pub async fn pods(oc: &Oc, context: &str, namespace: &str) -> Result<Vec<PodInfo>, Error> {
    Ok(parse_pods(&kube::get_json(oc, context, namespace, &["pods"]).await?))
}

/// Deletes a pod. ocdeck doesn't wait for it to end, because that can take until the grace period runs out.
pub async fn delete_pod(oc: &Oc, pod: &PodContainer) -> Result<(), Error> {
    oc.run(&Oc::in_namespace(pod.context(), pod.namespace(), &["delete", "pod", pod.pod()], &["--wait=false"])).await.map(|_| ())
}

/// Details, events and diagnosis of a pod. If the events can't be read (for example without the
/// right to), their list stays empty.
pub async fn pod_report(oc: &Oc, pod: &PodContainer) -> Result<PodReport, Error> {
    let raw = kube::get_json(oc, pod.context(), pod.namespace(), &["pod", pod.pod()]).await?;
    let events = pod_events(oc, pod, str_at(&raw, "/metadata/uid")).await.unwrap_or_default();
    Ok(PodReport { pod: pod_detail(&raw), diagnosis: diagnose::pod(&raw, &events), events })
}

/// Events of a pod. With `uid`, only those of this pod, not those of an earlier pod with the same
/// name (StatefulSet pods keep their name after a restart).
async fn pod_events(oc: &Oc, pod: &PodContainer, uid: Option<&str>) -> Result<Vec<EventInfo>, Error> {
    let mut field = format!("--field-selector=involvedObject.kind=Pod,involvedObject.name={}", pod.pod());
    // The UID goes into the field selector. A comma or `=` in it would add another condition.
    if let Some(uid) = uid.filter(|u| !u.is_empty() && u.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')) {
        field.push_str(&format!(",involvedObject.uid={uid}"));
    }
    Ok(parse_events(&kube::get_json(oc, pod.context(), pod.namespace(), &["events", &field]).await?))
}

#[cfg(test)]
#[path = "../../tests/unit/cluster/pods.tests.rs"]
mod tests;
