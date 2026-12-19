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
    let waiting =
        |message: &str| pod_with(json!({}), json!({"state": {"waiting": {"reason": "CreateContainerConfigError", "message": message}}}));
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
        d.hint.as_deref().is_some_and(|h| h.starts_with("Probably out of memory. The cluster kills the container at the limit of 16Mi")),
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
    assert_eq!(
        probe_failure(
            "Liveness probe failed: Get \"http://x/health\": context deadline exceeded (Client.Timeout exceeded while awaiting headers)"
        ),
        "a timeout"
    );
    assert_eq!(probe_target(&json!({"exec": {"command": ["cat", "/tmp/ready"]}})).unwrap(), "command “cat /tmp/ready”");
    assert_eq!(probe_target(&json!({"tcpSocket": {"port": 5432}})).unwrap(), "TCP on port 5432");
    assert_eq!(shorten("abcdef", 3), "abc…");
    assert_eq!(between("secret \"x\" not found", "secret \"", "\""), Some("x"));
}
