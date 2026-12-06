//! Kubernetes-Objekte holen (`oc get … -o json`) und in ihrem JSON lesen, dazu Namen prüfen,
//! Workloads und Container benennen und die `oc`-Argumente bauen, die sie ändern oder in ihnen
//! etwas ausführen.
//!
//! Das ist die unterste Schicht für alles, was ocdeck im Cluster tut; sie braucht selbst nur `oc`.

use std::{collections::BTreeMap, fmt};

use base64::Engine;
use serde::{Deserialize, Serialize, Serializer};
use serde_json::Value;

use crate::{oc::Oc, Error};

/// Liest die JSON-Ausgabe von `oc`.
pub fn parse(json: &str) -> Result<Value, Error> {
    serde_json::from_str(json).map_err(|e| Error::other(format!("Unerwartete Ausgabe von oc: {e}")))
}

/// `oc get` im Namespace als JSON, etwa für `["deployment/payment-api"]` oder `["pods", "--selector=app=x"]`.
pub async fn get_json(oc: &Oc, context: &str, namespace: &str, what: &[&str]) -> Result<Value, Error> {
    parse(&oc.run(&Oc::in_namespace(context, namespace, &[&["get"], what].concat(), &["-o", "json"])).await?)
}

/// Die Pods, die ein Workload oder Service über seinen Selector auswählt. Ohne Selector sind es
/// keine (`oc get pods --selector=` gäbe alle Pods des Namespace zurück).
pub async fn pods_of(oc: &Oc, context: &str, namespace: &str, object: &Value) -> Result<Vec<Value>, Error> {
    let selector = selector(object);
    if selector.is_empty() {
        return Ok(Vec::new());
    }
    let labels = selector.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(",");
    let pods = get_json(oc, context, namespace, &["pods", &format!("--selector={labels}")]).await?;
    Ok(items(&pods).cloned().collect())
}

/// Der Text unter `pointer`.
pub fn str_at<'a>(v: &'a Value, pointer: &str) -> Option<&'a str> {
    v.pointer(pointer)?.as_str()
}

/// Der Text unter `pointer` als eigener `String`.
pub fn text(v: &Value, pointer: &str) -> Option<String> {
    str_at(v, pointer).map(str::to_string)
}

pub fn u64_at(v: &Value, pointer: &str) -> Option<u64> {
    v.pointer(pointer)?.as_u64()
}

pub fn i64_at(v: &Value, pointer: &str) -> Option<i64> {
    v.pointer(pointer)?.as_i64()
}

/// Eine Portnummer unter `pointer`; was nicht in einen Port passt, zählt nicht.
pub fn port_at(v: &Value, pointer: &str) -> Option<u16> {
    u16::try_from(u64_at(v, pointer)?).ok()
}

/// Steht unter `pointer` `true`? Fehlt der Wert, nein.
pub fn is_true(v: &Value, pointer: &str) -> bool {
    v.pointer(pointer).and_then(Value::as_bool) == Some(true)
}

/// Die Einträge einer Liste, wie `oc get KIND -o json` sie liefert.
pub fn items(v: &Value) -> impl Iterator<Item = &Value> {
    list(v, "/items")
}

pub fn list<'a>(v: &'a Value, pointer: &str) -> impl Iterator<Item = &'a Value> {
    v.pointer(pointer).and_then(Value::as_array).into_iter().flatten()
}

/// Der Eintrag `name` der Liste unter `pointer`, etwa ein Container oder eine Variable.
pub fn named<'a>(v: &'a Value, pointer: &str, name: &str) -> Option<&'a Value> {
    list(v, pointer).find(|e| str_at(e, "/name") == Some(name))
}

/// Die Zuordnung unter `pointer` (Labels, Selector, `data` einer ConfigMap) als Paare; Werte, die
/// kein Text sind, fehlen.
pub fn text_pairs(v: &Value, pointer: &str) -> Vec<(String, String)> {
    v.pointer(pointer)
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
        .collect()
}

/// Die Einträge eines Secrets als Bytes. Der API-Server nimmt unter `data` nur gültiges Base64 an;
/// ein Wert, der sich trotzdem nicht dekodieren lässt, zählt wie ein fehlender Schlüssel.
pub fn secret_data(secret: &Value) -> BTreeMap<String, Vec<u8>> {
    base64_entries(secret, "/data")
}

/// Die Einträge einer ConfigMap als Bytes: `data` ist Text, `binaryData` Base64 wie bei `secret_data`.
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

/// Die Bedingung `kind` (etwa `Ready`) unter `/status/conditions`, falls sie `status` hat.
pub fn condition<'a>(v: &'a Value, kind: &str, status: &str) -> Option<&'a Value> {
    list(v, "/status/conditions").find(|c| str_at(c, "/type") == Some(kind) && str_at(c, "/status") == Some(status))
}

/// Labels, mit denen ein Workload oder Service seine Pods auswählt: `matchLabels` bei Deployment und
/// StatefulSet, sonst der Selector selbst (Service, DeploymentConfig).
pub fn selector(object: &Value) -> Vec<(String, String)> {
    let matched = text_pairs(object, "/spec/selector/matchLabels");
    if matched.is_empty() { text_pairs(object, "/spec/selector") } else { matched }
}

/// Der erste Container im Pod-Template eines Workloads (`oc get deployment/NAME -o json`). Dort
/// läuft die App; Sidecars hängt der Cluster erst an die Pods selbst.
pub fn app_container(workload: &Value) -> Result<&Value, Error> {
    list(workload, "/spec/template/spec/containers").next().ok_or_else(|| Error::other("Der Workload hat keinen Container."))
}

fn is_dns_name(s: &str, allow_dots: bool) -> bool {
    let edge = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit();
    !s.is_empty()
        && s.len() <= 253
        && s.starts_with(edge)
        && s.ends_with(edge)
        && s.chars().all(|c| edge(c) || c == '-' || (allow_dots && c == '.'))
}

/// Name eines Pods, Service, Secrets usw.
pub fn valid_resource_name(s: &str) -> bool {
    is_dns_name(s, true)
}

pub fn valid_namespace(s: &str) -> bool {
    s.len() <= 63 && is_dns_name(s, false)
}

/// Kontextnamen sind frei wählbar; wichtig ist nur, dass sie nie als Option von `oc` gelesen werden können.
pub fn valid_context(s: &str) -> bool {
    !s.is_empty() && s.len() <= 300 && !s.starts_with('-') && !s.chars().any(|c| c.is_control() || c.is_whitespace())
}

// Für Namen aus Anfragen und Dateien: der Name, wenn er gültig ist, sonst ein Fehler, der sagt, welcher nicht passt.

pub fn check_context(context: &str) -> Result<&str, Error> {
    checked(context, valid_context, "Ungültiger Kontext.")
}

pub fn check_namespace(namespace: &str) -> Result<&str, Error> {
    checked(namespace, valid_namespace, "Ungültiger Namespace.")
}

pub fn check_name(name: &str) -> Result<&str, Error> {
    checked(name, valid_resource_name, "Ungültiger Name.")
}

pub(crate) fn checked<'a>(value: &'a str, valid: fn(&str) -> bool, problem: &str) -> Result<&'a str, Error> {
    if valid(value) {
        Ok(value)
    } else {
        Err(Error::invalid(problem))
    }
}

/// Die Arten von Workload, die ocdeck zeigt und ändert.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkloadKind {
    Deployment,
    StatefulSet,
    /// Gibt es nur auf OpenShift.
    DeploymentConfig,
}

impl WorkloadKind {
    const ALL: [Self; 3] = [Self::Deployment, Self::StatefulSet, Self::DeploymentConfig];

    /// Das Kürzel, unter dem die Oberfläche die Art kennt; `oc` versteht es auch.
    fn short(self) -> &'static str {
        match self {
            Self::Deployment => "deploy",
            Self::StatefulSet => "sts",
            Self::DeploymentConfig => "dc",
        }
    }

    /// Die Art in `deployment/NAME`.
    fn resource(self) -> &'static str {
        match self {
            Self::Deployment => "deployment",
            Self::StatefulSet => "statefulset",
            Self::DeploymentConfig => "deploymentconfig",
        }
    }

    /// Alle Workloads der Art, für `oc get`.
    pub fn plural(self) -> &'static str {
        match self {
            Self::Deployment => "deployments.apps",
            Self::StatefulSet => "statefulsets.apps",
            Self::DeploymentConfig => "deploymentconfigs.apps.openshift.io",
        }
    }

    /// Die Art zu einem Namen, wie `oc` ihn vor `/NAME` versteht, kurz oder lang.
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.short() == name || k.resource() == name)
    }

    /// So nennt `oc` den Workload `name` dieser Art, etwa `deployment/orders-api`.
    pub fn target(self, name: &str) -> String {
        format!("{}/{name}", self.resource())
    }
}

impl Serialize for WorkloadKind {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.short())
    }
}

/// Ziel eines Forwards, wie `oc port-forward` es nimmt.
#[derive(Debug, PartialEq)]
pub enum ForwardTarget<'a> {
    Service(&'a str),
    Pod(&'a str),
    Workload(WorkloadKind, &'a str),
}

impl<'a> ForwardTarget<'a> {
    /// Aus `svc/NAME`, `pod/NAME` oder einem Workload wie `deploy/NAME`; `None` für alles andere.
    pub fn parse(target: &'a str) -> Option<Self> {
        let (kind, name) = target.split_once('/').filter(|(_, name)| valid_resource_name(name))?;
        Some(match kind {
            "svc" | "service" => Self::Service(name),
            "pod" => Self::Pod(name),
            _ => Self::Workload(WorkloadKind::parse(kind)?, name),
        })
    }
}

/// Ein Workload in einem Namespace eines Clusters, mit geprüften Namen. In Anfragen, Antworten und
/// Dateien steht er so, wie `oc` ihn nennt: `{context, namespace, target}`, `target` etwa
/// `deployment/orders-api`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(into = "WorkloadTarget", try_from = "WorkloadTarget")]
pub struct WorkloadRef {
    context: String,
    namespace: String,
    kind: WorkloadKind,
    name: String,
}

impl WorkloadRef {
    /// Aus `deployment/NAME` oder `deploy/NAME`.
    pub fn new(context: &str, namespace: &str, target: &str) -> Result<Self, Error> {
        let (context, namespace) = (check_context(context)?, check_namespace(namespace)?);
        let Some(ForwardTarget::Workload(kind, name)) = ForwardTarget::parse(target) else {
            return Err(Error::invalid(format!("„{target}“ ist kein Workload.")));
        };
        Ok(Self { context: context.into(), namespace: namespace.into(), kind, name: name.into() })
    }

    pub fn context(&self) -> &str {
        &self.context
    }

    pub fn namespace(&self) -> &str {
        &self.namespace
    }

    pub fn kind(&self) -> WorkloadKind {
        self.kind
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// So nennt `oc` den Workload, etwa `deployment/orders-api`.
    pub fn target(&self) -> String {
        self.kind.target(&self.name)
    }

    /// Kennung über Cluster und Namespace hinweg, etwa für Zwischenspeicher und gemerkte Ports.
    pub fn key(&self) -> String {
        format!("{}|{}|{}", self.context, self.namespace, self.target())
    }

    /// Die Argumente für `oc VERB TARGET --namespace=… FLAGS`.
    pub fn args(&self, verb: &[&str], flags: &[&str]) -> Vec<String> {
        let target = self.target();
        Oc::in_namespace(&self.context, &self.namespace, &[verb, &[target.as_str()]].concat(), flags)
    }

    /// Der Workload, wie er gerade im Cluster steht.
    pub async fn get(&self, oc: &Oc) -> Result<Value, Error> {
        get_json(oc, &self.context, &self.namespace, &[&self.target()]).await
    }

    /// Die Pods des Workloads; `workload` ist er selbst, wie `get` ihn liefert.
    pub async fn pods(&self, oc: &Oc, workload: &Value) -> Result<Vec<Value>, Error> {
        pods_of(oc, &self.context, &self.namespace, workload).await
    }

    /// Die bereiten Pods des Workloads, der jüngste zuerst.
    pub async fn ready_pods(&self, oc: &Oc, workload: &Value) -> Result<Vec<Value>, Error> {
        // Ohne diesen Grund hieße es nur, gerade sei kein Pod bereit.
        if selector(workload).is_empty() {
            return Err(Error::other("Der Workload wählt keine Pods aus."));
        }
        Ok(candidates(self.pods(oc, workload).await?, is_ready))
    }

    /// `container` in `pod`, einem Pod des Workloads wie aus `pods`; ohne Angabe sein Standard-Container.
    pub fn pod(&self, pod: &Value, container: Option<&str>) -> Result<PodContainer, Error> {
        PodContainer::new(&self.context, &self.namespace, str_at(pod, "/metadata/name").unwrap_or_default(), container)
    }
}

#[derive(Serialize, Deserialize)]
struct WorkloadTarget {
    context: String,
    namespace: String,
    target: String,
}

impl From<WorkloadRef> for WorkloadTarget {
    fn from(w: WorkloadRef) -> Self {
        Self { target: w.target(), context: w.context, namespace: w.namespace }
    }
}

impl TryFrom<WorkloadTarget> for WorkloadRef {
    type Error = String;

    fn try_from(w: WorkloadTarget) -> Result<Self, String> {
        Self::new(&w.context, &w.namespace, &w.target).map_err(|e| e.message)
    }
}

/// Ein Container in einem Pod, mit geprüften Namen. Ohne Containernamen nimmt `oc` den
/// Standard-Container des Pods; so steht er auch für den ganzen Pod.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PodContainer {
    context: String,
    namespace: String,
    pod: String,
    container: Option<String>,
}

impl PodContainer {
    pub fn new(context: &str, namespace: &str, pod: &str, container: Option<&str>) -> Result<Self, Error> {
        let (context, namespace, pod) = (check_context(context)?, check_namespace(namespace)?, check_name(pod)?);
        let container = container.map(|c| checked(c, valid_resource_name, "Ungültiger Container.")).transpose()?;
        Ok(Self { context: context.into(), namespace: namespace.into(), pod: pod.into(), container: container.map(str::to_string) })
    }

    pub fn context(&self) -> &str {
        &self.context
    }

    pub fn namespace(&self) -> &str {
        &self.namespace
    }

    pub fn pod(&self) -> &str {
        &self.pod
    }

    pub fn container(&self) -> Option<&str> {
        self.container.as_deref()
    }

    /// So nennt `oc` den Pod: `pod/NAME`.
    pub fn target(&self) -> String {
        format!("pod/{}", self.pod)
    }

    /// Die Argumente für `oc exec FLAGS`, das `command` im Container ausführt.
    pub fn exec<S: AsRef<str>>(&self, flags: &[&str], command: &[S]) -> Vec<String> {
        let (pod, container) = (self.target(), self.container_flag());
        let target = [pod.as_str()].into_iter().chain(container.as_deref()).chain(["--"]);
        let tail: Vec<&str> = target.chain(command.iter().map(AsRef::as_ref)).collect();
        Oc::in_namespace(&self.context, &self.namespace, &[&["exec"], flags].concat(), &tail)
    }

    /// Die Argumente für `oc logs FLAGS` des Containers.
    pub fn logs(&self, flags: &[&str]) -> Vec<String> {
        let (pod, container) = (self.target(), self.container_flag());
        let tail: Vec<&str> = container.as_deref().into_iter().chain(flags.iter().copied()).chain([pod.as_str()]).collect();
        Oc::in_namespace(&self.context, &self.namespace, &["logs"], &tail)
    }

    /// `--container=NAME`, falls ein Container genannt ist.
    fn container_flag(&self) -> Option<String> {
        self.container.as_ref().map(|c| format!("--container={c}"))
    }
}

/// Ein Container eines Pods: seine Spezifikation und, sobald es ihn gibt, sein Zustand.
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

    /// Ein Init-Container, der neben der App weiterläuft (`restartPolicy: Always`).
    pub fn is_sidecar(&self) -> bool {
        self.init && str_at(self.spec, "/restartPolicy") == Some("Always")
    }

    /// Ein Teil seines Status, etwa `/state/waiting`; `None` auch, solange der Container nicht angelegt ist.
    pub fn status_at(&self, pointer: &str) -> Option<&'a Value> {
        self.status.and_then(|s| s.pointer(pointer))
    }
}

/// Die Container eines Pods, die Init-Container zuerst, jeweils in der Reihenfolge der Spezifikation.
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

/// Die Ports der Container eines Pods, ohne Init-Container.
pub fn pod_ports(pod: &Value) -> impl Iterator<Item = &Value> {
    list(pod, "/spec/containers").flat_map(|c| list(c, "/ports"))
}

/// Läuft der Pod und wird nicht gerade beendet?
pub fn is_running(pod: &Value) -> bool {
    pod.pointer("/metadata/deletionTimestamp").is_none() && str_at(pod, "/status/phase") == Some("Running")
}

/// Läuft der Pod, ist bereit und wird nicht gerade beendet?
pub fn is_ready(pod: &Value) -> bool {
    is_running(pod) && condition(pod, "Ready", "True").is_some()
}

/// Läuft der Pod, wird nicht gerade beendet und läuft in ihm ein Container (kein Init-Container),
/// dessen Spezifikation `runs` erfüllt? Bereit muss der Pod nicht sein.
pub fn runs_container(pod: &Value, runs: fn(&Value) -> bool) -> bool {
    is_running(pod) && containers(pod).any(|c| !c.init && runs(c.spec) && c.running())
}

/// Die Pods, für die `choose` gilt, der jüngste zuerst.
pub fn candidates(mut pods: Vec<Value>, choose: fn(&Value) -> bool) -> Vec<Value> {
    pods.retain(choose);
    pods.sort_by(|a, b| str_at(b, "/metadata/creationTimestamp").cmp(&str_at(a, "/metadata/creationTimestamp")));
    pods
}

/// Ein Port als Zahl oder als Name eines Container-Ports (`IntOrString`), etwa `targetPort` eines
/// Service oder `port` einer Probe.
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

    /// Die Nummer; einen Namen über `ports`, Einträge von `containers[].ports`.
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

/// Wohin ein Service seinen Port `port` weitergibt: `targetPort`, ohne Angabe derselbe Port.
/// `None`, wenn der Service `port` nicht hat.
pub fn target_port(service: &Value, port: u16) -> Option<PortRef> {
    let entry = list(service, "/spec/ports").find(|p| port_at(p, "/port") == Some(port))?;
    Some(PortRef::at(entry, "/targetPort").unwrap_or(PortRef::Number(port)))
}

/// Ein Port eines Service, der auf den gefragten Port im Pod zeigt.
struct ServiceHit<'a> {
    service: &'a str,
    port: u16,
    name: Option<&'a str>,
}

/// Über welche Routes und Ingresses `port` eines Pods von außerhalb des Clusters erreichbar ist,
/// etwa `Route orders-api`. Die Listen sind die JSON-Antworten von `oc get … -o json`.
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
    let get = |kind: &'static str| async move { get_json(oc, context, namespace, &[kind]).await.unwrap_or(Value::Null) };
    let (services, routes, ingresses) =
        tokio::join!(get("services"), get("routes.route.openshift.io"), get("ingresses.networking.k8s.io"));
    outside_paths(pod, port, &services, &routes, &ingresses)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn secrets_and_configmaps_are_read_as_bytes() {
        let secret = json!({"data": {"password": "czNjcjN0", "keystore": "//79/A==", "kaputt": "nicht base64!"}});
        let data = secret_data(&secret);
        assert_eq!(data.get("password").map(Vec::as_slice), Some(&b"s3cr3t"[..]));
        assert_eq!(data.get("keystore").map(Vec::as_slice), Some(&[0xff, 0xfe, 0xfd, 0xfc][..]));
        assert!(!data.contains_key("kaputt"), "ein unlesbarer Wert zählt wie ein fehlender Schlüssel");

        let configmap = json!({"data": {"LEVEL": "INFO"}, "binaryData": {"logo.png": "iVBO", "kaputt": "%%"}});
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
        let ready = |name: &str, created: &str| json!({
            "metadata": {"name": name, "creationTimestamp": created},
            "status": {"phase": "Running", "conditions": [{"type": "Ready", "status": "True"}]}
        });
        let mut terminating = ready("neu-aber-endet", "2026-11-13T12:00:00Z");
        terminating["metadata"]["deletionTimestamp"] = json!("2026-11-13T12:05:00Z");
        let mut starting = ready("startet-noch", "2026-11-13T12:10:00Z");
        starting["status"]["conditions"] = json!([{"type": "Ready", "status": "False"}]);
        let pods = vec![ready("alt", "2026-11-13T09:00:00Z"), ready("neu", "2026-11-13T11:00:00Z"), terminating, starting];
        let names: Vec<String> = candidates(pods, is_ready).iter().filter_map(|p| text(p, "/metadata/name")).collect();
        assert_eq!(names, ["neu", "alt"]);
    }

    #[test]
    fn names_never_look_like_an_option() {
        assert_eq!(ForwardTarget::parse("svc/postgres"), Some(ForwardTarget::Service("postgres")));
        assert_eq!(ForwardTarget::parse("deploy/payment-api"), Some(ForwardTarget::Workload(WorkloadKind::Deployment, "payment-api")));
        assert_eq!(ForwardTarget::parse("statefulset/kafka"), Some(ForwardTarget::Workload(WorkloadKind::StatefulSet, "kafka")));
        assert_eq!(ForwardTarget::parse("pod/payment-api-7c9d8b6f4-x2kqp"), Some(ForwardTarget::Pod("payment-api-7c9d8b6f4-x2kqp")));
        for bad in ["postgres", "svc/", "--kubeconfig=/etc/passwd", "svc/-x", "svc/Postgres", "secret/postgres"] {
            assert_eq!(ForwardTarget::parse(bad), None, "{bad}");
        }
        assert!(valid_namespace("payments-dev"));
        assert!(!valid_namespace("-n"));
        assert!(!valid_namespace("a.b"));
        assert!(valid_context("payments-dev/api-dev-example:6443/kube:admin"));
        assert!(!valid_context("--context"));
        assert!(!valid_context("a b"));
    }

    #[test]
    fn a_workload_is_named_like_oc_names_it() {
        let w = WorkloadRef::new("dev", "shop", "statefulset/kafka").unwrap();
        assert_eq!((w.kind(), w.name()), (WorkloadKind::StatefulSet, "kafka"));
        assert_eq!((w.target(), w.key()), ("statefulset/kafka".to_string(), "dev|shop|statefulset/kafka".to_string()));
        assert_eq!(serde_json::to_value(&w).unwrap(), json!({"context": "dev", "namespace": "shop", "target": "statefulset/kafka"}));
        assert_eq!(serde_json::to_value(WorkloadKind::DeploymentConfig).unwrap(), json!("dc"));
        assert_eq!(WorkloadRef::new("dev", "shop", "deploy/kafka").unwrap().target(), "deployment/kafka");
        assert_eq!(
            w.args(&["rollout", "restart"], &[]),
            ["--context=dev", "rollout", "restart", "statefulset/kafka", "--namespace=shop"]
        );
    }

    #[test]
    fn workloads_and_pods_are_only_built_from_valid_names() {
        let problem = |r: Result<WorkloadRef, Error>| r.unwrap_err().message;
        assert_eq!(problem(WorkloadRef::new("-x", "shop", "deploy/kafka")), "Ungültiger Kontext.");
        assert_eq!(problem(WorkloadRef::new("dev", "Shop", "deploy/kafka")), "Ungültiger Namespace.");
        assert_eq!(problem(WorkloadRef::new("dev", "shop", "svc/kafka")), "„svc/kafka“ ist kein Workload.");
        assert_eq!(problem(WorkloadRef::new("dev", "shop", "deploy/--all")), "„deploy/--all“ ist kein Workload.");
        // So auch aus einer Datei oder einer Anfrage.
        let read = serde_json::from_value::<WorkloadRef>(json!({"context": "dev", "namespace": "shop", "target": "deploy/-x"}));
        assert!(read.unwrap_err().to_string().contains("ist kein Workload"));

        assert!(PodContainer::new("dev", "shop", "kafka-0", Some("broker")).is_ok());
        assert_eq!(PodContainer::new("dev", "shop", "--all", None).unwrap_err().message, "Ungültiger Name.");
        assert_eq!(PodContainer::new("dev", "shop", "kafka-0", Some("-c")).unwrap_err().message, "Ungültiger Container.");
    }

    #[test]
    fn exec_names_pod_and_container_before_the_command() {
        let target = PodContainer::new("dev", "payments-dev", "payment-api-1", Some("app")).unwrap();
        assert_eq!(
            target.exec(&["--stdin", "--tty"], &["sh"]),
            ["--context=dev", "exec", "--stdin", "--tty", "--namespace=payments-dev", "pod/payment-api-1", "--container=app", "--", "sh"]
        );
        assert_eq!(
            target.logs(&["--tail=20"]),
            ["--context=dev", "logs", "--namespace=payments-dev", "--container=app", "--tail=20", "pod/payment-api-1"]
        );
        let pod = PodContainer::new("dev", "payments-dev", "payment-api-1", None).unwrap();
        assert_eq!(pod.exec(&[], &["sh"]), ["--context=dev", "exec", "--namespace=payments-dev", "pod/payment-api-1", "--", "sh"]);
    }

    /// `oc get pods --selector=` gäbe alle Pods des Namespace zurück, auch die anderer Workloads.
    #[tokio::test]
    async fn without_a_selector_there_are_no_pods() {
        let oc = Oc::new("/gibt/es/nicht/oc".into(), tokio::sync::broadcast::channel(16).0);
        let w = WorkloadRef::new("dev", "shop", "deployment/orders-api").unwrap();
        let workload = json!({"metadata": {"name": "orders-api"}, "spec": {"template": {}}});
        assert!(w.pods(&oc, &workload).await.unwrap().is_empty());
        assert_eq!(w.ready_pods(&oc, &workload).await.unwrap_err().message, "Der Workload wählt keine Pods aus.");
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
