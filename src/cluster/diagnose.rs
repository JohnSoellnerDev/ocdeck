//! Why doesn't the pod run? The likely cause in one sentence, from the state of a pod and its
//! events.
//!
//! The rules cover the common cases, like an image that can't be pulled, a missing Secret or
//! ConfigMap, a crash, too little memory, failing probes, no room in the cluster, a stuck volume
//! or a used-up quota. If no rule fits, there is no diagnosis, and the UI shows only state and
//! events.

use serde::Serialize;
use serde_json::Value;

use super::pods::EventInfo;
use crate::kube::{self, condition, i64_at, list, str_at, Container, PortRef};

#[derive(Debug, PartialEq, Serialize)]
pub struct Diagnosis {
    /// What is wrong.
    pub cause: String,
    /// What helps, if that doesn't already follow from the cause.
    pub hint: Option<String>,
    /// The cluster's message, if the cause doesn't already repeat it.
    pub detail: Option<String>,
    /// Container whose last log lines likely show the reason.
    pub logs: Option<LogsRef>,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct LogsRef {
    pub container: String,
    /// The run before the last restart instead of the current one.
    pub previous: bool,
}

impl Diagnosis {
    fn new(cause: impl Into<String>) -> Self {
        Self { cause: cause.into(), hint: None, detail: None, logs: None }
    }

    fn hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    fn detail(mut self, detail: &str) -> Self {
        let detail = detail.trim();
        self.detail = (!detail.is_empty()).then(|| detail.to_string());
        self
    }

    fn logs(mut self, container: &str, previous: bool) -> Self {
        self.logs = Some(LogsRef { container: container.to_string(), previous });
        self
    }
}

/// Diagnosis for a pod (`oc get pod NAME -o json`). `events` are its events, newest first.
pub fn pod(pod: &Value, events: &[EventInfo]) -> Option<Diagnosis> {
    if pod.pointer("/metadata/deletionTimestamp").is_some() {
        return None;
    }
    evicted(pod)
        .or_else(|| unschedulable(pod, events))
        .or_else(|| containers(pod, events))
        .or_else(|| creating(pod, events))
        .or_else(|| not_ready(pod, events))
}

/// Why a Deployment can't create pods. Then there is no pod to see it on. The reason is in the
/// Deployment's `ReplicaFailure` condition.
pub fn workload(w: &Value) -> Option<Diagnosis> {
    let failure = condition(w, "ReplicaFailure", "True")?;
    let message = str_at(failure, "/message").unwrap_or_default();
    if let Some((_, rest)) = message.split_once("exceeded quota: ") {
        // "pods "x-1" is forbidden: exceeded quota: compute, requested: limits.memory=1Gi, used: …, limited: …"
        let (quota, usage) = rest.split_once(", ").unwrap_or((rest, ""));
        return Some(Diagnosis::new(format!("The namespace's quota “{quota}” blocks new pods.")).detail(usage));
    }
    if message.contains("must specify") {
        return Some(Diagnosis::new("The namespace's quota requires resource settings the pods don't have.").detail(message));
    }
    Some(Diagnosis::new("New pods can't be created.").detail(message))
}

fn evicted(pod: &Value) -> Option<Diagnosis> {
    if str_at(pod, "/status/reason")? != "Evicted" {
        return None;
    }
    let d = Diagnosis::new("The node evicted the pod.").detail(str_at(pod, "/status/message").unwrap_or_default());
    let replaced = list(pod, "/metadata/ownerReferences").next().is_some();
    Some(if replaced { d.hint("A new pod replaces it. You can delete this one.") } else { d })
}

fn unschedulable(pod: &Value, events: &[EventInfo]) -> Option<Diagnosis> {
    let unscheduled = condition(pod, "PodScheduled", "False")?;
    let message =
        str_at(unscheduled, "/message").or_else(|| newest(events, "FailedScheduling").map(|e| e.message.as_str())).unwrap_or_default();
    let lower = message.to_lowercase();
    let (memory, cpu) = (lower.contains("insufficient memory"), lower.contains("insufficient cpu"));
    if memory || cpu {
        let what = match (memory, cpu) {
            (true, true) => "memory and CPU",
            (true, false) => "memory",
            _ => "CPU",
        };
        let mut asked = Vec::new();
        if memory {
            asked.extend(requests(pod, "memory").map(|m| format!("{m} of memory")));
        }
        if cpu {
            asked.extend(requests(pod, "cpu").map(|c| format!("{c} CPU")));
        }
        let cause = if asked.is_empty() {
            format!("No node has enough free {what} for the pod.")
        } else {
            format!("No node has enough free {what}. The pod requests {}.", asked.join(" and "))
        };
        return Some(Diagnosis::new(cause).hint("Request less (resources.requests) or wait until room frees up."));
    }
    let cause = if let Some(claim) = between(message, "persistentvolumeclaim \"", "\" not found") {
        format!("The volume “{claim}” (PVC) doesn't exist.")
    } else if lower.contains("unbound immediate persistentvolumeclaims") {
        "The pod's volume (PVC) is not provisioned yet.".to_string()
    } else if lower.contains("node affinity") || lower.contains("node selector") {
        "No node matches the pod's nodeSelector or affinity.".to_string()
    } else if lower.contains("taint") {
        "The nodes have taints the pod doesn't tolerate.".to_string()
    } else {
        return Some(Diagnosis::new("The cluster finds no node for the pod.").detail(message));
    };
    Some(Diagnosis::new(cause))
}

/// "The container “app”" or "The init container “migrate”".
fn subject(c: &Container) -> String {
    if c.init {
        format!("The init container “{}”", c.name)
    } else {
        format!("The container “{}”", c.name)
    }
}

/// Init containers in order, then the others. The first one with a problem counts.
fn containers(pod: &Value, events: &[EventInfo]) -> Option<Diagnosis> {
    kube::containers(pod).find_map(|c| container(&c, events))
}

fn container(c: &Container, events: &[EventInfo]) -> Option<Diagnosis> {
    if let Some(waiting) = c.status_at("/state/waiting") {
        let message = str_at(waiting, "/message").unwrap_or_default();
        return match str_at(waiting, "/reason").unwrap_or_default() {
            "ErrImagePull" | "ImagePullBackOff" => Some(image(c, message, events)),
            "InvalidImageName" => Some(Diagnosis::new(format!("The image name “{}” is invalid.", c.image()))),
            "CreateContainerConfigError" => Some(config(c, message)),
            "CreateContainerError" | "RunContainerError" => Some(start_error(c, message)),
            "CrashLoopBackOff" => Some(crash(c, events)),
            // ContainerCreating, PodInitializing. `creating` sorts that out, or it takes a while.
            _ => None,
        };
    }
    if let Some(t) = c.status_at("/state/terminated") {
        let failed = i64_at(t, "/exitCode").is_some_and(|code| code != 0);
        return failed.then(|| crash(c, events));
    }
    if c.init && !c.is_sidecar() && c.running() {
        return Some(Diagnosis::new(format!("The pod waits for the init container “{}”.", c.name)).logs(c.name, false));
    }
    None
}

fn image(c: &Container, waiting: &str, events: &[EventInfo]) -> Diagnosis {
    let image = c.image();
    // With ImagePullBackOff the state only says "Back-off pulling image". The event before it names the reason.
    let message = events
        .iter()
        .find(|e| e.reason == "Failed" && e.message.contains(image) && !e.message.contains("Back-off"))
        .map(|e| e.message.as_str())
        .unwrap_or(waiting);
    let lower = message.to_lowercase();
    if has_any(&lower, &["manifest unknown", "not found", "name unknown"]) {
        Diagnosis::new(format!("The image “{image}” doesn't exist."))
    } else if has_any(&lower, &["unauthorized", "authentication required", "403 forbidden"]) {
        Diagnosis::new(format!("No access to the image “{image}”.")).hint("The pull secret is missing or doesn't apply to this registry.")
    } else if has_any(&lower, &["denied", "may require"]) {
        Diagnosis::new(format!("The image “{image}” doesn't exist, or there is no access to it."))
    } else if has_any(&lower, &["no such host", "i/o timeout", "connection refused", "dial tcp", "handshake timeout"]) {
        Diagnosis::new(format!("The registry of “{image}” can't be reached.")).detail(message)
    } else {
        Diagnosis::new(format!("The image “{image}” can't be pulled.")).detail(message)
    }
}

fn config(c: &Container, message: &str) -> Diagnosis {
    if let Some(name) = between(message, "secret \"", "\" not found") {
        return Diagnosis::new(format!("The Secret “{name}” is missing."));
    }
    if let Some(name) = between(message, "configmap \"", "\" not found") {
        return Diagnosis::new(format!("The ConfigMap “{name}” is missing."));
    }
    // "couldn't find key password in Secret orders-dev/invoice-db"
    if let Some((key, place)) = message.strip_prefix("couldn't find key ").and_then(|r| r.split_once(" in ")) {
        let (kind, full) = place.split_once(' ').unwrap_or((place, ""));
        let name = full.rsplit('/').next().unwrap_or(full).trim();
        match kind {
            "Secret" => return Diagnosis::new(format!("The Secret “{name}” has no key “{key}”.")),
            "ConfigMap" => return Diagnosis::new(format!("The ConfigMap “{name}” has no key “{key}”.")),
            _ => {}
        }
    }
    if message.contains("runAsNonRoot") {
        return Diagnosis::new("The image runs as root, but the pod requires runAsNonRoot.");
    }
    Diagnosis::new(format!("{} can't be set up.", subject(c))).detail(message)
}

fn start_error(c: &Container, message: &str) -> Diagnosis {
    let lower = message.to_lowercase();
    if has_any(&lower, &["executable file not found", "no such file or directory"]) {
        Diagnosis::new(format!("{} can't find its start command.", subject(c))).detail(message)
    } else {
        Diagnosis::new(format!("{} can't be started.", subject(c))).detail(message)
    }
}

/// The container ends and is restarted.
fn crash(c: &Container, events: &[EventInfo]) -> Diagnosis {
    // If it waits for the restart, the end is in the previous run. If it has ended only now, in the current one.
    let (ended, previous) = match c.status_at("/state/terminated") {
        Some(t) => (Some(t), false),
        None => (c.status_at("/lastState/terminated"), true),
    };
    let subject = subject(c);
    let Some(t) = ended else {
        return Diagnosis::new(format!("{subject} keeps restarting.")).logs(c.name, previous);
    };
    let reason = str_at(t, "/reason").unwrap_or_default();
    let code = i64_at(t, "/exitCode");
    if reason == "OOMKilled" {
        let cause = match limit(c, "memory") {
            Some(l) => format!("Out of memory. {subject} was killed at its limit of {l} (OOMKilled)."),
            None => format!("Out of memory. {subject} was killed (OOMKilled)."),
        };
        return Diagnosis::new(cause).hint("Raise the limit or lower the memory use.");
    }
    if matches!(reason, "StartError" | "ContainerCannotRun") {
        return start_error(c, str_at(t, "/message").unwrap_or_default());
    }
    // A failing probe stops the container from outside, with SIGTERM (143) or SIGKILL (137).
    if matches!(code, Some(137 | 143)) {
        if let Some(d) = killed_by_probe(c, events) {
            return d;
        }
    }
    let cause = match code {
        Some(0) => format!("{subject} exits without an error but should keep running."),
        Some(126) => format!("{subject} can't run its start command (exit code 126)."),
        Some(127) => format!("{subject} can't find its start command (exit code 127)."),
        Some(137) => format!("{subject} was killed (exit code 137)."),
        Some(n) => format!("{subject} crashes (exit code {n})."),
        None => format!("{subject} crashes."),
    };
    let d = Diagnosis::new(cause).logs(c.name, previous);
    // If no probe stopped the container, SIGKILL mostly comes from the OOM killer at the limit.
    match (code, limit(c, "memory")) {
        (Some(137), Some(l)) => d.hint(format!(
            "Probably out of memory. The cluster kills the container at the limit of {l}, but doesn't always report that as OOMKilled."
        )),
        _ => d,
    }
}

fn killed_by_probe(c: &Container, events: &[EventInfo]) -> Option<Diagnosis> {
    for (kind, field, label) in [("Liveness", "livenessProbe", "liveness probe"), ("Startup", "startupProbe", "startup probe")] {
        let prefix = format!("{kind} probe failed");
        let Some(e) = events.iter().find(|e| e.reason == "Unhealthy" && e.message.starts_with(&prefix)) else { continue };
        let why = probe_failure(&e.message);
        let target = c.spec.get(field).and_then(probe_target).map(|t| format!(" ({t})")).unwrap_or_default();
        let restart = format!("OpenShift restarts “{}” because of this.", c.name);
        let slow = matches!(why.as_str(), "connection refused" | "a timeout");
        let hint =
            if slow { format!("{restart} If the app needs longer to start, give it more time with a startupProbe.") } else { restart };
        return Some(Diagnosis::new(format!("The {label}{target} fails with {why}.")).hint(hint).logs(c.name, true));
    }
    None
}

/// A container is stuck while being created, mostly on a volume.
fn creating(pod: &Value, events: &[EventInfo]) -> Option<Diagnosis> {
    let stuck = kube::containers(pod).any(|c| c.status_at("/state/waiting/reason").and_then(Value::as_str) == Some("ContainerCreating"));
    if !stuck {
        return None;
    }
    // A volume that was missing for a moment at the start is done once things moved on after it (image being pulled and so on).
    let progress = events.iter().position(|e| matches!(e.reason.as_str(), "Pulling" | "Pulled" | "Created" | "Started"));
    let failed = events.iter().position(|e| e.reason == "FailedMount" || e.reason == "FailedAttachVolume");
    if let Some(e) = failed.filter(|f| progress.is_none_or(|p| p > *f)).map(|f| &events[f]) {
        let volume = between(&e.message, "for volume \"", "\"").map(|v| format!(" “{v}”")).unwrap_or_default();
        let missing = between(&e.message, "secret \"", "\" not found")
            .map(|s| format!("The Secret “{s}” is missing."))
            .or_else(|| between(&e.message, "configmap \"", "\" not found").map(|m| format!("The ConfigMap “{m}” is missing.")));
        return Some(match missing {
            Some(missing) => Diagnosis::new(format!("The volume{volume} can't be mounted. {missing}")),
            None => Diagnosis::new(format!("The volume{volume} can't be mounted.")).detail(&e.message),
        });
    }
    newest(events, "FailedCreatePodSandBox").map(|e| Diagnosis::new("The network for the pod can't be set up.").detail(&e.message))
}

/// The container runs but is not ready.
fn not_ready(pod: &Value, events: &[EventInfo]) -> Option<Diagnosis> {
    let c = kube::containers(pod).find(|c| !c.init && c.running() && !c.ready())?;
    let e = events.iter().find(|e| e.reason == "Unhealthy" && e.message.starts_with("Readiness probe failed"))?;
    let target = c.spec.get("readinessProbe").and_then(probe_target).map(|t| format!(" ({t})")).unwrap_or_default();
    Some(
        Diagnosis::new(format!("The readiness probe{target} fails with {}.", probe_failure(&e.message)))
            .hint("While it fails, the pod gets no requests.")
            .logs(c.name, false),
    )
}

/// What a probe checks, for example "GET /ready on port 8080".
fn probe_target(probe: &Value) -> Option<String> {
    let port = |v: &Value| PortRef::at(v, "/port").map_or_else(|| "?".into(), |p| p.to_string());
    if let Some(h) = probe.get("httpGet") {
        return Some(format!("GET {} on port {}", str_at(h, "/path").unwrap_or("/"), port(h)));
    }
    if let Some(t) = probe.get("tcpSocket") {
        return Some(format!("TCP on port {}", port(t)));
    }
    if let Some(g) = probe.get("grpc") {
        return Some(format!("gRPC on port {}", port(g)));
    }
    let command: Vec<&str> = list(probe, "/exec/command").filter_map(Value::as_str).collect();
    (!command.is_empty()).then(|| format!("command “{}”", shorten(&command.join(" "), 60)))
}

/// The reason from "Readiness probe failed: …", kept short.
fn probe_failure(message: &str) -> String {
    let rest = message.split_once("probe failed:").map(|(_, r)| r.trim()).unwrap_or(message);
    let lower = rest.to_lowercase();
    if let Some(code) = lower.split_once("statuscode: ").map(|(_, c)| c.chars().take_while(char::is_ascii_digit).collect::<String>()) {
        if !code.is_empty() {
            return format!("status {code}");
        }
    }
    if lower.contains("connection refused") {
        return "connection refused".into();
    }
    if has_any(&lower, &["context deadline exceeded", "timeout", "timed out"]) {
        return "a timeout".into();
    }
    shorten(rest.lines().next().unwrap_or_default(), 120)
}

/// Requested amount of a resource. With several containers, all of them joined with +.
fn requests(pod: &Value, resource: &str) -> Option<String> {
    let values: Vec<String> = list(pod, "/spec/containers").filter_map(|c| quantity(c, "requests", resource)).collect();
    (!values.is_empty()).then(|| values.join(" + "))
}

fn limit(c: &Container, resource: &str) -> Option<String> {
    quantity(c.spec, "limits", resource)
}

fn quantity(container: &Value, kind: &str, resource: &str) -> Option<String> {
    match container.pointer(&format!("/resources/{kind}/{resource}"))? {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn newest<'a>(events: &'a [EventInfo], reason: &str) -> Option<&'a EventInfo> {
    events.iter().find(|e| e.reason == reason)
}

fn has_any(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|n| haystack.contains(n))
}

/// The text between `start` and the next `end`.
fn between<'a>(s: &'a str, start: &str, end: &str) -> Option<&'a str> {
    let rest = &s[s.find(start)? + start.len()..];
    let value = &rest[..rest.find(end)?];
    (!value.is_empty()).then_some(value)
}

fn shorten(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((cut, _)) => format!("{}…", s[..cut].trim_end()),
        None => s.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn event(reason: &str, message: &str) -> EventInfo {
        EventInfo { warning: true, reason: reason.into(), message: message.into(), count: 1, time: None }
    }

    /// A pod with one container "app". `status` is the state of this container.
    fn pod_with(spec: Value, status: Value) -> Value {
        let mut spec = spec;
        spec["name"] = json!("app");
        let mut status = status;
        status["name"] = json!("app");
        json!({
            "metadata": {"name": "orders-api-1", "ownerReferences": [{"kind": "ReplicaSet", "name": "orders-api-7c9"}]},
            "spec": {"containers": [spec]},
            "status": {"phase": "Running", "containerStatuses": [status]}
        })
    }

    fn cause(pod: &Value, events: &[EventInfo]) -> String {
        super::pod(pod, events).map(|d| d.cause).unwrap_or_default()
    }

    #[test]
    fn a_healthy_pod_has_no_diagnosis() {
        let p = pod_with(
            json!({"image": "x"}),
            json!({"ready": true, "state": {"running": {}},
            "lastState": {"terminated": {"reason": "OOMKilled", "exitCode": 137}}}),
        );
        assert_eq!(super::pod(&p, &[event("Unhealthy", "Readiness probe failed: HTTP probe failed with statuscode: 503")]), None);
        let mut leaving = pod_with(json!({}), json!({"ready": false, "state": {"waiting": {"reason": "CrashLoopBackOff"}}}));
        leaving["metadata"]["deletionTimestamp"] = json!("2026-12-02T10:00:00Z");
        assert_eq!(super::pod(&leaving, &[]), None);
    }

    #[test]
    fn a_missing_image_is_named() {
        let p = pod_with(
            json!({"image": "hashicorp/http-echo:9.9.9"}),
            json!({"ready": false, "state": {"waiting": {"reason": "ImagePullBackOff", "message": "Back-off pulling image \"hashicorp/http-echo:9.9.9\""}}}),
        );
        let events = [
            event("Failed", "Error: ImagePullBackOff"),
            event("Failed", "Failed to pull image \"hashicorp/http-echo:9.9.9\": rpc error: code = NotFound desc = failed to pull and unpack image \"docker.io/hashicorp/http-echo:9.9.9\": failed to resolve reference \"docker.io/hashicorp/http-echo:9.9.9\": docker.io/hashicorp/http-echo:9.9.9: not found"),
        ];
        assert_eq!(cause(&p, &events), "The image “hashicorp/http-echo:9.9.9” doesn't exist.");

        let denied = [event("Failed", "Failed to pull image \"registry.example/app:1\": unauthorized: authentication required")];
        let p = pod_with(json!({"image": "registry.example/app:1"}), json!({"state": {"waiting": {"reason": "ErrImagePull"}}}));
        let d = super::pod(&p, &denied).unwrap();
        assert_eq!(d.cause, "No access to the image “registry.example/app:1”.");
        assert!(d.hint.unwrap().contains("pull secret"));

        let offline = [event("Failed", "Failed to pull image \"registry.example/app:1\": dial tcp: lookup registry.example: no such host")];
        assert_eq!(cause(&p, &offline), "The registry of “registry.example/app:1” can't be reached.");
    }

    #[test]
    fn missing_config_is_named() {
        let waiting = |message: &str| {
            pod_with(json!({}), json!({"state": {"waiting": {"reason": "CreateContainerConfigError", "message": message}}}))
        };
        assert_eq!(cause(&waiting("secret \"invoice-db\" not found"), &[]), "The Secret “invoice-db” is missing.");
        assert_eq!(cause(&waiting("configmap \"invoice-config\" not found"), &[]), "The ConfigMap “invoice-config” is missing.");
        assert_eq!(
            cause(&waiting("couldn't find key password in Secret orders-dev/invoice-db"), &[]),
            "The Secret “invoice-db” has no key “password”."
        );
        let other = super::pod(&waiting("something new"), &[]).unwrap();
        assert_eq!(other.cause, "The container “app” can't be set up.");
        assert_eq!(other.detail.as_deref(), Some("something new"));
    }

    #[test]
    fn a_crash_points_to_the_logs_of_the_last_run() {
        let p = pod_with(
            json!({}),
            json!({"ready": false, "restartCount": 7, "state": {"waiting": {"reason": "CrashLoopBackOff"}},
            "lastState": {"terminated": {"reason": "Error", "exitCode": 1}}}),
        );
        let d = super::pod(&p, &[]).unwrap();
        assert_eq!(d.cause, "The container “app” crashes (exit code 1).");
        assert_eq!(d.logs, Some(LogsRef { container: "app".into(), previous: true }));

        let just_ended = pod_with(json!({}), json!({"state": {"terminated": {"reason": "Error", "exitCode": 127}}}));
        let d = super::pod(&just_ended, &[]).unwrap();
        assert_eq!(d.cause, "The container “app” can't find its start command (exit code 127).");
        assert_eq!(d.logs, Some(LogsRef { container: "app".into(), previous: false }));
    }

    #[test]
    fn out_of_memory_names_the_limit() {
        let p = pod_with(
            json!({"resources": {"limits": {"memory": "16Mi"}}}),
            json!({"state": {"waiting": {"reason": "CrashLoopBackOff"}}, "lastState": {"terminated": {"reason": "OOMKilled", "exitCode": 137}}}),
        );
        let d = super::pod(&p, &[]).unwrap();
        assert_eq!(d.cause, "Out of memory. The container “app” was killed at its limit of 16Mi (OOMKilled).");
        assert_eq!(d.logs, None);

        // If the cluster only reports the exit code, memory stays a guess.
        let unreported = pod_with(
            json!({"resources": {"limits": {"memory": "16Mi"}}}),
            json!({"state": {"terminated": {"reason": "Error", "exitCode": 137}}}),
        );
        let d = super::pod(&unreported, &[]).unwrap();
        assert_eq!(d.cause, "The container “app” was killed (exit code 137).");
        assert!(
            d.hint
                .as_deref()
                .is_some_and(|h| h.starts_with("Probably out of memory. The cluster kills the container at the limit of 16Mi")),
            "{:?}",
            d.hint
        );
        assert_eq!(d.logs, Some(LogsRef { container: "app".into(), previous: false }));
    }

    #[test]
    fn a_failing_liveness_probe_explains_the_restarts() {
        let p = pod_with(
            json!({"livenessProbe": {"httpGet": {"path": "/actuator/health/liveness", "port": 8080}}}),
            json!({"state": {"waiting": {"reason": "CrashLoopBackOff"}}, "lastState": {"terminated": {"reason": "Error", "exitCode": 137}}}),
        );
        let events = [
            event("Killing", "Container app failed liveness probe, will be restarted"),
            event("Unhealthy", "Liveness probe failed: Get \"http://10.244.0.9:8080/actuator/health/liveness\": dial tcp 10.244.0.9:8080: connect: connection refused"),
        ];
        let d = super::pod(&p, &events).unwrap();
        assert_eq!(d.cause, "The liveness probe (GET /actuator/health/liveness on port 8080) fails with connection refused.");
        assert!(d.hint.unwrap().starts_with("OpenShift restarts “app” because of this. If the app needs longer"));
        // Without an event about the probe it stays an ordinary crash.
        assert_eq!(cause(&p, &[]), "The container “app” was killed (exit code 137).");
    }

    #[test]
    fn a_failing_readiness_probe_is_why_no_traffic_arrives() {
        let p = pod_with(
            json!({"readinessProbe": {"httpGet": {"path": "/ready", "port": "http"}}}),
            json!({"ready": false, "state": {"running": {}}}),
        );
        let d = super::pod(&p, &[event("Unhealthy", "Readiness probe failed: HTTP probe failed with statuscode: 503")]).unwrap();
        assert_eq!(d.cause, "The readiness probe (GET /ready on port http) fails with status 503.");
        assert_eq!(d.hint.as_deref(), Some("While it fails, the pod gets no requests."));
        // Without an event there is nothing to say. The container may still be starting.
        assert_eq!(super::pod(&p, &[]), None);
    }

    #[test]
    fn a_pod_without_a_node_says_what_is_missing() {
        let mut p = pod_with(json!({"resources": {"requests": {"memory": "64Gi"}}}), json!({}));
        p["status"] = json!({"phase": "Pending", "conditions": [{"type": "PodScheduled", "status": "False", "reason": "Unschedulable",
            "message": "0/1 nodes are available: 1 Insufficient memory. preemption: 0/1 nodes are available: 1 No preemption victims found for incoming pod."}]});
        let d = super::pod(&p, &[]).unwrap();
        assert_eq!(d.cause, "No node has enough free memory. The pod requests 64Gi of memory.");

        p["status"]["conditions"][0]["message"] = json!("0/3 nodes are available: 3 node(s) didn't match Pod's node affinity/selector.");
        assert_eq!(cause(&p, &[]), "No node matches the pod's nodeSelector or affinity.");
        p["status"]["conditions"][0]["message"] = json!("0/1 nodes are available: persistentvolumeclaim \"data\" not found.");
        assert_eq!(cause(&p, &[]), "The volume “data” (PVC) doesn't exist.");
        p["status"]["conditions"][0]["message"] = json!("0/1 nodes are available: persistentvolumeclaim \"data\" is being deleted.");
        assert_eq!(cause(&p, &[]), "The cluster finds no node for the pod.");
    }

    #[test]
    fn a_failed_init_container_comes_first() {
        let p = json!({
            "metadata": {"name": "orders-api-1"},
            "spec": {"initContainers": [{"name": "migrate"}], "containers": [{"name": "app"}]},
            "status": {"phase": "Pending",
                "initContainerStatuses": [{"name": "migrate", "state": {"waiting": {"reason": "CrashLoopBackOff"}},
                    "lastState": {"terminated": {"reason": "Error", "exitCode": 3}}}],
                "containerStatuses": [{"name": "app", "state": {"waiting": {"reason": "PodInitializing"}}}]}
        });
        assert_eq!(cause(&p, &[]), "The init container “migrate” crashes (exit code 3).");

        let mut waiting = p.clone();
        waiting["status"]["initContainerStatuses"][0] = json!({"name": "migrate", "state": {"running": {}}});
        let d = super::pod(&waiting, &[]).unwrap();
        assert_eq!(d.cause, "The pod waits for the init container “migrate”.");
        assert_eq!(d.logs, Some(LogsRef { container: "migrate".into(), previous: false }));

        // A sidecar keeps running and holds nothing up.
        waiting["spec"]["initContainers"][0]["restartPolicy"] = json!("Always");
        waiting["status"]["containerStatuses"][0] = json!({"name": "app", "ready": true, "state": {"running": {}}});
        assert_eq!(super::pod(&waiting, &[]), None);
    }

    #[test]
    fn a_volume_that_cannot_be_mounted_is_named() {
        let p = pod_with(json!({}), json!({"state": {"waiting": {"reason": "ContainerCreating"}}}));
        let events = [event("FailedMount", "MountVolume.SetUp failed for volume \"certs\" : secret \"payment-tls\" not found")];
        assert_eq!(cause(&p, &events), "The volume “certs” can't be mounted. The Secret “payment-tls” is missing.");
        assert_eq!(super::pod(&p, &[]), None);
        // After that the image is already being pulled, so the mount error is over.
        let later = [event("Pulling", "Pulling image \"app:1\""), events[0].clone()];
        assert_eq!(super::pod(&p, &later), None);
    }

    #[test]
    fn an_evicted_pod_can_go() {
        let mut p = pod_with(json!({}), json!({}));
        p["status"] = json!({"phase": "Failed", "reason": "Evicted", "message": "The node was low on resource: memory."});
        let d = super::pod(&p, &[]).unwrap();
        assert_eq!(d.cause, "The node evicted the pod.");
        assert_eq!(d.detail.as_deref(), Some("The node was low on resource: memory."));
        assert!(d.hint.is_some());
    }

    #[test]
    fn a_deployment_without_pods_names_the_quota() {
        let w = json!({"status": {"conditions": [
            {"type": "Available", "status": "False"},
            {"type": "ReplicaFailure", "status": "True", "reason": "FailedCreate",
             "message": "pods \"batch-export-7d9f8c-x2\" is forbidden: exceeded quota: no-besteffort, requested: pods=1, used: pods=0, limited: pods=0"}
        ]}});
        let d = workload(&w).unwrap();
        assert_eq!(d.cause, "The namespace's quota “no-besteffort” blocks new pods.");
        assert_eq!(d.detail.as_deref(), Some("requested: pods=1, used: pods=0, limited: pods=0"));
        assert_eq!(workload(&json!({"status": {"conditions": [{"type": "Available", "status": "True"}]}})), None);
    }

    #[test]
    fn probe_texts_stay_short() {
        assert_eq!(probe_failure("Liveness probe failed: Get \"http://x/health\": context deadline exceeded (Client.Timeout exceeded while awaiting headers)"), "a timeout");
        assert_eq!(probe_target(&json!({"exec": {"command": ["cat", "/tmp/ready"]}})).unwrap(), "command “cat /tmp/ready”");
        assert_eq!(probe_target(&json!({"tcpSocket": {"port": 5432}})).unwrap(), "TCP on port 5432");
        assert_eq!(shorten("abcdef", 3), "abc…");
        assert_eq!(between("secret \"x\" not found", "secret \"", "\""), Some("x"));
    }
}
