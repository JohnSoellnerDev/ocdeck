use super::*;
use serde_json::json;

#[test]
fn secrets_and_configmaps_are_read_as_bytes() {
    let secret = json!({"data": {"password": "czNjcjN0", "keystore": "//79/A==", "broken": "not base64!"}});
    let data = secret_data(&secret);
    assert_eq!(data.get("password").map(Vec::as_slice), Some(&b"s3cr3t"[..]));
    assert_eq!(data.get("keystore").map(Vec::as_slice), Some(&[0xff, 0xfe, 0xfd, 0xfc][..]));
    assert!(!data.contains_key("broken"), "a value that can't be read counts like a missing key");

    let configmap = json!({"data": {"LEVEL": "INFO"}, "binaryData": {"logo.png": "iVBO", "broken": "%%"}});
    let data = configmap_data(&configmap);
    assert_eq!(data.keys().collect::<Vec<_>>(), vec!["LEVEL", "logo.png"]);
    assert_eq!(data["LEVEL"], b"INFO");
    assert_eq!(data["logo.png"], [0x89, 0x50, 0x4e]);
}

#[test]
fn workloads_and_services_select_their_pods() {
    let deploy = json!({"spec": {"selector": {"matchLabels": {"app": "x"}}}});
    assert_eq!(selector(&deploy), vec![("app".to_string(), "x".to_string())]);
    let dc = json!({"spec": {"selector": {"deploymentconfig": "x"}}});
    assert_eq!(selector(&dc), vec![("deploymentconfig".to_string(), "x".to_string())]);
    assert!(selector(&json!({"spec": {"ports": [{"port": 8080}]}})).is_empty());
}

#[test]
fn a_service_port_leads_to_a_container_port() {
    let svc = json!({"spec": {"ports": [
        {"name": "http", "port": 8080, "targetPort": "web"}, {"port": 9090, "targetPort": 9091}, {"port": 7000}]}});
    assert_eq!(target_port(&svc, 8080), Some(PortRef::Name("web".into())));
    assert_eq!(target_port(&svc, 9090), Some(PortRef::Number(9091)));
    assert_eq!(target_port(&svc, 7000), Some(PortRef::Number(7000)));
    assert_eq!(target_port(&svc, 1234), None);

    let pod = json!({"spec": {"containers": [{"ports": [{"name": "web", "containerPort": 8443}, {"containerPort": 9000}]}]}});
    assert_eq!(PortRef::Name("web".into()).resolve(pod_ports(&pod)), Some(8443));
    assert_eq!(PortRef::Name("admin".into()).resolve(pod_ports(&pod)), None);
    assert_eq!(PortRef::at(&json!({"port": "8080"}), "/port"), Some(PortRef::Number(8080)));
}

#[test]
fn containers_pair_spec_and_state() {
    let pod = json!({
        "spec": {"initContainers": [{"name": "migrate"}], "containers": [{"name": "app"}, {"name": "proxy"}]},
        "status": {"initContainerStatuses": [{"name": "migrate", "state": {"terminated": {}}}],
            "containerStatuses": [{"name": "proxy", "state": {"running": {}}}]}
    });
    let seen: Vec<(&str, bool, bool, bool)> = containers(&pod).map(|c| (c.name, c.init, c.status.is_some(), c.running())).collect();
    assert_eq!(seen, [("migrate", true, true, false), ("app", false, false, false), ("proxy", false, true, true)]);
}

#[test]
fn a_container_runs_once_it_has_started_even_before_the_pod_is_ready() {
    let app: fn(&Value) -> bool = |c| str_at(c, "/name") == Some("app");
    let pod = json!({
        "spec": {"initContainers": [{"name": "setup"}], "containers": [{"name": "proxy"}, {"name": "app"}]},
        "status": {"phase": "Running", "conditions": [{"type": "Ready", "status": "False"}],
            "initContainerStatuses": [{"name": "setup", "state": {"running": {}}}],
            "containerStatuses": [{"name": "proxy", "state": {"running": {}}}, {"name": "app", "state": {"running": {}}}]}
    });
    assert!(runs_container(&pod, app));
    assert!(!runs_container(&pod, |c| str_at(c, "/name") == Some("setup")));
    let mut creating = pod.clone();
    creating["status"]["containerStatuses"][1]["state"] = json!({"waiting": {"reason": "ContainerCreating"}});
    assert!(!runs_container(&creating, app));
    let mut leaving = pod.clone();
    leaving["metadata"] = json!({"deletionTimestamp": "2026-12-03T08:00:00Z"});
    assert!(!runs_container(&leaving, app));
}

#[test]
fn the_newest_ready_pod_comes_first() {
    let ready = |name: &str, created: &str| {
        json!({
            "metadata": {"name": name, "creationTimestamp": created},
            "status": {"phase": "Running", "conditions": [{"type": "Ready", "status": "True"}]}
        })
    };
    let mut terminating = ready("new-but-ending", "2026-11-13T12:00:00Z");
    terminating["metadata"]["deletionTimestamp"] = json!("2026-11-13T12:05:00Z");
    let mut starting = ready("still-starting", "2026-11-13T12:10:00Z");
    starting["status"]["conditions"] = json!([{"type": "Ready", "status": "False"}]);
    let pods = vec![ready("old", "2026-11-13T09:00:00Z"), ready("new", "2026-11-13T11:00:00Z"), terminating, starting];
    let names: Vec<String> = candidates(pods, is_ready).iter().filter_map(|p| text(p, "/metadata/name")).collect();
    assert_eq!(names, ["new", "old"]);
}

/// `oc get pods --selector=` would return all pods of the namespace, also those of other workloads.
#[tokio::test]
async fn without_a_selector_there_are_no_pods() {
    let oc = Oc::new("/does/not/exist/oc".into(), tokio::sync::broadcast::channel(16).0);
    let w = WorkloadRef::new("dev", "shop", "deployment/orders-api").unwrap();
    let workload = json!({"metadata": {"name": "orders-api"}, "spec": {"template": {}}});
    assert!(w.pods(&oc, &workload).await.unwrap().is_empty());
    assert_eq!(w.ready_pods(&oc, &workload).await.unwrap_err().message, "The workload selects no pods.");
}

#[test]
fn a_port_behind_a_route_or_ingress_is_reachable_from_outside() {
    let pod = json!({"metadata": {"labels": {"app": "shop", "pod-template-hash": "x"}},
        "spec": {"containers": [{"name": "app", "ports": [{"name": "http", "containerPort": 8080}, {"name": "management", "containerPort": 8081}]}]}});
    let services = json!({"items": [
        {"metadata": {"name": "shop"}, "spec": {"selector": {"app": "shop"}, "ports": [{"name": "web", "port": 80, "targetPort": "http"}]}},
        {"metadata": {"name": "shop-mgmt"}, "spec": {"selector": {"app": "shop"}, "ports": [{"port": 8081}]}},
        {"metadata": {"name": "other"}, "spec": {"selector": {"app": "other"}, "ports": [{"port": 8080}]}}]});
    let routes = json!({"items": [
        {"metadata": {"name": "shop"}, "spec": {"to": {"kind": "Service", "name": "shop"}, "port": {"targetPort": "web"}}},
        {"metadata": {"name": "other"}, "spec": {"to": {"name": "other"}}}]});
    let ingresses = json!({"items": [
        {"metadata": {"name": "shop-in"}, "spec": {"rules": [{"http": {"paths": [{"backend": {"service": {"name": "shop", "port": {"number": 80}}}}]}}]}},
        {"metadata": {"name": "mgmt-in"}, "spec": {"defaultBackend": {"service": {"name": "shop-mgmt", "port": {"number": 8081}}}}}]});
    assert_eq!(outside_paths(&pod, 8080, &services, &routes, &ingresses), ["Route shop", "Ingress shop-in"]);
    assert_eq!(outside_paths(&pod, 8081, &services, &routes, &ingresses), ["Ingress mgmt-in"]);
    assert!(outside_paths(&pod, 8081, &services, &routes, &Value::Null).is_empty());
    assert!(outside_paths(&pod, 9090, &services, &routes, &ingresses).is_empty());
}
