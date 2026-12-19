use std::sync::{Arc, Mutex};

use super::*;
use crate::oc::FakeReply;

fn workload() -> Value {
    json!({
        "apiVersion": "apps/v1",
        "kind": "Deployment",
        "metadata": {"name": "orders-api", "uid": "u-1", "annotations": {"other": "x"}},
        "spec": {"replicas": 3, "selector": {"matchLabels": {"app": "orders-api"}}, "template": {"spec": {
            "containers": [{
                "name": "app",
                "command": ["/opt/java/bin/java", "-jar", "/app.jar"],
                "ports": [{"name": "http", "containerPort": 8080}, {"containerPort": 9999, "protocol": "UDP"}],
                "readinessProbe": {"httpGet": {"path": "/actuator/health", "port": "management"}},
                "livenessProbe": {"httpGet": {"path": "/actuator/health", "port": 8081}},
                "lifecycle": {"preStop": {"exec": {"command": ["sleep", "5"]}}},
                "env": [
                    {"name": "A", "value": "1"},
                    {"name": "JAVA_TOOL_OPTIONS", "valueFrom": {"configMapKeyRef": {"name": "jvm", "key": "opts"}}}
                ]
            }, {"name": "sidecar"}]
        }}}
    })
}

#[test]
fn the_relay_takes_the_place_of_the_app() {
    let w = workload();
    let (patch, old) = start_patch(&w, "anna", 42).unwrap();
    let patch = patch.unwrap();
    let relay = old.relay.clone().unwrap();
    assert_eq!(relay.ports, vec![8080, 8081]);
    assert_eq!(relay.ready, 8081, "the readiness probe's named port is missing from ports, so the liveness probe's port counts");
    assert_eq!((relay.tunnel, relay.health), (47990, 47991));
    assert_eq!(old.replicas, Some(3));
    let c = &patch["spec"]["template"]["spec"]["containers"][0];
    let command: Vec<&str> = c["command"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    assert_eq!(command[0], "/opt/java/bin/java");
    assert_eq!(&command[command.len() - 6..], &["OcdeckRelay", "47990", "47991", "8081", "8080", "8081"]);
    assert!(c["args"].is_null() && c["livenessProbe"].is_null() && c["startupProbe"].is_null() && c["lifecycle"].is_null());
    assert_eq!(c["readinessProbe"]["httpGet"]["port"], 47991);
    assert_eq!(c["readinessProbe"]["$patch"], "replace");
    assert_eq!(patch["spec"]["replicas"], 1);
    assert_eq!(patch["spec"]["template"]["spec"]["volumes"][0]["configMap"]["name"], "ocdeck-relay-orders-api");
    assert_eq!(c["env"][0], json!({"name": "JAVA_TOOL_OPTIONS", "value": "", "valueFrom": null}));
    assert_eq!(c["env"].as_array().unwrap().len(), 3);
    assert_eq!(relay.env, vec![json!({"name": "JAVA_TOOL_OPTIONS", "valueFrom": {"configMapKeyRef": {"name": "jvm", "key": "opts"}}})]);
    assert_eq!(Before::of(&patch), Some(old));
    // In the annotation all fields are flat next to each other, the way every version of ocdeck reads them.
    let saved: Value = serde_json::from_str(patch["metadata"]["annotations"][rework::REDIRECT].as_str().unwrap()).unwrap();
    assert_eq!((&saved["user"], &saved["ports"], &saved["tunnel"]), (&json!("anna"), &json!([8080, 8081]), &json!(47990)));
    assert_eq!(saved["lifecycle"], w["spec"]["template"]["spec"]["containers"][0]["lifecycle"]);
    assert!(saved.get("args").is_none(), "was missing before");
}

#[test]
fn coming_back_restores_what_was_there() {
    let mut w = workload();
    let (_, old) = start_patch(&w, "anna", 42).unwrap();
    w["metadata"]["annotations"][rework::REDIRECT] = json!(serde_json::to_string(&old).unwrap());
    // As in the cluster during the redirect, with the relay's probe and no liveness probe.
    let c = &mut w["spec"]["template"]["spec"]["containers"][0];
    c["readinessProbe"] = json!({"httpGet": {"path": "/ocdeck/ready", "port": 47991}});
    c.as_object_mut().unwrap().remove("livenessProbe");
    // A second redirect by the same user changes nothing, and another user is refused.
    assert!(start_patch(&w, "anna", 43).unwrap().0.is_none());
    assert_eq!(start_patch(&w, "ben", 43).unwrap_err().message, "The service is already running on anna's machine.");
    let patch = stop_patch(&w).unwrap();
    let c = &patch["spec"]["template"]["spec"]["containers"][0];
    assert_eq!(c["command"], json!(["/opt/java/bin/java", "-jar", "/app.jar"]));
    assert!(c["args"].is_null() && c["startupProbe"].is_null(), "was missing before, so it is deleted");
    assert_eq!(c["livenessProbe"]["httpGet"]["port"], 8081);
    assert!(c["livenessProbe"].get("$patch").is_none(), "is missing right now, so without replace");
    assert_eq!(c["readinessProbe"]["$patch"], "replace");
    assert_eq!(c["readinessProbe"]["httpGet"]["port"], "management");
    assert_eq!(c["volumeMounts"], json!([{"mountPath": "/ocdeck-relay", "$patch": "delete"}]));
    assert_eq!(
        c["env"],
        json!([
            {"name": "JAVA_TOOL_OPTIONS", "valueFrom": {"configMapKeyRef": {"name": "jvm", "key": "opts"}}, "value": null},
            {"name": "JDK_JAVA_OPTIONS", "$patch": "delete"},
            {"name": "_JAVA_OPTIONS", "$patch": "delete"}
        ])
    );
    assert_eq!(patch["spec"]["template"]["spec"]["volumes"], json!([{"name": "ocdeck-relay", "$patch": "delete"}]));
    assert_eq!(patch["spec"]["replicas"], 3);
    assert!(patch["metadata"]["annotations"][rework::REDIRECT].is_null());
    assert!(stop_patch(&workload()).is_none());

    // If the container has a different name by now, the one with the relay counts. If there is none,
    // the replica count, volume and annotation still come back.
    let c = &mut w["spec"]["template"]["spec"]["containers"][0];
    c["name"] = json!("api");
    c["command"] = json!(["java", "-cp", MOUNT, CLASS_NAME]);
    assert_eq!(stop_patch(&w).unwrap()["spec"]["template"]["spec"]["containers"][0]["name"], "api");
    w["spec"]["template"]["spec"]["containers"][0]["command"] = json!(["sh"]);
    let p = stop_patch(&w).unwrap();
    assert_eq!(p["spec"]["template"]["spec"], json!({"volumes": [{"name": VOLUME, "$patch": "delete"}]}));
    assert_eq!(p["spec"]["replicas"], 3);
}

#[test]
fn without_ports_the_pods_only_stop() {
    let w = json!({"metadata": {"name": "worker"}, "spec": {"replicas": 2, "template": {"spec": {"containers": [{"name": "w"}]}}}});
    let (patch, old) = start_patch(&w, "anna", 1).unwrap();
    let patch = patch.unwrap();
    assert_eq!(old.relay, None);
    assert_eq!(patch["spec"]["replicas"], 0);
    assert!(patch["spec"].get("template").is_none());
    let mut w2 = w.clone();
    w2["metadata"]["annotations"] = patch["metadata"]["annotations"].clone();
    assert_eq!(stop_patch(&w2).unwrap(), json!({"metadata": {"annotations": {rework::REDIRECT: null}}, "spec": {"replicas": 2}}));
    assert!(mark(&w2).unwrap().stopped_only);
    // This is how it looks when another version of ocdeck stopped the pods.
    w2["metadata"]["annotations"][rework::REDIRECT] =
        json!(r#"{"container":"w","user":"ben","since":1,"replicas":2,"ports":[],"ready":0,"tunnel":0,"health":0}"#);
    assert_eq!(Before::of(&w2).unwrap().relay, None);
}

#[test]
fn the_debugger_and_the_relay_exclude_each_other() {
    let mut w = workload();
    w["spec"]["template"]["spec"]["containers"][0]["env"] = json!([{"name": "JAVA_TOOL_OPTIONS", "value": crate::debug::AGENT}]);
    assert!(start_patch(&w, "anna", 1).unwrap_err().message.contains("debugger"));
}

#[test]
fn the_original_container_comes_back_from_the_annotation() {
    let mut w = workload();
    let (patch, old) = start_patch(&w, "anna", 42).unwrap();
    let c = &mut w["spec"]["template"]["spec"]["containers"][0];
    c["command"] = patch.unwrap()["spec"]["template"]["spec"]["containers"][0]["command"].clone();
    c["volumeMounts"] = json!([{"name": "data", "mountPath": "/data"}, {"name": VOLUME, "mountPath": MOUNT}]);
    c["env"] = json!([{"name": "A", "value": "1"}, {"name": "JAVA_TOOL_OPTIONS", "value": ""}, {"name": "JDK_JAVA_OPTIONS", "value": ""}]);
    w["metadata"]["annotations"][rework::REDIRECT] = json!(serde_json::to_string(&old).unwrap());
    let original = original_container(&w).unwrap();
    assert_eq!(original["command"], json!(["/opt/java/bin/java", "-jar", "/app.jar"]));
    assert_eq!(original["volumeMounts"], json!([{"name": "data", "mountPath": "/data"}]));
    assert_eq!(
        original["env"],
        json!([{"name": "A", "value": "1"}, {"name": "JAVA_TOOL_OPTIONS", "valueFrom": {"configMapKeyRef": {"name": "jvm", "key": "opts"}}}])
    );
}

#[test]
fn relay_pods_are_recognized() {
    let pod = |state: Value| {
        json!({"spec": {"containers": [{"name": "app", "command": ["java", "-cp", MOUNT, CLASS_NAME, "1"]}]},
               "status": {"phase": "Running", "containerStatuses": [{"name": "app", "state": state}]}})
    };
    assert!(is_relay_pod(&pod(json!({"running": {}}))));
    assert!(!is_relay_pod(&pod(json!({"waiting": {"reason": "ContainerCreating"}}))));
    let broken = [json!({"spec": {"containers": [{"name": "app", "command": ["java", CLASS_NAME]}]},
        "status": {"containerStatuses": [{"name": "app", "state": {"waiting": {"reason": "RunContainerError",
            "message": "exec: \"java\": executable file not found in $PATH"}}}]}})];
    assert!(relay_problem(&broken).unwrap().contains("has no Java"));
}

#[test]
fn the_configmap_carries_the_class_and_belongs_to_the_workload() {
    let cm = configmap(&workload());
    assert_eq!(cm["metadata"]["ownerReferences"][0]["uid"], "u-1");
    let data = cm["binaryData"]["OcdeckRelay.class"].as_str().unwrap();
    let bytes = base64::engine::general_purpose::STANDARD.decode(data).unwrap();
    assert_eq!(&bytes[..4], &[0xCA, 0xFE, 0xBA, 0xBE]);
    // Class file for Java 8 (version 52), so it runs in every image.
    assert_eq!(u16::from_be_bytes([bytes[6], bytes[7]]), 52);
    assert_eq!(configmap_name(&"x".repeat(300)).len(), 240);
}

/// An `oc` that answers `get` on the workload with `workload`, `get pods` with `pods` and
/// everything else with `other`. Every call ends up in `calls`.
fn cluster(
    target: &'static str,
    workload: Value,
    pods: Value,
    calls: Arc<Mutex<Vec<Vec<String>>>>,
    other: impl Fn(&[String]) -> FakeReply + Send + Sync + 'static,
) -> Oc {
    Oc::fake(tokio::sync::broadcast::channel(64).0, move |args| {
        calls.lock().unwrap().push(args.to_vec());
        let has = |a: &str| args.iter().any(|x| x == a);
        if has("get") && has(target) {
            FakeReply::json(&workload)
        } else if has("get") && has("pods") {
            FakeReply::json(&pods)
        } else {
            other(args)
        }
    })
}

fn called(calls: &Mutex<Vec<Vec<String>>>, verb: &str) -> Vec<Vec<String>> {
    calls.lock().unwrap().iter().filter(|a| a.iter().any(|x| x == verb)).cloned().collect()
}

/// With an `oc` that may not delete the relay pods of a StatefulSet.
#[tokio::test]
async fn returning_a_stateful_set_reports_relay_pods_it_cannot_delete() {
    let mut redirected = workload();
    let (patch, _) = start_patch(&redirected, "anna", 42).unwrap();
    redirected["metadata"]["annotations"] = patch.unwrap()["metadata"]["annotations"].clone();
    let relay_pod = |name: &str| json!({"metadata": {"name": name}, "spec": {"containers": [{"name": "app", "command": ["java", "-cp", MOUNT, CLASS_NAME]}]}});
    let pods = json!({"items": [relay_pod("orders-api-0"), relay_pod("orders-api-1")]});
    let calls = Arc::new(Mutex::new(Vec::new()));
    let oc = cluster("statefulset/orders-api", redirected, pods, calls.clone(), |args| {
        if args.iter().any(|a| a == "pod") && args.iter().any(|a| a == "delete") {
            FakeReply::err(1, "Error from server (Forbidden): pods are forbidden")
        } else {
            FakeReply::ok("")
        }
    });
    let orders = WorkloadRef::new("dev", "shop", "statefulset/orders-api").unwrap();
    let returned = restore(&oc, &orders, None).await;
    let deleted: Vec<String> = called(&calls, "delete").iter().filter(|a| a.iter().any(|x| x == "pod")).map(|a| a.join(" ")).collect();
    let deleted = deleted.join("\n");
    assert!(deleted.contains("orders-api-0") && deleted.contains("orders-api-1"), "{deleted}");
    let hint = returned.unwrap().expect("a hint about the pods");
    assert!(hint.contains("relay") && hint.contains("Forbidden"), "{hint}");
}

#[tokio::test]
async fn redirecting_reads_the_workload_itself_and_patches_what_it_found() {
    let mut current = workload();
    current["spec"]["replicas"] = json!(7);
    current["metadata"]["uid"] = json!("u-fresh");
    let calls = Arc::new(Mutex::new(Vec::new()));
    // The ConfigMap as `oc apply -f` reads it from the file, while the file exists.
    let configmaps = Arc::new(Mutex::new(Vec::<Value>::new()));
    let applied_maps = configmaps.clone();
    let oc = cluster("deployment/orders-api", current, json!({"items": []}), calls.clone(), move |args| {
        if let Some(file) = args.iter().position(|a| a == "-f").and_then(|i| args.get(i + 1)) {
            applied_maps.lock().unwrap().push(serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap());
        }
        FakeReply::ok("")
    });
    let orders = WorkloadRef::new("dev", "shop", "deployment/orders-api").unwrap();
    let scratch = crate::disk::TempDir::new("redirect");
    let old = redirect(&oc, &orders, "anna", &scratch).await.unwrap();
    assert_eq!(old.replicas, Some(7));
    assert_eq!(old.user, "anna");
    assert_eq!(called(&calls, "apply").len(), 1, "the ConfigMap with the relay");
    // The ConfigMap belongs to the workload as it is now.
    assert_eq!(configmaps.lock().unwrap()[0]["metadata"]["ownerReferences"][0]["uid"], "u-fresh");
    let patches = called(&calls, "patch");
    assert_eq!(patches.len(), 1);
    let patch: Value = serde_json::from_str(patches[0].last().unwrap()).unwrap();
    let saved: Value = serde_json::from_str(patch["metadata"]["annotations"][rework::REDIRECT].as_str().unwrap()).unwrap();
    assert_eq!((&saved["replicas"], &saved["user"]), (&json!(7), &json!("anna")));
    assert_eq!(patch["spec"]["replicas"], 1);
}

#[tokio::test]
async fn redirecting_refuses_what_the_fresh_workload_forbids() {
    let mut debugging = workload();
    debugging["spec"]["template"]["spec"]["containers"][0]["env"] = json!([{"name": "JAVA_TOOL_OPTIONS", "value": crate::debug::AGENT}]);
    let mut taken = workload();
    let (patch, _) = start_patch(&taken, "ben", 1).unwrap();
    taken["metadata"]["annotations"] = patch.unwrap()["metadata"]["annotations"].clone();
    for (current, expected) in [(debugging, "debugger"), (taken, "already running on ben's machine.")] {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let oc = cluster("deployment/orders-api", current, json!({"items": []}), calls.clone(), |_| FakeReply::ok(""));
        let orders = WorkloadRef::new("dev", "shop", "deployment/orders-api").unwrap();
        let scratch = crate::disk::TempDir::new("redirect");
        let e = redirect(&oc, &orders, "anna", &scratch).await.unwrap_err();
        assert!(e.message.contains(expected), "{}", e.message);
        assert!(called(&calls, "apply").is_empty() && called(&calls, "patch").is_empty());
    }
}
