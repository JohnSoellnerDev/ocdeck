//! Pods: ihr Zustand wie in `oc get pods`, ihre Container und ihre Ereignisse.

use serde::Serialize;
use serde_json::Value;

use super::diagnose::{self, Diagnosis};
use crate::{
    kube::{self, condition, i64_at, is_true, items, list, str_at, text, u64_at},
    oc::Oc,
    Error,
};

/// Wie die Oberfläche einen Zustand einfärbt.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Ok,
    Warn,
    Error,
}

/// Die Spalten STATUS, READY und RESTARTS von `oc get pods`.
#[derive(Debug, PartialEq, Serialize)]
pub struct PodState {
    /// Running, CrashLoopBackOff, Init:0/1 ...
    pub status: String,
    pub severity: Severity,
    /// Bereite Container von allen, etwa "1/2".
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
    /// Name des Deployments/StatefulSets, zu dem der Pod gehört.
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
    /// Lesbarer Zustand, z. B. "läuft" oder "wartet: CrashLoopBackOff".
    pub state: String,
    /// In Ordnung ist ein Container, der läuft oder regulär fertig ist.
    pub severity: Severity,
    /// Wie der vorherige Lauf dieses Containers endete.
    pub last: Option<Termination>,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct PodDetail {
    pub name: String,
    #[serde(flatten)]
    pub state: PodState,
    pub created: Option<String>,
    pub node: Option<String>,
    pub workload: Option<String>,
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
    let mut reason = text(pod, "/status/reason")
        .filter(|s| !s.is_empty())
        .or_else(|| text(pod, "/status/phase"))
        .unwrap_or_else(|| "Unknown".into());

    let init: Vec<&Value> = list(pod, "/status/initContainerStatuses").collect();
    let mut initializing = false;
    for (i, c) in init.iter().enumerate() {
        if i64_at(c, "/state/terminated/exitCode") == Some(0) {
            continue;
        }
        // Sidecars (restartPolicy Always) laufen dauerhaft weiter und zählen nicht als "noch am Initialisieren".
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
    // Rückwärts wie `kubectl get pods`: Der Grund des ersten Containers überschreibt die der übrigen.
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

/// Wie ein Zustand oder Grund (`Completed`, `CrashLoopBackOff` …) eingefärbt wird, ohne zu wissen,
/// ob alle Container bereit sind.
fn reason_severity(reason: &str) -> Severity {
    match reason {
        "Completed" | "Succeeded" => Severity::Ok,
        "Running" | "Pending" | "ContainerCreating" | "PodInitializing" | "Terminating" | "NotReady" => Severity::Warn,
        // Init:0/1 wartet nur auf die Init-Container; Init:Error und Init:CrashLoopBackOff sind Fehler.
        s if s.strip_prefix("Init:").is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit())) => Severity::Warn,
        _ => Severity::Error,
    }
}

/// Aus dem Besitzer des Pods den Namen des Deployments/StatefulSets ableiten.
fn owner_workload(pod: &Value) -> Option<String> {
    let owner = list(pod, "/metadata/ownerReferences").next()?;
    let name = text(owner, "/name")?;
    match str_at(owner, "/kind") {
        // ReplicaSets heißen "<deployment>-<hash>".
        Some("ReplicaSet" | "ReplicationController") => Some(name.rsplit_once('-').map(|(base, _)| base.to_string()).unwrap_or(name)),
        _ => Some(name),
    }
}

fn parse_pods(v: &Value) -> Vec<PodInfo> {
    let mut out: Vec<PodInfo> = items(v)
        .filter_map(|p| {
            Some(PodInfo {
                name: text(p, "/metadata/name")?,
                state: pod_state(p),
                created: text(p, "/metadata/creationTimestamp"),
                images: list(p, "/spec/containers").filter_map(|c| text(c, "/image")).collect(),
                workload: owner_workload(p),
            })
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

fn termination(t: &Value) -> Termination {
    Termination {
        reason: text(t, "/reason").filter(|r| !r.is_empty()).unwrap_or_else(|| "Beendet".into()),
        exit_code: i64_at(t, "/exitCode"),
        finished: text(t, "/finishedAt"),
        message: str_at(t, "/message").map(str::trim).filter(|m| !m.is_empty()).map(str::to_string),
    }
}

/// Der Zustand eines Containers zum Anzeigen und wie er eingefärbt wird.
fn container_state(c: &Value) -> (String, Severity) {
    if c.pointer("/state/running").is_some() {
        ("läuft".into(), Severity::Ok)
    } else if let Some(w) = c.pointer("/state/waiting") {
        let reason = str_at(w, "/reason").unwrap_or("unbekannt");
        (format!("wartet: {reason}"), reason_severity(reason))
    } else if let Some(t) = c.pointer("/state/terminated") {
        let reason = termination(t).reason;
        (format!("beendet: {reason}"), reason_severity(&reason))
    } else {
        ("unbekannt".into(), Severity::Warn)
    }
}

/// Ein Pod (Ausgabe von `oc get pod NAME -o json`) mit seinen Containern, auch denen, die noch nicht
/// gestartet sind.
fn pod_detail(p: &Value) -> PodDetail {
    let containers = kube::containers(p)
        .map(|c| {
            let (state, severity) = c.status.map_or_else(|| ("noch nicht gestartet".into(), Severity::Warn), container_state);
            ContainerDetail {
                name: c.name.to_string(),
                image: text(c.spec, "/image").unwrap_or_default(),
                init: c.init,
                ready: c.ready(),
                restarts: c.status.and_then(|s| u64_at(s, "/restartCount")).unwrap_or(0),
                state,
                severity,
                last: c.status.and_then(|s| s.pointer("/lastState/terminated")).map(termination),
            }
        })
        .collect();
    PodDetail {
        name: text(p, "/metadata/name").unwrap_or_default(),
        state: pod_state(p),
        created: text(p, "/metadata/creationTimestamp"),
        node: text(p, "/spec/nodeName"),
        workload: owner_workload(p),
        containers,
    }
}

/// Ereignisse, neueste zuerst, höchstens 40.
fn parse_events(v: &Value) -> Vec<EventInfo> {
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

/// Löscht einen Pod. Auf sein Ende wartet ocdeck nicht: Das kann bis zum Ablauf der Gnadenfrist dauern.
pub async fn delete_pod(oc: &Oc, context: &str, namespace: &str, name: &str) -> Result<(), Error> {
    oc.run(&Oc::in_namespace(context, namespace, &["delete", "pod", name], &["--wait=false"])).await.map(|_| ())
}

/// Details, Ereignisse und Diagnose eines Pods. Lassen sich die Ereignisse nicht lesen (etwa ohne
/// Recht dazu), bleibt deren Liste leer.
pub async fn pod_report(oc: &Oc, context: &str, namespace: &str, name: &str) -> Result<PodReport, Error> {
    let raw = kube::get_json(oc, context, namespace, &["pod", name]).await?;
    let events = pod_events(oc, context, namespace, name, str_at(&raw, "/metadata/uid")).await.unwrap_or_default();
    Ok(PodReport { pod: pod_detail(&raw), diagnosis: diagnose::pod(&raw, &events), events })
}

/// Ereignisse eines Pods. Mit `uid` nur die dieses Pods, nicht die eines gleichnamigen Vorgängers
/// (StatefulSet-Pods heißen nach einem Neustart wieder gleich).
async fn pod_events(oc: &Oc, context: &str, namespace: &str, name: &str, uid: Option<&str>) -> Result<Vec<EventInfo>, Error> {
    let mut field = format!("--field-selector=involvedObject.kind=Pod,involvedObject.name={name}");
    // Die UID steht im Field-Selector: Ein Komma oder `=` darin hängte eine weitere Bedingung an.
    if let Some(uid) = uid.filter(|u| !u.is_empty() && u.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')) {
        field.push_str(&format!(",involvedObject.uid={uid}"));
    }
    Ok(parse_events(&kube::get_json(oc, context, namespace, &["events", &field]).await?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn pod(status: Value) -> Value {
        json!({
            "metadata": {"name": "payment-api-7c9d8b6f4-x2kqp", "creationTimestamp": "2026-11-12T08:00:00Z",
                "ownerReferences": [{"kind": "ReplicaSet", "name": "payment-api-7c9d8b6f4"}]},
            "spec": {"containers": [{"name": "app", "image": "registry.example/payment-api:1.42.0"}]},
            "status": status
        })
    }

    fn only(pod: Value) -> PodInfo {
        parse_pods(&json!({"items": [pod]})).remove(0)
    }

    fn state(status: &str, severity: Severity, ready: &str, restarts: u64) -> PodState {
        PodState { status: status.into(), severity, ready: ready.into(), restarts }
    }

    #[test]
    fn a_healthy_pod_is_running_and_ok() {
        let p = only(pod(json!({"phase": "Running", "containerStatuses": [
            {"ready": true, "restartCount": 1, "state": {"running": {"startedAt": "x"}}}]})));
        assert_eq!(p.state, state("Running", Severity::Ok, "1/1", 1));
        // Die Oberfläche liest den Zustand als Felder des Pods.
        let wire = serde_json::to_value(&p).unwrap();
        assert_eq!((&wire["severity"], &wire["ready"]), (&json!("ok"), &json!("1/1")));
        assert_eq!(p.workload.as_deref(), Some("payment-api"));
        assert_eq!(p.images, vec!["registry.example/payment-api:1.42.0"]);
    }

    #[test]
    fn a_crash_looping_pod_shows_the_waiting_reason() {
        let p = only(pod(json!({"phase": "Running", "containerStatuses": [
            {"ready": false, "restartCount": 7, "state": {"waiting": {"reason": "CrashLoopBackOff"}}}]})));
        assert_eq!(p.state, state("CrashLoopBackOff", Severity::Error, "0/1", 7));
    }

    #[test]
    fn a_running_but_unready_pod_is_a_warning() {
        let p = only(pod(json!({"phase": "Running", "containerStatuses": [
            {"ready": false, "restartCount": 0, "state": {"running": {}}}]})));
        assert_eq!(p.state, state("Running", Severity::Warn, "0/1", 0));
    }

    #[test]
    fn init_containers_and_deletion_take_precedence() {
        let waiting_init = only(pod(json!({"phase": "Pending",
            "initContainerStatuses": [{"state": {"waiting": {"reason": "PodInitializing"}}}],
            "containerStatuses": [{"ready": false, "restartCount": 0, "state": {"waiting": {"reason": "PodInitializing"}}}]})));
        assert_eq!((waiting_init.state.status.as_str(), waiting_init.state.severity), ("Init:0/1", Severity::Warn));

        let failed_init = only(pod(json!({"phase": "Pending",
            "initContainerStatuses": [{"state": {"terminated": {"exitCode": 1, "reason": "Error"}}}]})));
        assert_eq!((failed_init.state.status.as_str(), failed_init.state.severity), ("Init:Error", Severity::Error));

        let mut deleting = pod(json!({"phase": "Running", "containerStatuses": [
            {"ready": true, "restartCount": 0, "state": {"running": {}}}]}));
        deleting["metadata"]["deletionTimestamp"] = json!("2026-11-12T09:00:00Z");
        assert_eq!(only(deleting).state.status, "Terminating");
    }

    #[test]
    fn a_stateful_set_pod_keeps_the_owner_name() {
        let mut p = pod(json!({"phase": "Running"}));
        p["metadata"]["ownerReferences"] = json!([{"kind": "StatefulSet", "name": "postgres"}]);
        assert_eq!(only(p).workload.as_deref(), Some("postgres"));
    }

    #[test]
    fn pod_detail_shows_how_the_last_run_ended() {
        let json = json!({
            "metadata": {"name": "notification-worker-56cbc59b6d-pcgwc", "creationTimestamp": "2026-11-13T10:00:00Z",
                "ownerReferences": [{"kind": "ReplicaSet", "name": "notification-worker-56cbc59b6d"}]},
            "spec": {"nodeName": "node-1",
                "initContainers": [{"name": "migrate", "image": "migrate:1"}],
                "containers": [{"name": "worker", "image": "registry.example/worker:0.9.1"}]},
            "status": {"phase": "Running",
                "initContainerStatuses": [{"name": "migrate", "ready": true, "restartCount": 0,
                    "state": {"terminated": {"exitCode": 0, "reason": "Completed"}}}],
                "containerStatuses": [{"name": "worker", "ready": false, "restartCount": 7,
                    "state": {"waiting": {"reason": "CrashLoopBackOff"}},
                    "lastState": {"terminated": {"exitCode": 1, "reason": "Error", "finishedAt": "2026-11-13T11:40:57Z",
                        "message": " SMTP_HOST fehlt\n"}}}]}
        });
        let d = pod_detail(&json);
        assert_eq!(d.state, state("CrashLoopBackOff", Severity::Error, "0/1", 7));
        assert_eq!(d.node.as_deref(), Some("node-1"));
        assert_eq!(d.containers.len(), 2);
        let migrate = &d.containers[0];
        assert!(migrate.init);
        assert_eq!((migrate.state.as_str(), migrate.severity), ("beendet: Completed", Severity::Ok));
        let worker = &d.containers[1];
        assert_eq!((worker.state.as_str(), worker.severity), ("wartet: CrashLoopBackOff", Severity::Error));
        let last = worker.last.as_ref().unwrap();
        assert_eq!((last.reason.as_str(), last.exit_code, last.message.as_deref()), ("Error", Some(1), Some("SMTP_HOST fehlt")));
    }

    #[test]
    fn events_come_newest_first() {
        let json = json!({"items": [
            {"type": "Normal", "reason": "Started", "message": "Container started", "count": 1, "lastTimestamp": "2026-11-13T11:40:57Z"},
            {"type": "Warning", "reason": "BackOff", "message": "Back-off restarting failed container", "count": 12,
                "lastTimestamp": "2026-11-13T11:45:00Z"},
            {"type": "Normal", "reason": "Scheduled", "message": "ok", "eventTime": "2026-11-13T10:00:00.000000Z"}
        ]});
        let e = parse_events(&json);
        assert_eq!(e.iter().map(|x| x.reason.as_str()).collect::<Vec<_>>(), vec!["BackOff", "Started", "Scheduled"]);
        assert!(e[0].warning && e[0].count == 12 && e[2].count == 1);
    }
}
