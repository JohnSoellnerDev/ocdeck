//! Liest Cluster-Inhalte über `oc ... -o json` und reduziert sie auf das, was die Oberfläche zeigt.

use std::collections::BTreeMap;

use base64::Engine;
use serde::Serialize;
use serde_json::Value;

use crate::{
    diagnose::{self, Diagnosis},
    oc::{Oc, OcError, OcErrorKind},
};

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
    /// Wie der vorherige Lauf dieses Containers endete.
    pub last: Option<Termination>,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct PodDetail {
    pub name: String,
    pub status: String,
    pub severity: &'static str,
    pub ready: String,
    pub restarts: u64,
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

#[derive(Debug, PartialEq, Serialize)]
pub struct WorkloadInfo {
    /// "deploy", "sts" oder "dc".
    pub kind: &'static str,
    pub name: String,
    pub replicas: u64,
    pub ready: u64,
    pub images: Vec<String>,
    /// Steht der Debug-Agent von ocdeck im Pod-Template? Die laufenden Pods können noch die alten sein.
    pub debug: bool,
    /// Hat ocdeck `/actuator/loggers` freigegeben?
    pub loggers_exposed: bool,
    /// Läuft der Dienst gerade auf dem Rechner eines Entwicklers (umgeleitet von ocdeck)?
    pub local: Option<crate::takeover::Mark>,
    /// Warum keine neuen Pods entstehen, etwa wegen der Quota.
    pub problem: Option<Diagnosis>,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct ConfigMapInfo {
    pub name: String,
    pub data: BTreeMap<String, String>,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct SecretInfo {
    pub name: String,
    pub kind: String,
    pub keys: Vec<String>,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct SecretValue {
    /// Der Wert als Text; `None`, wenn er binär ist.
    pub text: Option<String>,
    pub bytes: usize,
}

/// Worauf ein Service zeigt: welche Pods und welcher Port darin.
#[derive(Debug, PartialEq)]
pub struct ServiceTarget {
    pub selector: Vec<(String, String)>,
    pub target_port: PortRef,
}

#[derive(Debug, PartialEq)]
pub enum PortRef {
    Number(u16),
    Name(String),
}

/// Ein Pod, auf den ein Forward zeigen kann.
#[derive(Debug, PartialEq)]
pub struct PodCandidate {
    pub name: String,
    /// Benannte Container-Ports.
    pub ports: Vec<(String, u16)>,
}

pub(crate) fn parse(json: &str) -> Result<Value, OcError> {
    serde_json::from_str(json).map_err(|e| OcError::other(format!("Unerwartete Ausgabe von oc: {e}")))
}

pub(crate) fn text(v: &Value, pointer: &str) -> Option<String> {
    v.pointer(pointer).and_then(Value::as_str).map(str::to_string)
}

pub(crate) fn items(v: &Value) -> impl Iterator<Item = &Value> {
    v.get("items").and_then(Value::as_array).into_iter().flatten()
}

pub(crate) fn list<'a>(v: &'a Value, pointer: &str) -> impl Iterator<Item = &'a Value> {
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
    // Rückwärts wie `kubectl get pods`: Der Grund des ersten Containers überschreibt die der übrigen.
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

fn termination(t: &Value) -> Termination {
    Termination {
        reason: text(t, "/reason").filter(|r| !r.is_empty()).unwrap_or_else(|| "Beendet".into()),
        exit_code: t.get("exitCode").and_then(Value::as_i64),
        finished: text(t, "/finishedAt"),
        message: text(t, "/message").map(|m| m.trim().to_string()).filter(|m| !m.is_empty()),
    }
}

fn container_state(c: &Value) -> String {
    if c.pointer("/state/running").is_some() {
        "läuft".into()
    } else if let Some(w) = c.pointer("/state/waiting") {
        format!("wartet: {}", text(w, "/reason").unwrap_or_else(|| "unbekannt".into()))
    } else if let Some(t) = c.pointer("/state/terminated") {
        format!("beendet: {}", termination(t).reason)
    } else {
        "unbekannt".into()
    }
}

/// Ein Pod (Ausgabe von `oc get pod NAME -o json`) mit seinen Containern, auch denen, die noch nicht
/// gestartet sind.
fn pod_detail(p: &Value) -> PodDetail {
    let (status, ready, restarts) = pod_status(p);
    let mut containers = Vec::new();
    for (init, spec_path, status_path) in
        [(true, "/spec/initContainers", "/status/initContainerStatuses"), (false, "/spec/containers", "/status/containerStatuses")]
    {
        for spec in list(p, spec_path) {
            let name = text(spec, "/name").unwrap_or_default();
            let st = list(p, status_path).find(|s| s.get("name").and_then(Value::as_str) == Some(name.as_str()));
            containers.push(ContainerDetail {
                image: text(spec, "/image").unwrap_or_default(),
                init,
                ready: st.and_then(|s| s.get("ready")).and_then(Value::as_bool) == Some(true),
                restarts: st.and_then(|s| s.get("restartCount")).and_then(Value::as_u64).unwrap_or(0),
                state: st.map(container_state).unwrap_or_else(|| "noch nicht gestartet".into()),
                last: st.and_then(|s| s.pointer("/lastState/terminated")).map(termination),
                name,
            });
        }
    }
    PodDetail {
        name: text(p, "/metadata/name").unwrap_or_default(),
        severity: severity(&status, &ready),
        status,
        ready,
        restarts,
        created: text(p, "/metadata/creationTimestamp"),
        node: text(p, "/spec/nodeName"),
        workload: workload(p),
        containers,
    }
}

/// Ereignisse, neueste zuerst, höchstens 40.
pub fn parse_events(json: &str) -> Result<Vec<EventInfo>, OcError> {
    let v = parse(json)?;
    let mut out: Vec<EventInfo> = items(&v)
        .map(|e| EventInfo {
            warning: e.get("type").and_then(Value::as_str) == Some("Warning"),
            reason: text(e, "/reason").unwrap_or_default(),
            message: text(e, "/message").unwrap_or_default().trim().to_string(),
            count: e.get("count").and_then(Value::as_u64).or_else(|| e.pointer("/series/count").and_then(Value::as_u64)).unwrap_or(1),
            time: text(e, "/lastTimestamp")
                .or_else(|| text(e, "/series/lastObservedTime"))
                .or_else(|| text(e, "/eventTime"))
                .or_else(|| text(e, "/metadata/creationTimestamp")),
        })
        .collect();
    out.sort_by(|a, b| b.time.cmp(&a.time));
    out.truncate(40);
    Ok(out)
}

pub fn parse_workloads(json: &str, kind: &'static str) -> Result<Vec<WorkloadInfo>, OcError> {
    let v = parse(json)?;
    let mut out: Vec<WorkloadInfo> = items(&v)
        .filter_map(|w| {
            Some(WorkloadInfo {
                kind,
                name: text(w, "/metadata/name")?,
                replicas: w.pointer("/spec/replicas").and_then(Value::as_u64).unwrap_or(1),
                ready: w.pointer("/status/readyReplicas").and_then(Value::as_u64).unwrap_or(0),
                images: list(w, "/spec/template/spec/containers").filter_map(|c| text(c, "/image")).collect(),
                debug: list(w, "/spec/template/spec/containers").any(crate::debug::has_agent),
                loggers_exposed: crate::actuator::exposed(w),
                local: crate::takeover::mark(w),
                problem: diagnose::workload(w),
            })
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

/// ConfigMaps ohne die vom Cluster selbst eingespielten Zertifikatsbündel.
pub fn parse_configmaps(json: &str) -> Result<Vec<ConfigMapInfo>, OcError> {
    let v = parse(json)?;
    let mut out: Vec<ConfigMapInfo> = items(&v)
        .filter_map(|c| {
            let name = text(c, "/metadata/name")?;
            if name == "kube-root-ca.crt" || name == "openshift-service-ca.crt" {
                return None;
            }
            let mut data: BTreeMap<String, String> = c
                .get("data")
                .and_then(Value::as_object)
                .into_iter()
                .flatten()
                .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
                .collect();
            for key in c.get("binaryData").and_then(Value::as_object).into_iter().flatten().map(|(k, _)| k) {
                data.insert(key.clone(), "(binär)".into());
            }
            Some(ConfigMapInfo { name, data })
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

/// Secrets nur mit Namen und Schlüsseln, ohne Werte. Vom Cluster erzeugte Konto-Tokens bleiben draußen.
pub fn parse_secrets(json: &str) -> Result<Vec<SecretInfo>, OcError> {
    let v = parse(json)?;
    let mut out: Vec<SecretInfo> = items(&v)
        .filter_map(|s| {
            let kind = text(s, "/type").unwrap_or_else(|| "Opaque".into());
            if kind == "kubernetes.io/service-account-token" || kind == "kubernetes.io/dockercfg" {
                return None;
            }
            Some(SecretInfo {
                name: text(s, "/metadata/name")?,
                kind,
                keys: s.get("data").and_then(Value::as_object).into_iter().flatten().map(|(k, _)| k.clone()).collect(),
            })
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

/// Einzelner Wert aus `oc get secret NAME -o json`.
pub fn secret_value(json: &str, key: &str) -> Result<SecretValue, OcError> {
    let v = parse(json)?;
    let raw = v
        .get("data")
        .and_then(|d| d.get(key))
        .and_then(Value::as_str)
        .ok_or_else(|| OcError::other(format!("Der Schlüssel „{key}“ fehlt in diesem Secret.")))?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(raw)
        .map_err(|_| OcError::other("Der Wert ist nicht lesbar kodiert."))?;
    let size = bytes.len();
    Ok(SecretValue { text: String::from_utf8(bytes).ok(), bytes: size })
}

fn label_map(v: &Value, pointer: &str) -> Vec<(String, String)> {
    v.pointer(pointer)
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
        .collect()
}

/// Selector und Zielport eines Service für den Port `port`. `None`, wenn der Service den Port
/// nicht kennt oder keine Pods auswählt.
pub fn parse_service_target(json: &str, port: u16) -> Option<ServiceTarget> {
    let v: Value = serde_json::from_str(json).ok()?;
    let selector = label_map(&v, "/spec/selector");
    if selector.is_empty() {
        return None;
    }
    let entry = list(&v, "/spec/ports").find(|p| p.get("port").and_then(Value::as_u64) == Some(u64::from(port)))?;
    let target_port = match entry.get("targetPort") {
        Some(Value::String(name)) => PortRef::Name(name.clone()),
        Some(Value::Number(n)) => PortRef::Number(u16::try_from(n.as_u64()?).ok()?),
        _ => PortRef::Number(port),
    };
    Some(ServiceTarget { selector, target_port })
}

/// Labels, mit denen ein Service seine Pods auswählt.
pub fn parse_service_selector(json: &str) -> Vec<(String, String)> {
    serde_json::from_str::<Value>(json).map(|v| service_selector(&v)).unwrap_or_default()
}

pub fn service_selector(service: &Value) -> Vec<(String, String)> {
    label_map(service, "/spec/selector")
}

/// Labels, mit denen ein Deployment, StatefulSet oder eine DeploymentConfig seine Pods auswählt.
pub fn parse_workload_selector(json: &str) -> Vec<(String, String)> {
    serde_json::from_str::<Value>(json).map(|v| workload_selector(&v)).unwrap_or_default()
}

pub fn workload_selector(v: &Value) -> Vec<(String, String)> {
    let labels = label_map(v, "/spec/selector/matchLabels");
    if labels.is_empty() { label_map(v, "/spec/selector") } else { labels }
}

/// Der erste Container im Pod-Template eines Workloads (`oc get deployment/NAME -o json`). Dort
/// läuft die App; Sidecars hängt der Cluster erst an die Pods selbst.
pub fn app_container(workload: &Value) -> Option<&Value> {
    list(workload, "/spec/template/spec/containers").next()
}

/// Über welche Routes und Ingresses `port` eines Pods von außerhalb des Clusters erreichbar ist,
/// etwa `Route orders-api`. Die Listen sind die JSON-Antworten von `oc get … -o json`.
pub fn outside_paths(pod: &Value, port: u16, services: &Value, routes: &Value, ingresses: &Value) -> Vec<String> {
    let labels = label_map(pod, "/metadata/labels");
    let port_name = list(pod, "/spec/containers")
        .flat_map(|c| list(c, "/ports"))
        .find(|p| p.get("containerPort").and_then(Value::as_u64) == Some(u64::from(port)))
        .and_then(|p| text(p, "/name"));
    // (Service, Port des Service, Name des Ports), die auf den Port im Pod zeigen.
    let mut targets: Vec<(String, u64, Option<String>)> = Vec::new();
    for svc in items(services) {
        let selector = label_map(svc, "/spec/selector");
        if selector.is_empty() || !selector.iter().all(|pair| labels.contains(pair)) {
            continue;
        }
        let Some(name) = text(svc, "/metadata/name") else { continue };
        for sp in list(svc, "/spec/ports") {
            let Some(number) = sp.get("port").and_then(Value::as_u64) else { continue };
            let hits = match sp.get("targetPort") {
                Some(Value::Number(n)) => n.as_u64() == Some(u64::from(port)),
                Some(Value::String(s)) => s.parse::<u16>().ok() == Some(port) || port_name.as_deref() == Some(s.as_str()),
                _ => number == u64::from(port),
            };
            if hits {
                targets.push((name.clone(), number, text(sp, "/name")));
            }
        }
    }
    let mut out = Vec::new();
    for route in items(routes) {
        let backends: Vec<String> = route
            .pointer("/spec/to")
            .into_iter()
            .chain(list(route, "/spec/alternateBackends"))
            .filter_map(|b| text(b, "/name"))
            .collect();
        // Ohne Port geht die Route auf alle Ports des Service.
        let hits = targets.iter().any(|(svc, number, name)| {
            backends.contains(svc)
                && match route.pointer("/spec/port/targetPort") {
                    Some(Value::Number(n)) => n.as_u64() == Some(u64::from(port)) || n.as_u64() == Some(*number),
                    Some(Value::String(s)) => name.as_deref() == Some(s.as_str()) || s.parse::<u16>().ok() == Some(port),
                    _ => true,
                }
        });
        if let Some(name) = text(route, "/metadata/name").filter(|_| hits) {
            out.push(format!("Route {name}"));
        }
    }
    for ingress in items(ingresses) {
        let backends = list(ingress, "/spec/rules")
            .flat_map(|r| list(r, "/http/paths"))
            .filter_map(|p| p.pointer("/backend/service"))
            .chain(ingress.pointer("/spec/defaultBackend/service"));
        let hits = backends.into_iter().any(|b| {
            targets.iter().any(|(svc, number, name)| {
                text(b, "/name").as_deref() == Some(svc.as_str())
                    && (b.pointer("/port/number").and_then(Value::as_u64) == Some(*number)
                        || (name.is_some() && text(b, "/port/name") == *name))
            })
        });
        if let Some(name) = text(ingress, "/metadata/name").filter(|_| hits) {
            out.push(format!("Ingress {name}"));
        }
    }
    out
}

/// Wie `outside_paths`, mit den Listen aus dem Cluster. Fehlt eine (kein OpenShift, kein Recht),
/// zählt sie als leer.
pub async fn outside(oc: &Oc, context: &str, namespace: &str, pod: &Value, port: u16) -> Vec<String> {
    let ns = format!("--namespace={namespace}");
    let get = |kind: &'static str| {
        let ns = ns.clone();
        async move { oc.run(Some(context), &["get", kind, &ns, "-o", "json"]).await.ok().and_then(|j| parse(&j).ok()).unwrap_or(Value::Null) }
    };
    let (services, routes, ingresses) =
        tokio::join!(get("services"), get("routes.route.openshift.io"), get("ingresses.networking.k8s.io"));
    outside_paths(pod, port, &services, &routes, &ingresses)
}

/// Kennung eines Workloads über Cluster und Namespace hinweg, etwa für Zwischenspeicher.
pub fn workload_key(context: &str, namespace: &str, target: &str) -> String {
    format!("{context}|{namespace}|{target}")
}

/// Läuft der Pod, ist bereit und wird nicht gerade beendet?
pub(crate) fn is_ready(p: &Value) -> bool {
    p.pointer("/metadata/deletionTimestamp").is_none()
        && p.pointer("/status/phase").and_then(Value::as_str) == Some("Running")
        && list(p, "/status/conditions").any(|c| {
            c.get("type").and_then(Value::as_str) == Some("Ready") && c.get("status").and_then(Value::as_str) == Some("True")
        })
}

/// Wählt aus einer Pod-Liste den jüngsten, der bereit ist und nicht gerade beendet wird.
pub fn pick_pod(json: &str) -> Option<PodCandidate> {
    pick_pod_choosing(json, is_ready)
}

/// Der jüngste Pod, für den `choose` gilt, bereit oder nicht.
pub fn pick_pod_choosing(json: &str, choose: fn(&Value) -> bool) -> Option<PodCandidate> {
    let v: Value = serde_json::from_str(json).ok()?;
    items(&v)
        .filter(|p| choose(p))
        .max_by_key(|p| text(p, "/metadata/creationTimestamp"))
        .and_then(|p| {
            Some(PodCandidate {
                name: text(p, "/metadata/name")?,
                ports: list(p, "/spec/containers")
                    .flat_map(|c| list(c, "/ports"))
                    .filter_map(|port| {
                        Some((text(port, "/name")?, u16::try_from(port.get("containerPort")?.as_u64()?).ok()?))
                    })
                    .collect(),
            })
        })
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

/// Details, Ereignisse und Diagnose eines Pods. Lassen sich die Ereignisse nicht lesen (etwa ohne
/// Recht dazu), bleibt deren Liste leer.
pub async fn pod_report(oc: &Oc, context: &str, namespace: &str, name: &str) -> Result<PodReport, OcError> {
    let ns = format!("--namespace={namespace}");
    let raw = parse(&oc.run(Some(context), &["get", "pod", name, &ns, "-o", "json"]).await?)?;
    let uid = text(&raw, "/metadata/uid").unwrap_or_default();
    let events = pod_events(oc, context, namespace, name, &uid).await.unwrap_or_default();
    Ok(PodReport { pod: pod_detail(&raw), diagnosis: diagnose::pod(&raw, &events), events })
}

/// Ereignisse eines Pods. Mit `uid` nur die dieses Pods, nicht die eines gleichnamigen Vorgängers
/// (StatefulSet-Pods heißen nach einem Neustart wieder gleich).
async fn pod_events(oc: &Oc, context: &str, namespace: &str, name: &str, uid: &str) -> Result<Vec<EventInfo>, OcError> {
    let ns = format!("--namespace={namespace}");
    let mut field = format!("--field-selector=involvedObject.kind=Pod,involvedObject.name={name}");
    // Die UID steht im Field-Selector: Ein Komma oder `=` darin hängte eine weitere Bedingung an.
    if !uid.is_empty() && uid.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        field.push_str(&format!(",involvedObject.uid={uid}"));
    }
    parse_events(&oc.run(Some(context), &["get", "events", &ns, &field, "-o", "json"]).await?)
}

/// Deployments und StatefulSets, auf OpenShift zusätzlich DeploymentConfigs.
/// Fehlt für eine der Arten das Recht, bleibt sie einfach weg.
pub async fn workloads(oc: &Oc, context: &str, namespace: &str, openshift: bool) -> Result<Vec<WorkloadInfo>, OcError> {
    let ns = format!("--namespace={namespace}");
    let mut out = parse_workloads(&oc.run(Some(context), &["get", "deployments.apps", &ns, "-o", "json"]).await?, "deploy")?;
    if let Ok(json) = oc.run(Some(context), &["get", "statefulsets.apps", &ns, "-o", "json"]).await {
        out.extend(parse_workloads(&json, "sts")?);
    }
    if openshift {
        if let Ok(json) = oc.run(Some(context), &["get", "deploymentconfigs.apps.openshift.io", &ns, "-o", "json"]).await {
            out.extend(parse_workloads(&json, "dc")?);
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

/// Die Pods zu einem Selector, als Ausgabe von `oc get pods -o json`.
pub async fn selected_pods(oc: &Oc, context: &str, namespace: &str, selector: &[(String, String)]) -> Result<String, OcError> {
    let ns = format!("--namespace={namespace}");
    let labels = selector.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(",");
    oc.run(Some(context), &["get", "pods", &ns, &format!("--selector={labels}"), "-o", "json"]).await
}

/// Ein Workload als JSON, etwa `deployment/payment-api`.
pub async fn workload_json(oc: &Oc, context: &str, namespace: &str, target: &str) -> Result<Value, OcError> {
    let ns = format!("--namespace={namespace}");
    parse(&oc.run(Some(context), &["get", target, &ns, "-o", "json"]).await?)
}

/// Die bereiten Pods eines Workloads (JSON von `workload_json`), neueste zuerst.
pub async fn ready_pods(oc: &Oc, context: &str, namespace: &str, workload: &Value) -> Result<Vec<Value>, OcError> {
    let selector = workload_selector(workload);
    if selector.is_empty() {
        return Err(OcError::other("Der Workload wählt keine Pods aus."));
    }
    let v = parse(&selected_pods(oc, context, namespace, &selector).await?)?;
    let mut pods: Vec<Value> = items(&v).filter(|p| is_ready(p)).cloned().collect();
    pods.sort_by_key(|p| std::cmp::Reverse(text(p, "/metadata/creationTimestamp")));
    Ok(pods)
}

pub async fn configmaps(oc: &Oc, context: &str, namespace: &str) -> Result<Vec<ConfigMapInfo>, OcError> {
    let ns = format!("--namespace={namespace}");
    parse_configmaps(&oc.run(Some(context), &["get", "configmaps", &ns, "-o", "json"]).await?)
}

pub async fn secrets(oc: &Oc, context: &str, namespace: &str) -> Result<Vec<SecretInfo>, OcError> {
    let ns = format!("--namespace={namespace}");
    parse_secrets(&oc.run(Some(context), &["get", "secrets", &ns, "-o", "json"]).await?)
}

pub async fn secret(oc: &Oc, context: &str, namespace: &str, name: &str, key: &str) -> Result<SecretValue, OcError> {
    let ns = format!("--namespace={namespace}");
    secret_value(&oc.run(Some(context), &["get", "secret", name, &ns, "-o", "json"]).await?, key)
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
        assert_eq!((d.status.as_str(), d.severity, d.restarts, d.node.as_deref()), ("CrashLoopBackOff", "error", 7, Some("node-1")));
        assert_eq!(d.containers.len(), 2);
        assert!(d.containers[0].init && d.containers[0].state == "beendet: Completed");
        let worker = &d.containers[1];
        assert_eq!(worker.state, "wartet: CrashLoopBackOff");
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
        let e = parse_events(&json.to_string()).unwrap();
        assert_eq!(e.iter().map(|x| x.reason.as_str()).collect::<Vec<_>>(), vec!["BackOff", "Started", "Scheduled"]);
        assert!(e[0].warning && e[0].count == 12 && e[2].count == 1);
    }

    #[test]
    fn workloads_report_replicas_and_images() {
        let json = json!({"items": [{"metadata": {"name": "payment-api"}, "spec": {"replicas": 2,
            "template": {"spec": {"containers": [{"image": "registry.example/payment-api:1.42.0"}]}}},
            "status": {"readyReplicas": 1}}]});
        let w = parse_workloads(&json.to_string(), "deploy").unwrap().remove(0);
        assert_eq!((w.kind, w.replicas, w.ready), ("deploy", 2, 1));
        assert_eq!(w.images, vec!["registry.example/payment-api:1.42.0"]);
    }

    #[test]
    fn config_lists_hide_cluster_internals_and_secret_values() {
        let cms = json!({"items": [
            {"metadata": {"name": "kube-root-ca.crt"}, "data": {"ca.crt": "..."}},
            {"metadata": {"name": "payment-api-config"}, "data": {"LOG_LEVEL": "INFO"}, "binaryData": {"logo.png": "AAAA"}}
        ]});
        let c = parse_configmaps(&cms.to_string()).unwrap();
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].data["LOG_LEVEL"], "INFO");
        assert_eq!(c[0].data["logo.png"], "(binär)");

        let secrets = json!({"items": [
            {"metadata": {"name": "default-token-abc"}, "type": "kubernetes.io/service-account-token", "data": {"token": "eA=="}},
            {"metadata": {"name": "postgres-credentials"}, "type": "Opaque", "data": {"password": "czNjcjN0", "username": "YXBw"}}
        ]});
        let s = parse_secrets(&secrets.to_string()).unwrap();
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].keys, vec!["password", "username"]);
        assert!(!serde_json::to_string(&s).unwrap().contains("czNjcjN0"));

        let one = json!({"data": {"password": "czNjcjN0", "keystore": "//79/A=="}}).to_string();
        assert_eq!(secret_value(&one, "password").unwrap(), SecretValue { text: Some("s3cr3t".into()), bytes: 6 });
        assert_eq!(secret_value(&one, "keystore").unwrap(), SecretValue { text: None, bytes: 4 });
        assert!(secret_value(&one, "fehlt").is_err());
    }

    #[test]
    fn a_service_resolves_to_selector_and_target_port() {
        let svc = json!({"spec": {"selector": {"app": "payment-api"}, "ports": [
            {"name": "http", "port": 8080, "targetPort": "web"}, {"port": 9090, "targetPort": 9091}, {"port": 7000}]}}).to_string();
        let named = parse_service_target(&svc, 8080).unwrap();
        assert_eq!(named.selector, vec![("app".to_string(), "payment-api".to_string())]);
        assert_eq!(named.target_port, PortRef::Name("web".into()));
        assert_eq!(parse_service_target(&svc, 9090).unwrap().target_port, PortRef::Number(9091));
        assert_eq!(parse_service_target(&svc, 7000).unwrap().target_port, PortRef::Number(7000));
        assert_eq!(parse_service_target(&svc, 1234), None);
        let headless = json!({"spec": {"ports": [{"port": 8080}]}}).to_string();
        assert_eq!(parse_service_target(&headless, 8080), None);

        let deploy = json!({"spec": {"selector": {"matchLabels": {"app": "x"}}}}).to_string();
        assert_eq!(parse_workload_selector(&deploy), vec![("app".to_string(), "x".to_string())]);
        let dc = json!({"spec": {"selector": {"deploymentconfig": "x"}}}).to_string();
        assert_eq!(parse_workload_selector(&dc), vec![("deploymentconfig".to_string(), "x".to_string())]);
    }

    #[test]
    fn the_newest_ready_pod_is_picked() {
        let ready = |name: &str, created: &str| json!({
            "metadata": {"name": name, "creationTimestamp": created},
            "spec": {"containers": [{"ports": [{"name": "web", "containerPort": 8443}, {"containerPort": 9000}]}]},
            "status": {"phase": "Running", "conditions": [{"type": "Ready", "status": "True"}]}
        });
        let mut terminating = ready("neu-aber-endet", "2026-11-13T12:00:00Z");
        terminating["metadata"]["deletionTimestamp"] = json!("2026-11-13T12:05:00Z");
        let mut starting = ready("startet-noch", "2026-11-13T12:10:00Z");
        starting["status"]["conditions"] = json!([{"type": "Ready", "status": "False"}]);
        let pods = json!({"items": [ready("alt", "2026-11-13T09:00:00Z"), ready("neu", "2026-11-13T11:00:00Z"), terminating, starting]});
        let pick = pick_pod(&pods.to_string()).unwrap();
        assert_eq!(pick.name, "neu");
        assert_eq!(pick.ports, vec![("web".to_string(), 8443)]);
        assert_eq!(pick_pod(&json!({"items": []}).to_string()), None);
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
