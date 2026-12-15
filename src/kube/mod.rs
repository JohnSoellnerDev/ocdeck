//! Fetches Kubernetes objects (`oc get … -o json`) and reads their JSON. That covers fields, a
//! workload and its pods, the containers and state of a pod, and ports and whether they can be
//! reached from outside the cluster. Checking names and naming workloads and containers is in `names`.
//!
//! This is the lowest layer for everything ocdeck does in the cluster. It needs nothing but `oc`.

mod names;

use std::{collections::BTreeMap, fmt};

use base64::Engine;
use serde_json::Value;

use crate::{oc::Oc, Error};

pub use names::{
    check_context, check_name, check_namespace, valid_context, valid_namespace, valid_resource_name, ForwardTarget, PodContainer,
    WorkloadKind, WorkloadRef,
};

/// Reads the JSON output of `oc`.
pub fn parse(json: &str) -> Result<Value, Error> {
    serde_json::from_str(json).map_err(|e| Error::other(format!("Unexpected output from oc: {e}")))
}

/// `oc get` in the namespace as JSON, for example for `["deployment/payment-api"]` or `["pods", "--selector=app=x"]`.
pub async fn get_json(oc: &Oc, context: &str, namespace: &str, what: &[&str]) -> Result<Value, Error> {
    parse(&oc.run(&Oc::in_namespace(context, namespace, &[&["get"], what].concat(), &["-o", "json"])).await?)
}

/// The pods a workload or Service selects through its selector. Without a selector there are none
/// (`oc get pods --selector=` would return all pods of the namespace).
pub async fn pods_of(oc: &Oc, context: &str, namespace: &str, object: &Value) -> Result<Vec<Value>, Error> {
    let selector = selector(object);
    if selector.is_empty() {
        return Ok(Vec::new());
    }
    let labels = selector.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(",");
    let pods = get_json(oc, context, namespace, &["pods", &format!("--selector={labels}")]).await?;
    Ok(items(&pods).cloned().collect())
}

impl WorkloadRef {
    /// The workload as it is in the cluster right now.
    pub async fn get(&self, oc: &Oc) -> Result<Value, Error> {
        get_json(oc, self.context(), self.namespace(), &[&self.target()]).await
    }

    /// The workload's pods. `workload` is the workload itself, as `get` returns it.
    pub async fn pods(&self, oc: &Oc, workload: &Value) -> Result<Vec<Value>, Error> {
        pods_of(oc, self.context(), self.namespace(), workload).await
    }

    /// The workload's ready pods, newest first.
    pub async fn ready_pods(&self, oc: &Oc, workload: &Value) -> Result<Vec<Value>, Error> {
        // Without this reason the message would only say that no pod is ready right now.
        if selector(workload).is_empty() {
            return Err(Error::other("The workload selects no pods."));
        }
        Ok(candidates(self.pods(oc, workload).await?, is_ready))
    }

    /// `container` in `pod`, a pod of the workload as from `pods`. Without a container, its default container.
    pub fn pod(&self, pod: &Value, container: Option<&str>) -> Result<PodContainer, Error> {
        PodContainer::new(self.context(), self.namespace(), str_at(pod, "/metadata/name").unwrap_or_default(), container)
    }
}

/// The text at `pointer`.
pub fn str_at<'a>(v: &'a Value, pointer: &str) -> Option<&'a str> {
    v.pointer(pointer)?.as_str()
}

/// The text at `pointer` as an owned `String`.
pub fn text(v: &Value, pointer: &str) -> Option<String> {
    str_at(v, pointer).map(str::to_string)
}

pub fn u64_at(v: &Value, pointer: &str) -> Option<u64> {
    v.pointer(pointer)?.as_u64()
}

pub fn i64_at(v: &Value, pointer: &str) -> Option<i64> {
    v.pointer(pointer)?.as_i64()
}

/// A port number at `pointer`. A value that doesn't fit in a port doesn't count.
pub fn port_at(v: &Value, pointer: &str) -> Option<u16> {
    u16::try_from(u64_at(v, pointer)?).ok()
}

/// Is the value at `pointer` `true`? If the value is missing, no.
pub fn is_true(v: &Value, pointer: &str) -> bool {
    v.pointer(pointer).and_then(Value::as_bool) == Some(true)
}

/// The entries of a list, as `oc get KIND -o json` returns it.
pub fn items(v: &Value) -> impl Iterator<Item = &Value> {
    list(v, "/items")
}

pub fn list<'a>(v: &'a Value, pointer: &str) -> impl Iterator<Item = &'a Value> {
    v.pointer(pointer).and_then(Value::as_array).into_iter().flatten()
}

/// The entry `name` of the list at `pointer`, for example a container or a variable.
pub fn named<'a>(v: &'a Value, pointer: &str, name: &str) -> Option<&'a Value> {
    list(v, pointer).find(|e| str_at(e, "/name") == Some(name))
}

/// The map at `pointer` (labels, selector, `data` of a ConfigMap) as pairs. Values that are not
/// text are left out.
pub fn text_pairs(v: &Value, pointer: &str) -> Vec<(String, String)> {
    v.pointer(pointer)
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
        .collect()
}

/// The entries of a Secret as bytes. The API server only accepts valid Base64 under `data`. A value
/// that still can't be decoded counts like a missing key.
pub fn secret_data(secret: &Value) -> BTreeMap<String, Vec<u8>> {
    base64_entries(secret, "/data")
}

/// The entries of a ConfigMap as bytes. `data` is text, `binaryData` is Base64 as in `secret_data`.
pub fn configmap_data(configmap: &Value) -> BTreeMap<String, Vec<u8>> {
    let mut out = base64_entries(configmap, "/binaryData");
    out.extend(text_pairs(configmap, "/data").into_iter().map(|(k, v)| (k, v.into_bytes())));
    out
}

fn base64_entries(v: &Value, pointer: &str) -> BTreeMap<String, Vec<u8>> {
    let b64 = base64::engine::general_purpose::STANDARD;
    v.pointer(pointer)
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter_map(|(k, v)| Some((k.clone(), b64.decode(v.as_str()?).ok()?)))
        .collect()
}

pub fn annotation<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.pointer("/metadata/annotations")?.get(key)?.as_str()
}

/// The condition `kind` (for example `Ready`) under `/status/conditions`, if it has `status`.
pub fn condition<'a>(v: &'a Value, kind: &str, status: &str) -> Option<&'a Value> {
    list(v, "/status/conditions").find(|c| str_at(c, "/type") == Some(kind) && str_at(c, "/status") == Some(status))
}

/// Labels a workload or Service selects its pods with. `matchLabels` for Deployment and
/// StatefulSet, otherwise the selector itself (Service, DeploymentConfig).
pub fn selector(object: &Value) -> Vec<(String, String)> {
    let matched = text_pairs(object, "/spec/selector/matchLabels");
    if matched.is_empty() {
        text_pairs(object, "/spec/selector")
    } else {
        matched
    }
}

/// The first container in a workload's pod template (`oc get deployment/NAME -o json`). The app
/// runs there. The cluster adds sidecars only to the pods themselves.
pub fn app_container(workload: &Value) -> Result<&Value, Error> {
    list(workload, "/spec/template/spec/containers").next().ok_or_else(|| Error::other("The workload has no container."))
}

/// A container of a pod. Its spec and, once it exists, its state.
pub struct Container<'a> {
    pub name: &'a str,
    pub init: bool,
    pub spec: &'a Value,
    pub status: Option<&'a Value>,
}

impl<'a> Container<'a> {
    pub fn running(&self) -> bool {
        self.status.is_some_and(|s| s.pointer("/state/running").is_some())
    }

    pub fn ready(&self) -> bool {
        self.status.is_some_and(|s| is_true(s, "/ready"))
    }

    pub fn image(&self) -> &'a str {
        str_at(self.spec, "/image").or_else(|| self.status.and_then(|s| str_at(s, "/image"))).unwrap_or_default()
    }

    /// An init container that keeps running next to the app (`restartPolicy: Always`).
    pub fn is_sidecar(&self) -> bool {
        self.init && str_at(self.spec, "/restartPolicy") == Some("Always")
    }

    /// A part of its status, for example `/state/waiting`. Also `None` while the container doesn't exist yet.
    pub fn status_at(&self, pointer: &str) -> Option<&'a Value> {
        self.status.and_then(|s| s.pointer(pointer))
    }
}

/// The containers of a pod, init containers first, each in the order of the spec.
pub fn containers(pod: &Value) -> impl Iterator<Item = Container<'_>> {
    [(true, "/spec/initContainers", "/status/initContainerStatuses"), (false, "/spec/containers", "/status/containerStatuses")]
        .into_iter()
        .flat_map(move |(init, spec_path, status_path)| {
            list(pod, spec_path).map(move |spec| {
                let name = str_at(spec, "/name").unwrap_or_default();
                Container { name, init, spec, status: named(pod, status_path, name) }
            })
        })
}

/// The ports of a pod's containers, without init containers.
pub fn pod_ports(pod: &Value) -> impl Iterator<Item = &Value> {
    list(pod, "/spec/containers").flat_map(|c| list(c, "/ports"))
}

/// Is the pod running and not being terminated?
pub fn is_running(pod: &Value) -> bool {
    pod.pointer("/metadata/deletionTimestamp").is_none() && str_at(pod, "/status/phase") == Some("Running")
}

/// Is the pod running, ready and not being terminated?
pub fn is_ready(pod: &Value) -> bool {
    is_running(pod) && condition(pod, "Ready", "True").is_some()
}

/// Is the pod running, not being terminated, and running a container (not an init container)
/// whose spec meets `runs`? The pod doesn't have to be ready.
pub fn runs_container(pod: &Value, runs: fn(&Value) -> bool) -> bool {
    is_running(pod) && containers(pod).any(|c| !c.init && runs(c.spec) && c.running())
}

/// The pods `choose` accepts, newest first.
pub fn candidates(mut pods: Vec<Value>, choose: fn(&Value) -> bool) -> Vec<Value> {
    pods.retain(choose);
    pods.sort_by(|a, b| str_at(b, "/metadata/creationTimestamp").cmp(&str_at(a, "/metadata/creationTimestamp")));
    pods
}

/// A port as a number or as the name of a container port (`IntOrString`), for example `targetPort`
/// of a Service or `port` of a probe.
#[derive(Debug, PartialEq)]
pub enum PortRef {
    Number(u16),
    Name(String),
}

impl PortRef {
    pub fn at(v: &Value, pointer: &str) -> Option<Self> {
        match v.pointer(pointer)? {
            Value::Number(n) => Some(Self::Number(u16::try_from(n.as_u64()?).ok()?)),
            Value::String(s) => Some(s.parse().map_or_else(|_| Self::Name(s.clone()), Self::Number)),
            _ => None,
        }
    }

    /// The number. A name is looked up in `ports`, entries of `containers[].ports`.
    pub fn resolve<'a>(&self, mut ports: impl Iterator<Item = &'a Value>) -> Option<u16> {
        match self {
            Self::Number(n) => Some(*n),
            Self::Name(name) => ports.find(|p| str_at(p, "/name") == Some(name)).and_then(|p| port_at(p, "/containerPort")),
        }
    }
}

impl fmt::Display for PortRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Number(n) => write!(f, "{n}"),
            Self::Name(name) => f.write_str(name),
        }
    }
}

/// Where a Service passes its port `port` on to. `targetPort`, or the same port if not set.
/// `None` if the Service doesn't have `port`.
pub fn target_port(service: &Value, port: u16) -> Option<PortRef> {
    let entry = list(service, "/spec/ports").find(|p| port_at(p, "/port") == Some(port))?;
    Some(PortRef::at(entry, "/targetPort").unwrap_or(PortRef::Number(port)))
}

/// A port of a Service that points to the requested port in the pod.
struct ServiceHit<'a> {
    service: &'a str,
    port: u16,
    name: Option<&'a str>,
}

/// The Routes and Ingresses through which `port` of a pod can be reached from outside the cluster,
/// for example `Route orders-api`. The lists are the JSON answers of `oc get … -o json`.
fn outside_paths(pod: &Value, port: u16, services: &Value, routes: &Value, ingresses: &Value) -> Vec<String> {
    let labels = text_pairs(pod, "/metadata/labels");
    let mut hits: Vec<ServiceHit> = Vec::new();
    for svc in items(services) {
        let selector = text_pairs(svc, "/spec/selector");
        if selector.is_empty() || !selector.iter().all(|pair| labels.contains(pair)) {
            continue;
        }
        let Some(service) = str_at(svc, "/metadata/name") else { continue };
        for sp in list(svc, "/spec/ports") {
            let Some(number) = port_at(sp, "/port") else { continue };
            let target = PortRef::at(sp, "/targetPort").unwrap_or(PortRef::Number(number));
            if target.resolve(pod_ports(pod)) == Some(port) {
                hits.push(ServiceHit { service, port: number, name: str_at(sp, "/name") });
            }
        }
    }
    let mut out = Vec::new();
    for route in items(routes) {
        let backends: Vec<&str> = route
            .pointer("/spec/to")
            .into_iter()
            .chain(list(route, "/spec/alternateBackends"))
            .filter_map(|b| str_at(b, "/name"))
            .collect();
        // Without a port the Route goes to all ports of the Service.
        let wanted = PortRef::at(route, "/spec/port/targetPort");
        let reached = hits.iter().any(|hit| {
            backends.contains(&hit.service)
                && match &wanted {
                    Some(PortRef::Number(n)) => *n == port || *n == hit.port,
                    Some(PortRef::Name(name)) => hit.name == Some(name.as_str()),
                    None => true,
                }
        });
        if let Some(name) = str_at(route, "/metadata/name").filter(|_| reached) {
            out.push(format!("Route {name}"));
        }
    }
    for ingress in items(ingresses) {
        let mut backends = list(ingress, "/spec/rules")
            .flat_map(|r| list(r, "/http/paths"))
            .filter_map(|p| p.pointer("/backend/service"))
            .chain(ingress.pointer("/spec/defaultBackend/service"));
        let reached = backends.any(|b| {
            hits.iter().any(|hit| {
                str_at(b, "/name") == Some(hit.service)
                    && (port_at(b, "/port/number") == Some(hit.port) || (hit.name.is_some() && str_at(b, "/port/name") == hit.name))
            })
        });
        if let Some(name) = str_at(ingress, "/metadata/name").filter(|_| reached) {
            out.push(format!("Ingress {name}"));
        }
    }
    out
}

/// Like `outside_paths`, with the lists from the cluster. A missing list (no OpenShift, no right)
/// counts as empty.
pub async fn outside(oc: &Oc, context: &str, namespace: &str, pod: &Value, port: u16) -> Vec<String> {
    let get = |kind: &'static str| async move { get_json(oc, context, namespace, &[kind]).await.unwrap_or(Value::Null) };
    let (services, routes, ingresses) = tokio::join!(get("services"), get("routes.route.openshift.io"), get("ingresses.networking.k8s.io"));
    outside_paths(pod, port, &services, &routes, &ingresses)
}

#[cfg(test)]
mod tests {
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
}
