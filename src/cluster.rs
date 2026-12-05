//! Liest Cluster-Inhalte über `oc ... -o json` und reduziert sie auf das, was die Oberfläche zeigt.

use std::collections::BTreeMap;

use base64::Engine;
use serde::Serialize;
use serde_json::Value;

use crate::{
    diagnose::{self, Diagnosis},
    kube::{self, condition, i64_at, is_true, items, list, port_at, str_at, text, u64_at, PortRef},
    oc::Oc,
    Error, ErrorKind,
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

pub fn parse_contexts(v: &Value) -> Vec<ContextInfo> {
    let current = str_at(v, "/current-context").unwrap_or_default();
    let mut out: Vec<ContextInfo> = list(v, "/contexts")
        .filter_map(|c| {
            let name = text(c, "/name")?;
            let cluster = text(c, "/context/cluster").unwrap_or_default();
            let server = kube::named(v, "/clusters", &cluster).and_then(|k| text(k, "/cluster/server")).unwrap_or_default();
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
    out
}

/// Funktioniert für Projekte (OpenShift) und für Namespaces, beide haben dieselbe Form.
pub fn parse_namespaces(v: &Value) -> Vec<NamespaceInfo> {
    let mut out: Vec<NamespaceInfo> = items(v)
        .filter_map(|i| {
            Some(NamespaceInfo {
                name: text(i, "/metadata/name")?,
                display_name: kube::annotation(i, "openshift.io/display-name").filter(|s| !s.is_empty()).map(str::to_string),
                phase: text(i, "/status/phase").unwrap_or_else(|| "Active".into()),
            })
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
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
    match status {
        "Running" if all_ready => Severity::Ok,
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

pub fn parse_pods(v: &Value) -> Vec<PodInfo> {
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

pub fn parse_services(v: &Value) -> Vec<ServiceInfo> {
    let mut out: Vec<ServiceInfo> = items(v)
        .filter_map(|s| {
            Some(ServiceInfo {
                name: text(s, "/metadata/name")?,
                kind: text(s, "/spec/type").unwrap_or_else(|| "ClusterIP".into()),
                ports: list(s, "/spec/ports")
                    .filter_map(|p| {
                        Some(ServicePort {
                            name: text(p, "/name").filter(|n| !n.is_empty()),
                            port: port_at(p, "/port")?,
                            target_port: PortRef::at(p, "/targetPort").map(|t| t.to_string()).unwrap_or_default(),
                            protocol: text(p, "/protocol").unwrap_or_else(|| "TCP".into()),
                        })
                    })
                    .collect(),
            })
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

pub fn parse_routes(v: &Value) -> Vec<RouteInfo> {
    let mut out: Vec<RouteInfo> = items(v)
        .filter_map(|r| {
            let host = str_at(r, "/spec/host").filter(|h| !h.is_empty())?;
            let scheme = if r.pointer("/spec/tls").is_some_and(|t| !t.is_null()) { "https" } else { "http" };
            let path = str_at(r, "/spec/path").unwrap_or_default();
            Some(RouteInfo {
                name: text(r, "/metadata/name")?,
                url: format!("{scheme}://{host}{path}"),
                service: text(r, "/spec/to/name"),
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

fn container_state(c: &Value) -> String {
    if c.pointer("/state/running").is_some() {
        "läuft".into()
    } else if let Some(w) = c.pointer("/state/waiting") {
        format!("wartet: {}", str_at(w, "/reason").unwrap_or("unbekannt"))
    } else if let Some(t) = c.pointer("/state/terminated") {
        format!("beendet: {}", termination(t).reason)
    } else {
        "unbekannt".into()
    }
}

/// Ein Pod (Ausgabe von `oc get pod NAME -o json`) mit seinen Containern, auch denen, die noch nicht
/// gestartet sind.
fn pod_detail(p: &Value) -> PodDetail {
    let containers = kube::containers(p)
        .map(|c| ContainerDetail {
            name: c.name.to_string(),
            image: text(c.spec, "/image").unwrap_or_default(),
            init: c.init,
            ready: c.status.is_some_and(|s| is_true(s, "/ready")),
            restarts: c.status.and_then(|s| u64_at(s, "/restartCount")).unwrap_or(0),
            state: c.status.map_or_else(|| "noch nicht gestartet".into(), container_state),
            last: c.status.and_then(|s| s.pointer("/lastState/terminated")).map(termination),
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
pub fn parse_events(v: &Value) -> Vec<EventInfo> {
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

pub fn parse_workloads(v: &Value, kind: &'static str) -> Vec<WorkloadInfo> {
    let mut out: Vec<WorkloadInfo> = items(v)
        .filter_map(|w| {
            Some(WorkloadInfo {
                kind,
                name: text(w, "/metadata/name")?,
                replicas: u64_at(w, "/spec/replicas").unwrap_or(1),
                ready: u64_at(w, "/status/readyReplicas").unwrap_or(0),
                images: list(w, "/spec/template/spec/containers").filter_map(|c| text(c, "/image")).collect(),
                debug: list(w, "/spec/template/spec/containers").any(crate::debug::has_agent),
                loggers_exposed: crate::actuator::exposed(w),
                local: crate::takeover::mark(w),
                problem: diagnose::workload(w),
            })
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// ConfigMaps ohne die vom Cluster selbst eingespielten Zertifikatsbündel.
pub fn parse_configmaps(v: &Value) -> Vec<ConfigMapInfo> {
    let mut out: Vec<ConfigMapInfo> = items(v)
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
    out
}

/// Secrets nur mit Namen und Schlüsseln, ohne Werte. Vom Cluster erzeugte Konto-Tokens bleiben draußen.
pub fn parse_secrets(v: &Value) -> Vec<SecretInfo> {
    let mut out: Vec<SecretInfo> = items(v)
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
    out
}

/// Einzelner Wert aus `oc get secret NAME -o json`.
pub fn secret_value(secret: &Value, key: &str) -> Result<SecretValue, Error> {
    let raw = secret
        .get("data")
        .and_then(|d| d.get(key))
        .and_then(Value::as_str)
        .ok_or_else(|| Error::other(format!("Der Schlüssel „{key}“ fehlt in diesem Secret.")))?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(raw)
        .map_err(|_| Error::other("Der Wert ist nicht lesbar kodiert."))?;
    let size = bytes.len();
    Ok(SecretValue { text: String::from_utf8(bytes).ok(), bytes: size })
}

/// Ein Port eines Service, der auf den gefragten Port im Pod zeigt.
struct ServiceHit<'a> {
    service: &'a str,
    port: u16,
    name: Option<&'a str>,
}

/// Über welche Routes und Ingresses `port` eines Pods von außerhalb des Clusters erreichbar ist,
/// etwa `Route orders-api`. Die Listen sind die JSON-Antworten von `oc get … -o json`.
pub fn outside_paths(pod: &Value, port: u16, services: &Value, routes: &Value, ingresses: &Value) -> Vec<String> {
    let labels = kube::labels(pod, "/metadata/labels");
    let mut hits: Vec<ServiceHit> = Vec::new();
    for svc in items(services) {
        let selector = kube::labels(svc, "/spec/selector");
        if selector.is_empty() || !selector.iter().all(|pair| labels.contains(pair)) {
            continue;
        }
        let Some(service) = str_at(svc, "/metadata/name") else { continue };
        for sp in list(svc, "/spec/ports") {
            let Some(number) = port_at(sp, "/port") else { continue };
            let target = PortRef::at(sp, "/targetPort").unwrap_or(PortRef::Number(number));
            if target.resolve(kube::pod_ports(pod)) == Some(port) {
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
        // Ohne Port geht die Route auf alle Ports des Service.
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

/// Wie `outside_paths`, mit den Listen aus dem Cluster. Fehlt eine (kein OpenShift, kein Recht),
/// zählt sie als leer.
pub async fn outside(oc: &Oc, context: &str, namespace: &str, pod: &Value, port: u16) -> Vec<String> {
    let get = |kind: &'static str| async move { kube::get_json(oc, context, namespace, &[kind]).await.unwrap_or(Value::Null) };
    let (services, routes, ingresses) =
        tokio::join!(get("services"), get("routes.route.openshift.io"), get("ingresses.networking.k8s.io"));
    outside_paths(pod, port, &services, &routes, &ingresses)
}

pub async fn contexts(oc: &Oc) -> Result<Vec<ContextInfo>, Error> {
    Ok(parse_contexts(&kube::parse(&oc.run(None, &["config", "view", "-o", "json"]).await?)?))
}

/// Name des angemeldeten Nutzers; dient zugleich als Prüfung, ob die Anmeldung noch gilt.
pub async fn whoami(oc: &Oc, context: &str) -> Result<String, Error> {
    let out = oc.run(Some(context), &["auth", "whoami", "-o", "jsonpath={.status.userInfo.username}"]).await?;
    Ok(out.trim().to_string())
}

/// Liefert die Projekte (OpenShift) oder ersatzweise die Namespaces.
/// `openshift` ist der bekannte Stand aus einem früheren Aufruf; die Rückgabe enthält den neuen.
pub async fn namespaces(
    oc: &Oc,
    context: &str,
    openshift: Option<bool>,
) -> Result<(Vec<NamespaceInfo>, bool), Error> {
    if openshift != Some(false) {
        match oc.run(Some(context), &["get", "projects.project.openshift.io", "-o", "json"]).await {
            Ok(json) => return Ok((parse_namespaces(&kube::parse(&json)?), true)),
            Err(e) if e.kind == ErrorKind::UnknownResource => {}
            Err(e) => return Err(e),
        }
    }
    let json = oc.run(Some(context), &["get", "namespaces", "-o", "json"]).await?;
    Ok((parse_namespaces(&kube::parse(&json)?), false))
}

pub async fn pods(oc: &Oc, context: &str, namespace: &str) -> Result<Vec<PodInfo>, Error> {
    Ok(parse_pods(&kube::get_json(oc, context, namespace, &["pods"]).await?))
}

pub async fn services(oc: &Oc, context: &str, namespace: &str) -> Result<Vec<ServiceInfo>, Error> {
    Ok(parse_services(&kube::get_json(oc, context, namespace, &["services"]).await?))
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

/// Deployments und StatefulSets, auf OpenShift zusätzlich DeploymentConfigs.
/// Fehlt für eine der Arten das Recht, bleibt sie einfach weg.
pub async fn workloads(oc: &Oc, context: &str, namespace: &str, openshift: bool) -> Result<Vec<WorkloadInfo>, Error> {
    let mut out = parse_workloads(&kube::get_json(oc, context, namespace, &["deployments.apps"]).await?, "deploy");
    if let Ok(v) = kube::get_json(oc, context, namespace, &["statefulsets.apps"]).await {
        out.extend(parse_workloads(&v, "sts"));
    }
    if openshift {
        if let Ok(v) = kube::get_json(oc, context, namespace, &["deploymentconfigs.apps.openshift.io"]).await {
            out.extend(parse_workloads(&v, "dc"));
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

pub async fn configmaps(oc: &Oc, context: &str, namespace: &str) -> Result<Vec<ConfigMapInfo>, Error> {
    Ok(parse_configmaps(&kube::get_json(oc, context, namespace, &["configmaps"]).await?))
}

pub async fn secrets(oc: &Oc, context: &str, namespace: &str) -> Result<Vec<SecretInfo>, Error> {
    Ok(parse_secrets(&kube::get_json(oc, context, namespace, &["secrets"]).await?))
}

pub async fn secret(oc: &Oc, context: &str, namespace: &str, name: &str, key: &str) -> Result<SecretValue, Error> {
    secret_value(&kube::get_json(oc, context, namespace, &["secret", name]).await?, key)
}

pub async fn routes(oc: &Oc, context: &str, namespace: &str) -> Result<Vec<RouteInfo>, Error> {
    Ok(parse_routes(&kube::get_json(oc, context, namespace, &["routes.route.openshift.io"]).await?))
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
        let ctx = parse_contexts(&cfg);
        assert_eq!(ctx.len(), 2);
        assert!(ctx[0].current);
        assert_eq!(ctx[0].server, "https://api.dev.example.internal:6443");
        assert_eq!(ctx[0].namespace.as_deref(), Some("payments-dev"));
        assert_eq!(ctx[1].server, "");
    }

    #[test]
    fn an_empty_kubeconfig_has_no_contexts() {
        let cfg = json!({"clusters": null, "contexts": null, "current-context": ""});
        assert!(parse_contexts(&cfg).is_empty());
    }

    #[test]
    fn projects_and_namespaces_share_one_parser() {
        let projects = json!({"items": [
            {"kind": "Project", "metadata": {"name": "payments-test",
                "annotations": {"openshift.io/display-name": "Payments Test"}}, "status": {"phase": "Active"}},
            {"kind": "Project", "metadata": {"name": "orders-dev", "annotations": {"openshift.io/display-name": ""}},
                "status": {"phase": "Terminating"}}
        ]});
        let ns = parse_namespaces(&projects);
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
        let e = parse_events(&json);
        assert_eq!(e.iter().map(|x| x.reason.as_str()).collect::<Vec<_>>(), vec!["BackOff", "Started", "Scheduled"]);
        assert!(e[0].warning && e[0].count == 12 && e[2].count == 1);
    }

    #[test]
    fn workloads_report_replicas_and_images() {
        let json = json!({"items": [{"metadata": {"name": "payment-api"}, "spec": {"replicas": 2,
            "template": {"spec": {"containers": [{"image": "registry.example/payment-api:1.42.0"}]}}},
            "status": {"readyReplicas": 1}}]});
        let w = parse_workloads(&json, "deploy").remove(0);
        assert_eq!((w.kind, w.replicas, w.ready), ("deploy", 2, 1));
        assert_eq!(w.images, vec!["registry.example/payment-api:1.42.0"]);
    }

    #[test]
    fn config_lists_hide_cluster_internals_and_secret_values() {
        let cms = json!({"items": [
            {"metadata": {"name": "kube-root-ca.crt"}, "data": {"ca.crt": "..."}},
            {"metadata": {"name": "payment-api-config"}, "data": {"LOG_LEVEL": "INFO"}, "binaryData": {"logo.png": "AAAA"}}
        ]});
        let c = parse_configmaps(&cms);
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].data["LOG_LEVEL"], "INFO");
        assert_eq!(c[0].data["logo.png"], "(binär)");

        let secrets = json!({"items": [
            {"metadata": {"name": "default-token-abc"}, "type": "kubernetes.io/service-account-token", "data": {"token": "eA=="}},
            {"metadata": {"name": "postgres-credentials"}, "type": "Opaque", "data": {"password": "czNjcjN0", "username": "YXBw"}}
        ]});
        let s = parse_secrets(&secrets);
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].keys, vec!["password", "username"]);
        assert!(!serde_json::to_string(&s).unwrap().contains("czNjcjN0"));

        let one = json!({"data": {"password": "czNjcjN0", "keystore": "//79/A=="}});
        assert_eq!(secret_value(&one, "password").unwrap(), SecretValue { text: Some("s3cr3t".into()), bytes: 6 });
        assert_eq!(secret_value(&one, "keystore").unwrap(), SecretValue { text: None, bytes: 4 });
        assert!(secret_value(&one, "fehlt").is_err());
    }

    #[test]
    fn services_list_their_ports() {
        let svc = json!({"items": [{"metadata": {"name": "postgres"}, "spec": {"type": "ClusterIP", "ports": [
            {"name": "pg", "port": 5432, "targetPort": "postgres", "protocol": "TCP"},
            {"port": 9187, "targetPort": 9187}]}}]});
        let s = parse_services(&svc).remove(0);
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
        let r = parse_routes(&routes);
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
