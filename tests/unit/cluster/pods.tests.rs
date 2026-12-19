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
    // The UI reads the state as fields of the pod.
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
                    "message": " SMTP_HOST missing\n"}}}]}
    });
    let d = pod_detail(&json);
    assert_eq!(d.pod.state, state("CrashLoopBackOff", Severity::Error, "0/1", 7));
    assert_eq!(d.node.as_deref(), Some("node-1"));
    assert_eq!(d.containers.len(), 2);
    let migrate = &d.containers[0];
    assert!(migrate.init);
    assert_eq!((migrate.state.as_str(), migrate.severity), ("terminated: Completed", Severity::Ok));
    let worker = &d.containers[1];
    assert_eq!((worker.state.as_str(), worker.severity), ("waiting: CrashLoopBackOff", Severity::Error));
    let last = worker.last.as_ref().unwrap();
    assert_eq!((last.reason.as_str(), last.exit_code, last.message.as_deref()), ("Error", Some(1), Some("SMTP_HOST missing")));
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
