//! Liest Cluster-Inhalte über `oc ... -o json` und reduziert sie auf das, was die Oberfläche zeigt.

use serde::Serialize;
use serde_json::Value;

use crate::oc::{Oc, OcError, OcErrorKind};

#[derive(Debug, PartialEq, Serialize)]
pub struct ContextInfo {
    pub name: String,
    pub cluster: String,
    pub server: String,
    pub user: String,
    pub namespace: Option<String>,
    pub current: bool,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct NamespaceInfo {
    pub name: String,
    pub display_name: Option<String>,
    pub phase: String,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct PodInfo {
    pub name: String,
    /// Wie in `oc get pods`: Running, CrashLoopBackOff, Init:0/1 ...
    pub status: String,
    /// "ok", "warn" oder "error" für die Einfärbung.
    pub severity: &'static str,
    pub ready: String,
    pub restarts: u64,
    pub created: Option<String>,
    pub images: Vec<String>,
    /// Name des Deployments/StatefulSets, zu dem der Pod gehört.
    pub workload: Option<String>,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct ServicePort {
    pub name: Option<String>,
    pub port: u16,
    pub target_port: String,
    pub protocol: String,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct ServiceInfo {
    pub name: String,
    pub kind: String,
    pub ports: Vec<ServicePort>,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct RouteInfo {
    pub name: String,
    pub url: String,
    pub service: Option<String>,
}

fn parse(json: &str) -> Result<Value, OcError> {
    serde_json::from_str(json).map_err(|e| OcError::other(format!("Unerwartete Ausgabe von oc: {e}")))
}

fn text(v: &Value, pointer: &str) -> Option<String> {
    v.pointer(pointer).and_then(Value::as_str).map(str::to_string)
}

fn items(v: &Value) -> impl Iterator<Item = &Value> {
    v.get("items").and_then(Value::as_array).into_iter().flatten()
}

fn list<'a>(v: &'a Value, pointer: &str) -> impl Iterator<Item = &'a Value> {
    v.pointer(pointer).and_then(Value::as_array).into_iter().flatten()
}

pub fn parse_contexts(json: &str) -> Result<Vec<ContextInfo>, OcError> {
    let v = parse(json)?;
    let current = text(&v, "/current-context").unwrap_or_default();
    let mut out: Vec<ContextInfo> = list(&v, "/contexts")
        .filter_map(|c| {
            let name = text(c, "/name")?;
            let cluster = text(c, "/context/cluster").unwrap_or_default();
            let server = list(&v, "/clusters")
                .find(|k| k.get("name").and_then(Value::as_str) == Some(cluster.as_str()))
                .and_then(|k| text(k, "/cluster/server"))
                .unwrap_or_default();
            Some(ContextInfo {
                current: name == current,
                user: text(c, "/context/user").unwrap_or_default(),
                namespace: text(c, "/context/namespace"),
                name,
                cluster,
                server,
            })
        })
        .collect();
    out.sort_by(|a, b| b.current.cmp(&a.current).then_with(|| a.name.cmp(&b.name)));
    Ok(out)
}

/// Funktioniert für Projekte (OpenShift) und für Namespaces, beide haben dieselbe Form.
pub fn parse_namespaces(json: &str) -> Result<Vec<NamespaceInfo>, OcError> {
    let v = parse(json)?;
    let mut out: Vec<NamespaceInfo> = items(&v)
        .filter_map(|i| {
            Some(NamespaceInfo {
                name: text(i, "/metadata/name")?,
                display_name: text(i, "/metadata/annotations/openshift.io~1display-name").filter(|s| !s.is_empty()),
                phase: text(i, "/status/phase").unwrap_or_else(|| "Active".into()),
            })
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

/// Bildet die STATUS-Spalte von `oc get pods` nach.
fn pod_status(pod: &Value) -> (String, String, u64) {
    let mut reason = text(pod, "/status/reason")
        .filter(|s| !s.is_empty())
        .or_else(|| text(pod, "/status/phase"))
        .unwrap_or_else(|| "Unknown".into());

    let init: Vec<&Value> = list(pod, "/status/initContainerStatuses").collect();
    let mut initializing = false;
    for (i, c) in init.iter().enumerate() {
        if c.pointer("/state/terminated/exitCode").and_then(Value::as_i64) == Some(0) {
            continue;
        }
        // Sidecars (restartPolicy Always) laufen dauerhaft weiter und zählen nicht als "noch am Initialisieren".
        if c.pointer("/state/running").is_some() && c.get("started").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        initializing = true;
        reason = if let Some(t) = c.pointer("/state/terminated") {
            match text(t, "/reason").filter(|s| !s.is_empty()) {
                Some(r) => format!("Init:{r}"),
                None => format!("Init:ExitCode:{}", t.get("exitCode").and_then(Value::as_i64).unwrap_or(-1)),
            }
        } else {
            match text(c, "/state/waiting/reason").filter(|r| !r.is_empty() && r != "PodInitializing") {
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
    for c in containers.iter().rev() {
        restarts += c.get("restartCount").and_then(Value::as_u64).unwrap_or(0);
        let is_ready = c.get("ready").and_then(Value::as_bool) == Some(true);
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
                .unwrap_or_else(|| format!("ExitCode:{}", t.get("exitCode").and_then(Value::as_i64).unwrap_or(-1)));
        } else if is_ready && c.pointer("/state/running").is_some() {
            has_running = true;
        }
    }
    if !initializing && reason == "Completed" && has_running {
        let pod_ready = list(pod, "/status/conditions").any(|c| {
            c.get("type").and_then(Value::as_str) == Some("Ready")
                && c.get("status").and_then(Value::as_str) == Some("True")
        });
        reason = if pod_ready { "Running".into() } else { "NotReady".into() };
    }
    if pod.pointer("/metadata/deletionTimestamp").is_some() {
        reason = "Terminating".into();
    }
    (reason, format!("{ready}/{total}"), restarts)
}

fn severity(status: &str, ready: &str) -> &'static str {
    match status {
        "Running" => {
            let all_ready = ready.split_once('/').is_some_and(|(a, b)| a == b);
            if all_ready { "ok" } else { "warn" }
        }
        "Completed" | "Succeeded" => "ok",
        "Pending" | "ContainerCreating" | "PodInitializing" | "Terminating" | "NotReady" => "warn",
        s if s.starts_with("Init:") && s[5..].chars().next().is_some_and(|c| c.is_ascii_digit()) => "warn",
        _ => "error",
    }
}

/// Aus dem Besitzer des Pods den Namen des Deployments/StatefulSets ableiten.
fn workload(pod: &Value) -> Option<String> {
    let owner = list(pod, "/metadata/ownerReferences").next()?;
    let name = text(owner, "/name")?;
    match owner.get("kind").and_then(Value::as_str) {
        // ReplicaSets heißen "<deployment>-<hash>".
        Some("ReplicaSet") | Some("ReplicationController") => {
            Some(name.rsplit_once('-').map(|(base, _)| base.to_string()).unwrap_or(name))
        }
        _ => Some(name),
    }
}

pub fn parse_pods(json: &str) -> Result<Vec<PodInfo>, OcError> {
    let v = parse(json)?;
    let mut out: Vec<PodInfo> = items(&v)
        .filter_map(|p| {
            let (status, ready, restarts) = pod_status(p);
            Some(PodInfo {
                name: text(p, "/metadata/name")?,
                severity: severity(&status, &ready),
                status,
                ready,
                restarts,
                created: text(p, "/metadata/creationTimestamp"),
                images: list(p, "/spec/containers").filter_map(|c| text(c, "/image")).collect(),
                workload: workload(p),
            })
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

pub fn parse_services(json: &str) -> Result<Vec<ServiceInfo>, OcError> {
    let v = parse(json)?;
    let mut out: Vec<ServiceInfo> = items(&v)
        .filter_map(|s| {
            Some(ServiceInfo {
                name: text(s, "/metadata/name")?,
                kind: text(s, "/spec/type").unwrap_or_else(|| "ClusterIP".into()),
                ports: list(s, "/spec/ports")
                    .filter_map(|p| {
                        Some(ServicePort {
                            name: text(p, "/name").filter(|n| !n.is_empty()),
                            port: u16::try_from(p.get("port")?.as_u64()?).ok()?,
                            target_port: match p.get("targetPort") {
                                Some(Value::String(s)) => s.clone(),
                                Some(Value::Number(n)) => n.to_string(),
                                _ => String::new(),
                            },
                            protocol: text(p, "/protocol").unwrap_or_else(|| "TCP".into()),
                        })
                    })
                    .collect(),
            })
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

pub fn parse_routes(json: &str) -> Result<Vec<RouteInfo>, OcError> {
    let v = parse(json)?;
    let mut out: Vec<RouteInfo> = items(&v)
        .filter_map(|r| {
            let host = text(r, "/spec/host").filter(|h| !h.is_empty())?;
            let scheme = if r.pointer("/spec/tls").is_some_and(|t| !t.is_null()) { "https" } else { "http" };
            let path = text(r, "/spec/path").unwrap_or_default();
            Some(RouteInfo {
                name: text(r, "/metadata/name")?,
                url: format!("{scheme}://{host}{path}"),
                service: text(r, "/spec/to/name"),
            })
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

pub async fn contexts(oc: &Oc) -> Result<Vec<ContextInfo>, OcError> {
    parse_contexts(&oc.run(None, &["config", "view", "-o", "json"]).await?)
}

/// Name des angemeldeten Nutzers; dient zugleich als Prüfung, ob die Anmeldung noch gilt.
pub async fn whoami(oc: &Oc, context: &str) -> Result<String, OcError> {
    let out = oc.run(Some(context), &["auth", "whoami", "-o", "jsonpath={.status.userInfo.username}"]).await?;
    Ok(out.trim().to_string())
}

/// Liefert die Projekte (OpenShift) oder ersatzweise die Namespaces.
/// `openshift` ist der bekannte Stand aus einem früheren Aufruf; die Rückgabe enthält den neuen.
pub async fn namespaces(
    oc: &Oc,
    context: &str,
    openshift: Option<bool>,
) -> Result<(Vec<NamespaceInfo>, bool), OcError> {
    if openshift != Some(false) {
        match oc.run(Some(context), &["get", "projects.project.openshift.io", "-o", "json"]).await {
            Ok(json) => return Ok((parse_namespaces(&json)?, true)),
            Err(e) if e.kind == OcErrorKind::UnknownResource => {}
            Err(e) => return Err(e),
        }
    }
    let json = oc.run(Some(context), &["get", "namespaces", "-o", "json"]).await?;
    Ok((parse_namespaces(&json)?, false))
}

pub async fn pods(oc: &Oc, context: &str, namespace: &str) -> Result<Vec<PodInfo>, OcError> {
    let ns = format!("--namespace={namespace}");
    parse_pods(&oc.run(Some(context), &["get", "pods", &ns, "-o", "json"]).await?)
}

pub async fn services(oc: &Oc, context: &str, namespace: &str) -> Result<Vec<ServiceInfo>, OcError> {
    let ns = format!("--namespace={namespace}");
    parse_services(&oc.run(Some(context), &["get", "services", &ns, "-o", "json"]).await?)
}

pub async fn routes(oc: &Oc, context: &str, namespace: &str) -> Result<Vec<RouteInfo>, OcError> {
    let ns = format!("--namespace={namespace}");
    parse_routes(&oc.run(Some(context), &["get", "routes.route.openshift.io", &ns, "-o", "json"]).await?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn contexts_carry_server_and_mark_the_current_one() {
        let cfg = json!({
            "current-context": "payments-dev/api-dev:6443/me",
            "clusters": [{"name": "api-dev:6443", "cluster": {"server": "https://api.dev.example.internal:6443"}}],
            "contexts": [
                {"name": "old", "context": {"cluster": "gone", "user": "x"}},
                {"name": "payments-dev/api-dev:6443/me",
                 "context": {"cluster": "api-dev:6443", "user": "me/api-dev:6443", "namespace": "payments-dev"}}
            ]
        });
        let ctx = parse_contexts(&cfg.to_string()).unwrap();
        assert_eq!(ctx.len(), 2);
        assert!(ctx[0].current);
        assert_eq!(ctx[0].server, "https://api.dev.example.internal:6443");
        assert_eq!(ctx[0].namespace.as_deref(), Some("payments-dev"));
        assert_eq!(ctx[1].server, "");
    }

    #[test]
    fn an_empty_kubeconfig_has_no_contexts() {
        let cfg = json!({"clusters": null, "contexts": null, "current-context": ""});
        assert!(parse_contexts(&cfg.to_string()).unwrap().is_empty());
    }

    #[test]
    fn projects_and_namespaces_share_one_parser() {
        let projects = json!({"items": [
            {"kind": "Project", "metadata": {"name": "payments-test",
                "annotations": {"openshift.io/display-name": "Payments Test"}}, "status": {"phase": "Active"}},
            {"kind": "Project", "metadata": {"name": "orders-dev", "annotations": {"openshift.io/display-name": ""}},
                "status": {"phase": "Terminating"}}
        ]});
        let ns = parse_namespaces(&projects.to_string()).unwrap();
        assert_eq!(ns[0].name, "orders-dev");
        assert_eq!(ns[0].display_name, None);
        assert_eq!(ns[0].phase, "Terminating");
        assert_eq!(ns[1].display_name.as_deref(), Some("Payments Test"));
    }

    fn pod(status: Value) -> Value {
        json!({
            "metadata": {"name": "payment-api-7c9d8b6f4-x2kqp", "creationTimestamp": "2026-11-12T08:00:00Z",
                "ownerReferences": [{"kind": "ReplicaSet", "name": "payment-api-7c9d8b6f4"}]},
            "spec": {"containers": [{"name": "app", "image": "registry.example/payment-api:1.42.0"}]},
            "status": status
        })
    }

    fn only(pod: Value) -> PodInfo {
        parse_pods(&json!({"items": [pod]}).to_string()).unwrap().remove(0)
    }

    #[test]
    fn a_healthy_pod_is_running_and_ok() {
        let p = only(pod(json!({"phase": "Running", "containerStatuses": [
            {"ready": true, "restartCount": 1, "state": {"running": {"startedAt": "x"}}}]})));
        assert_eq!((p.status.as_str(), p.ready.as_str(), p.restarts, p.severity), ("Running", "1/1", 1, "ok"));
        assert_eq!(p.workload.as_deref(), Some("payment-api"));
        assert_eq!(p.images, vec!["registry.example/payment-api:1.42.0"]);
    }

    #[test]
    fn a_crash_looping_pod_shows_the_waiting_reason() {
        let p = only(pod(json!({"phase": "Running", "containerStatuses": [
            {"ready": false, "restartCount": 7, "state": {"waiting": {"reason": "CrashLoopBackOff"}}}]})));
        assert_eq!((p.status.as_str(), p.ready.as_str(), p.restarts, p.severity), ("CrashLoopBackOff", "0/1", 7, "error"));
    }

    #[test]
    fn a_running_but_unready_pod_is_a_warning() {
        let p = only(pod(json!({"phase": "Running", "containerStatuses": [
            {"ready": false, "restartCount": 0, "state": {"running": {}}}]})));
        assert_eq!((p.status.as_str(), p.severity), ("Running", "warn"));
    }

    #[test]
    fn init_containers_and_deletion_take_precedence() {
        let waiting_init = only(pod(json!({"phase": "Pending",
            "initContainerStatuses": [{"state": {"waiting": {"reason": "PodInitializing"}}}],
            "containerStatuses": [{"ready": false, "restartCount": 0, "state": {"waiting": {"reason": "PodInitializing"}}}]})));
        assert_eq!((waiting_init.status.as_str(), waiting_init.severity), ("Init:0/1", "warn"));

        let failed_init = only(pod(json!({"phase": "Pending",
            "initContainerStatuses": [{"state": {"terminated": {"exitCode": 1, "reason": "Error"}}}]})));
        assert_eq!((failed_init.status.as_str(), failed_init.severity), ("Init:Error", "error"));

        let mut deleting = pod(json!({"phase": "Running", "containerStatuses": [
            {"ready": true, "restartCount": 0, "state": {"running": {}}}]}));
        deleting["metadata"]["deletionTimestamp"] = json!("2026-11-12T09:00:00Z");
        assert_eq!(only(deleting).status, "Terminating");
    }

    #[test]
    fn a_stateful_set_pod_keeps_the_owner_name() {
        let mut p = pod(json!({"phase": "Running"}));
        p["metadata"]["ownerReferences"] = json!([{"kind": "StatefulSet", "name": "postgres"}]);
        assert_eq!(only(p).workload.as_deref(), Some("postgres"));
    }

    #[test]
    fn services_list_their_ports() {
        let svc = json!({"items": [{"metadata": {"name": "postgres"}, "spec": {"type": "ClusterIP", "ports": [
            {"name": "pg", "port": 5432, "targetPort": "postgres", "protocol": "TCP"},
            {"port": 9187, "targetPort": 9187}]}}]});
        let s = parse_services(&svc.to_string()).unwrap().remove(0);
        assert_eq!(s.ports.len(), 2);
        assert_eq!((s.ports[0].port, s.ports[0].target_port.as_str()), (5432, "postgres"));
        assert_eq!((s.ports[1].name.clone(), s.ports[1].target_port.as_str(), s.ports[1].protocol.as_str()), (None, "9187", "TCP"));
    }

    #[test]
    fn routes_become_clickable_urls() {
        let routes = json!({"items": [
            {"metadata": {"name": "payment-api"}, "spec": {"host": "payment-api-payments-dev.apps.dev.example.internal",
                "path": "/api", "tls": {"termination": "edge"}, "to": {"name": "payment-api"}}},
            {"metadata": {"name": "plain"}, "spec": {"host": "plain.apps.dev.example.internal", "to": {"name": "plain"}}}
        ]});
        let r = parse_routes(&routes.to_string()).unwrap();
        assert_eq!(r[0].url, "https://payment-api-payments-dev.apps.dev.example.internal/api");
        assert_eq!(r[1].url, "http://plain.apps.dev.example.internal");
    }
}
