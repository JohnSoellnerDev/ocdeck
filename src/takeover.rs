//! Verkehr aus dem Cluster zur App auf dem Rechner umleiten.
//!
//! ocdeck ändert dafür das Deployment, ähnlich wie beim Debuggen: Im Container läuft statt der App
//! der Weiterleiter (`relay/OcdeckRelay.java`), mit demselben Image, denselben Labels und Ports.
//! Service, Route und andere Pods bleiben, wie sie sind. Der Weiterleiter gibt jede Verbindung
//! über `oc port-forward` an ocdeck, und ocdeck reicht sie an die App auf `localhost` weiter.
//!
//! Die Klasse des Weiterleiters kommt über eine ConfigMap in den Pod und läuft mit dem Java aus dem
//! Image; ein fremdes Image braucht es nicht. Die Readiness-Probe fragt den Weiterleiter, ob die
//! lokale App antwortet: Bis sie läuft, bedient der alte Pod die Anfragen, danach der neue.
//! Liveness- und Startup-Probe sind draußen, damit ein Breakpoint auf dem Rechner keinen Neustart
//! auslöst. Es läuft ein Pod. Hat der Container keine Ports (etwa ein Consumer einer Queue), geht
//! der Workload stattdessen auf 0 Pods.
//!
//! Der alte Stand steht in der Annotation `ocdeck/local-before`, mit dem Nutzer, der umgeleitet
//! hat. „Zurück in den Cluster“ stellt ihn wieder her, auch von einem anderen ocdeck aus.

use std::{
    collections::BTreeMap,
    path::Path,
    sync::{
        atomic::{AtomicU64, AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};

use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::Notify,
    task::JoinHandle,
};

use crate::{
    cluster::{self, list, text},
    oc::{now_ms, Oc},
    Error,
};

/// Annotation mit dem Stand von vor dem Umleiten.
pub const MARK: &str = "ocdeck/local-before";
/// Diese Variablen liest jede JVM, also auch die des Weiterleiters. Ein anderer GC oder ein Agent der
/// App brächte ihn zum Absturz; während der Umleitung stehen sie deshalb leer im Container.
const JVM_VARS: &[&str] = &["JAVA_TOOL_OPTIONS", "JDK_JAVA_OPTIONS", "_JAVA_OPTIONS"];
/// Die übersetzte Klasse des Weiterleiters (siehe `relay/OcdeckRelay.java`).
pub const RELAY_CLASS: &[u8] = include_bytes!("../relay/OcdeckRelay.class");
const CLASS_NAME: &str = "OcdeckRelay";
const VOLUME: &str = "ocdeck-relay";
const MOUNT: &str = "/ocdeck-relay";
/// Erster Kandidat für Tunnel- und Health-Port im Pod.
const FIRST_PORT: u16 = 47990;
/// So viele Verbindungen hält ocdeck zum Weiterleiter offen.
const POOL: usize = 4;
/// Schließt sich eine Tunnel-Verbindung schneller, lauscht im Pod noch niemand.
const QUICK_CLOSE: Duration = Duration::from_millis(1500);
const CONNECT_LOCAL: Duration = Duration::from_secs(2);

/// Der Stand vor dem Umleiten, soweit ocdeck ihn ändert.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Before {
    pub container: String,
    /// Wer umgeleitet hat (`oc whoami`).
    pub user: String,
    /// Seit wann, in Millisekunden seit 1970.
    pub since: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub replicas: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub args: Option<Value>,
    #[serde(rename = "readinessProbe", skip_serializing_if = "Option::is_none")]
    pub readiness: Option<Value>,
    #[serde(rename = "livenessProbe", skip_serializing_if = "Option::is_none")]
    pub liveness: Option<Value>,
    #[serde(rename = "startupProbe", skip_serializing_if = "Option::is_none")]
    pub startup: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lifecycle: Option<Value>,
    /// Die Einträge aus `env` für `JVM_VARS`, wie sie vorher waren.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env: Vec<Value>,
    /// Ports der App, auf denen der Weiterleiter lauscht. Leer: Der Workload ist nur auf 0 Pods.
    #[serde(default)]
    pub ports: Vec<u16>,
    /// Port, an dem die Readiness der lokalen App gemessen wird.
    #[serde(default)]
    pub ready: u16,
    #[serde(default)]
    pub tunnel: u16,
    #[serde(default)]
    pub health: u16,
}

/// Was in der Annotation steht, falls umgeleitet ist.
pub fn before(workload: &Value) -> Option<Before> {
    let raw = workload.pointer("/metadata/annotations").and_then(|a| a.get(MARK)).and_then(Value::as_str)?;
    serde_json::from_str(raw).ok()
}

/// Wer gerade umgeleitet hat, für die Liste der Workloads.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Mark {
    pub user: String,
    pub since: u64,
    /// Ohne Ports: Die Pods sind nur gestoppt.
    pub stopped_only: bool,
}

pub fn mark(workload: &Value) -> Option<Mark> {
    before(workload).map(|b| Mark { user: b.user, since: b.since, stopped_only: b.ports.is_empty() })
}

/// Name der ConfigMap mit dem Weiterleiter für einen Workload.
pub fn configmap_name(workload_name: &str) -> String {
    let mut name = format!("ocdeck-relay-{workload_name}");
    // Ein Name im Cluster hat höchstens 253 Zeichen. Die Grenze hier bleibt, wie sie ist: Über den
    // Namen findet ocdeck die ConfigMap einer laufenden Umleitung wieder.
    name.truncate(240);
    name.trim_end_matches(['-', '.']).to_string()
}

/// Die ConfigMap mit der Klasse. Sie gehört dem Workload und verschwindet mit ihm.
pub fn configmap(workload: &Value) -> Value {
    let name = text(workload, "/metadata/name").unwrap_or_default();
    let mut metadata = json!({"name": configmap_name(&name), "labels": {"app.kubernetes.io/managed-by": "ocdeck"}});
    if let (Some(api), Some(kind), Some(uid)) = (text(workload, "/apiVersion"), text(workload, "/kind"), text(workload, "/metadata/uid")) {
        metadata["ownerReferences"] = json!([{"apiVersion": api, "kind": kind, "name": name, "uid": uid}]);
    }
    json!({
        "apiVersion": "v1",
        "kind": "ConfigMap",
        "metadata": metadata,
        "binaryData": {format!("{CLASS_NAME}.class"): base64::engine::general_purpose::STANDARD.encode(RELAY_CLASS)},
    })
}

/// Port einer Probe als Zahl; benannte Ports werden über die Ports des Containers aufgelöst.
fn probe_port(probe: &Value, container: &Value) -> Option<u16> {
    let port = ["httpGet", "tcpSocket", "grpc"].iter().find_map(|k| probe.get(*k).and_then(|p| p.get("port")))?;
    match port {
        Value::Number(n) => n.as_u64().and_then(|n| u16::try_from(n).ok()),
        Value::String(s) => s.parse().ok().or_else(|| {
            list(container, "/ports")
                .find(|p| text(p, "/name").as_deref() == Some(s.as_str()))
                .and_then(|p| p.get("containerPort").and_then(Value::as_u64))
                .and_then(|n| u16::try_from(n).ok())
        }),
        _ => None,
    }
}

/// Die Ports der App: alle TCP-Ports des Containers und die ihrer Probes.
pub fn app_ports(container: &Value) -> Vec<u16> {
    let mut ports: Vec<u16> = list(container, "/ports")
        .filter(|p| text(p, "/protocol").is_none_or(|proto| proto == "TCP"))
        .filter_map(|p| p.get("containerPort").and_then(Value::as_u64))
        .filter_map(|n| u16::try_from(n).ok())
        .collect();
    for key in ["readinessProbe", "livenessProbe", "startupProbe"] {
        if let Some(port) = container.get(key).and_then(|p| probe_port(p, container)) {
            if !ports.contains(&port) {
                ports.push(port);
            }
        }
    }
    ports
}

/// Port, an dem gemessen wird, ob die App bereit ist: der der Readiness-, sonst der Startup-, dann der
/// Liveness-Probe, sonst `fallback`.
fn ready_port(container: &Value, fallback: u16) -> u16 {
    ["readinessProbe", "startupProbe", "livenessProbe"]
        .iter()
        .find_map(|k| container.get(*k).and_then(|p| probe_port(p, container)))
        .unwrap_or(fallback)
}

/// Java aus dem Befehl der App, falls dort ein Pfad steht; sonst `java` aus dem PATH des Images.
fn java_of(container: &Value) -> &str {
    list(container, "/command")
        .next()
        .and_then(Value::as_str)
        .filter(|c| *c == "java" || c.ends_with("/java"))
        .unwrap_or("java")
}

/// Der Patch (Strategic Merge) zum Umleiten und der alte Stand. `Ok(None)` als Patch: Es ist
/// schon von diesem Nutzer umgeleitet.
pub fn start_patch(workload: &Value, user: &str, now: u64) -> Result<(Option<Value>, Before), Error> {
    if crate::debug::before(workload).is_some() || list(workload, "/spec/template/spec/containers").any(crate::debug::has_agent) {
        return Err(Error::invalid("Im Dienst läuft gerade der Debugger. Erst das Debuggen beenden."));
    }
    if let Some(b) = before(workload) {
        if b.user != user {
            return Err(Error::invalid(format!("Der Dienst läuft schon lokal bei {}.", b.user)));
        }
        return Ok((None, b));
    }
    let container = cluster::app_container(workload).ok_or_else(|| Error::invalid("Der Workload hat keinen Container."))?;
    let name = text(container, "/name").unwrap_or_default();
    let replicas = workload.pointer("/spec/replicas").and_then(Value::as_u64).or(Some(1));
    let ports = app_ports(container);
    let mut old = Before { container: name.clone(), user: user.to_string(), since: now, replicas, ports: ports.clone(), ..Before::default() };
    let mut patch = json!({"spec": {}});
    if ports.is_empty() {
        patch["spec"]["replicas"] = json!(0);
    } else {
        let mut free = (FIRST_PORT..u16::MAX).filter(|p| !ports.contains(p));
        old.tunnel = free.next().unwrap_or(FIRST_PORT);
        old.health = free.next().unwrap_or(FIRST_PORT + 1);
        old.ready = ready_port(container, ports[0]);
        old.command = container.get("command").cloned();
        old.args = container.get("args").cloned();
        old.readiness = container.get("readinessProbe").cloned();
        old.liveness = container.get("livenessProbe").cloned();
        old.startup = container.get("startupProbe").cloned();
        old.lifecycle = container.get("lifecycle").cloned();
        old.env = list(container, "/env").filter(|e| text(e, "/name").is_some_and(|n| JVM_VARS.contains(&n.as_str()))).cloned().collect();
        let mut command: Vec<String> = [java_of(container), "-XX:+UseSerialGC", "-Xmx32m", "-Xss512k", "-XX:TieredStopAtLevel=1", "-XX:-UsePerfData", "-cp", MOUNT, CLASS_NAME]
            .iter()
            .map(|s| s.to_string())
            .collect();
        command.extend([old.tunnel, old.health, old.ready].iter().chain(ports.iter()).map(u16::to_string));
        // Erst nach drei Fehlschlägen nicht mehr bereit: Eine einzelne langsame Antwort (etwa wenn der
        // Knoten ausgelastet ist) soll den Dienst nicht für alle unterbrechen.
        let readiness = json!({
            "httpGet": {"path": "/ocdeck/ready", "port": old.health},
            "periodSeconds": 2,
            "timeoutSeconds": 5,
            "failureThreshold": 3,
            "successThreshold": 1
        });
        let c = json!({
            "name": name,
            "command": command,
            "args": null,
            "readinessProbe": crate::debug::replacing(&readiness, container.get("readinessProbe")),
            "livenessProbe": null,
            "startupProbe": null,
            "lifecycle": null,
            // Leer verdeckt auch Werte aus `envFrom` und dem Image.
            "env": JVM_VARS.iter().map(|n| json!({"name": n, "value": "", "valueFrom": null})).collect::<Vec<_>>(),
            "volumeMounts": [{"name": VOLUME, "mountPath": MOUNT, "readOnly": true}]
        });
        let cm = configmap_name(&text(workload, "/metadata/name").unwrap_or_default());
        patch["spec"]["replicas"] = json!(1);
        patch["spec"]["template"] = json!({"spec": {
            "containers": [c],
            "volumes": [{"name": VOLUME, "configMap": {"name": cm}}]
        }});
    }
    patch["metadata"] = json!({"annotations": {MARK: serde_json::to_string(&old).unwrap_or_default()}});
    Ok((Some(patch), old))
}

/// Der Patch zum Zurückholen: alles wie vorher, Annotation weg. `None`: Es ist nicht umgeleitet.
pub fn stop_patch(workload: &Value) -> Option<Value> {
    let old = before(workload)?;
    let mut patch = json!({"metadata": {"annotations": {MARK: null}}, "spec": {}});
    if let Some(r) = old.replicas {
        patch["spec"]["replicas"] = json!(r);
    }
    if !old.ports.is_empty() {
        let current = list(workload, "/spec/template/spec/containers").find(|c| text(c, "/name").as_deref() == Some(old.container.as_str()));
        // Was gerade im Container steht, ganz ersetzen statt mischen; was vorher fehlte, wird gelöscht.
        let restore = |key: &str, v: &Option<Value>| match v {
            Some(v) => crate::debug::replacing(v, current.and_then(|c| c.get(key))),
            None => Value::Null,
        };
        let c = json!({
            "name": old.container,
            "command": restore("command", &old.command),
            "args": restore("args", &old.args),
            "readinessProbe": restore("readinessProbe", &old.readiness),
            "livenessProbe": restore("livenessProbe", &old.liveness),
            "startupProbe": restore("startupProbe", &old.startup),
            "lifecycle": restore("lifecycle", &old.lifecycle),
            "env": original_env(&old),
            "volumeMounts": [{"mountPath": MOUNT, "$patch": "delete"}]
        });
        patch["spec"]["template"] = json!({"spec": {
            "containers": [c],
            "volumes": [{"name": VOLUME, "$patch": "delete"}]
        }});
    }
    Some(patch)
}

/// Die Einträge für `JVM_VARS` wie vorher, als Teil eines Strategic-Merge-Patches: Was es gab,
/// kommt genau so zurück, was fehlte, wird gelöscht.
fn original_env(old: &Before) -> Vec<Value> {
    JVM_VARS
        .iter()
        .map(|name| match old.env.iter().find(|e| text(e, "/name").as_deref() == Some(*name)) {
            Some(entry) => {
                let mut e = entry.clone();
                for key in ["value", "valueFrom"] {
                    if e.get(key).is_none() {
                        e[key] = Value::Null;
                    }
                }
                e
            }
            None => json!({"name": name, "$patch": "delete"}),
        })
        .collect()
}

/// Der Container, wie er ohne Umleitung aussieht: Befehl, Argumente und Variablen der JVM aus der Annotation.
pub fn original_container(workload: &Value) -> Option<Value> {
    let mut container = cluster::app_container(workload)?.clone();
    if let Some(old) = before(workload).filter(|b| !b.ports.is_empty()) {
        let obj = container.as_object_mut()?;
        for (key, value) in [("command", old.command), ("args", old.args)] {
            match value {
                Some(v) => obj.insert(key.into(), v),
                None => obj.remove(key),
            };
        }
        if let Some(mounts) = obj.get_mut("volumeMounts").and_then(Value::as_array_mut) {
            mounts.retain(|m| m.get("mountPath").and_then(Value::as_str) != Some(MOUNT));
        }
        if let Some(env) = obj.get_mut("env").and_then(Value::as_array_mut) {
            env.retain(|e| !e.get("name").and_then(Value::as_str).is_some_and(|n| JVM_VARS.contains(&n)));
            env.extend(old.env.iter().cloned());
        }
    }
    Some(container)
}

/// Läuft in diesem Pod der Weiterleiter? Bereit muss er nicht sein: Das wird er erst, wenn ocdeck
/// verbunden ist und die lokale App antwortet.
pub fn is_relay_pod(pod: &Value) -> bool {
    let relays: Vec<String> = relay_containers(pod).collect();
    pod.pointer("/metadata/deletionTimestamp").is_none()
        && text(pod, "/status/phase").as_deref() == Some("Running")
        && list(pod, "/status/containerStatuses").any(|c| text(c, "/name").is_some_and(|n| relays.contains(&n)) && c.pointer("/state/running").is_some())
}

/// Warum der Weiterleiter in den Pods nicht startet, etwa weil das Image kein Java hat.
pub fn relay_problem(pods: &Value) -> Option<String> {
    for pod in cluster::items(pods) {
        let relays: Vec<String> = relay_containers(pod).collect();
        for status in list(pod, "/status/containerStatuses").filter(|c| text(c, "/name").is_some_and(|n| relays.contains(&n))) {
            let waiting = text(status, "/state/waiting/reason").unwrap_or_default();
            let message = text(status, "/state/waiting/message").unwrap_or_default();
            if waiting == "CreateContainerError" || waiting == "RunContainerError" || waiting == "StartError" {
                return Some(if message.contains("java") {
                    "Im Image des Dienstes gibt es kein Java; der Weiterleiter von ocdeck braucht es.".into()
                } else {
                    format!("Der Weiterleiter startet nicht: {message}")
                });
            }
            let restarts = status.get("restartCount").and_then(Value::as_u64).unwrap_or(0);
            if restarts >= 2 {
                let code = status.pointer("/lastState/terminated/exitCode").and_then(Value::as_i64).unwrap_or(0);
                return Some(format!("Der Weiterleiter bricht im Pod ab (Exit-Code {code}). Die Logs des Pods nennen den Grund."));
            }
        }
    }
    None
}

/// Legt die ConfigMap mit dem Weiterleiter an oder bringt sie auf den Stand dieser Version.
pub async fn put_configmap(oc: &Oc, context: &str, namespace: &str, workload: &Value, scratch: &Path) -> Result<(), Error> {
    let file = scratch.join(format!("relay-{}.json", uuid::Uuid::new_v4().simple()));
    crate::disk::write_private(&file, configmap(workload).to_string().as_bytes())
        .map_err(|e| Error::io(format!("{} lässt sich nicht schreiben: {e}", file.display())))?;
    let ns = format!("--namespace={namespace}");
    let path = file.display().to_string();
    let result = oc.run(Some(context), &["apply", &ns, "-f", &path]).await;
    let _ = std::fs::remove_file(&file);
    result.map(|_| ())
}

pub async fn delete_configmap(oc: &Oc, context: &str, namespace: &str, workload_name: &str) {
    let ns = format!("--namespace={namespace}");
    let name = configmap_name(workload_name);
    let _ = oc.run(Some(context), &["delete", "configmap", &name, &ns, "--ignore-not-found", "--wait=false"]).await;
}

/// Holt einen Workload zurück in den Cluster: Patch und ConfigMap. Mit `expected` (Nutzer,
/// Zeitpunkt) nur die eigene Umleitung, nicht eine, die inzwischen jemand anderes gestartet hat;
/// war er nicht (mehr) so umgeleitet, geschieht nichts. Ein Fehler heißt: Er ist noch umgeleitet,
/// außer bei `NotFound` (es gibt ihn nicht mehr).
/// Lassen sich danach nur die Pods mit dem Weiterleiter nicht löschen, kommt das als Hinweis zurück.
pub async fn restore(oc: &Oc, context: &str, namespace: &str, target: &str, expected: Option<(&str, u64)>) -> Result<Option<String>, Error> {
    let workload = cluster::workload_json(oc, context, namespace, target).await?;
    let Some(old) = before(&workload) else { return Ok(None) };
    if expected.is_some_and(|(user, since)| old.user != user || old.since != since) {
        return Ok(None);
    }
    let Some(patch) = stop_patch(&workload) else { return Ok(None) };
    crate::debug::apply(oc, context, namespace, target, &patch).await?;
    let name = text(&workload, "/metadata/name").unwrap_or_default();
    delete_configmap(oc, context, namespace, &name).await;
    // Ein StatefulSet ersetzt einen Pod, der nicht bereit ist, nicht von selbst durch das alte
    // Template; der Weiterleiter ist ohne ocdeck nie bereit. Also seine Pods löschen.
    if target.starts_with("statefulset/") && !old.ports.is_empty() {
        if let Err(e) = delete_relay_pods(oc, context, namespace, &workload).await {
            return Ok(Some(format!(
                "{name} ist zurück im Cluster, aber die Pods mit dem Weiterleiter ließen sich nicht löschen; das StatefulSet ersetzt sie nicht von selbst. {}",
                e.message
            )));
        }
    }
    Ok(None)
}

/// Löscht alle Pods mit dem Weiterleiter, auch wenn einer scheitert; der Fehler ist der erste.
async fn delete_relay_pods(oc: &Oc, context: &str, namespace: &str, workload: &Value) -> Result<(), Error> {
    let selector = cluster::workload_selector(workload);
    let pods = cluster::parse(&cluster::selected_pods(oc, context, namespace, &selector).await?)?;
    let ns = format!("--namespace={namespace}");
    let mut result = Ok(());
    for name in cluster::items(&pods).filter(|p| relay_containers(p).next().is_some()).filter_map(|p| text(p, "/metadata/name")) {
        let deleted = oc.run(Some(context), &["delete", "pod", &name, &ns, "--ignore-not-found", "--wait=false"]).await;
        result = result.and(deleted.map(|_| ()));
    }
    result
}

/// Läuft in einem der Pods (JSON von `oc get pods`) noch der Weiterleiter? Auch ein Pod, der gerade
/// beendet wird, zählt: Bis er weg ist, können ihn noch Anfragen erreichen.
pub fn has_relay_pods(pods: &Value) -> bool {
    cluster::items(pods).any(|p| relay_containers(p).next().is_some())
}

/// Container eines Pods, in denen der Weiterleiter läuft.
fn relay_containers(pod: &Value) -> impl Iterator<Item = String> + '_ {
    list(pod, "/spec/containers").filter(|c| list(c, "/command").any(|a| a.as_str() == Some(CLASS_NAME))).filter_map(|c| text(c, "/name"))
}

/// Wie es um den Tunnel steht.
#[derive(Default)]
pub struct Pool {
    /// Verbindungen, die gerade auf eine Aufgabe warten.
    idle: AtomicUsize,
    /// Verbindungen, die stehen (länger offen als `QUICK_CLOSE` oder mit einer Nachricht).
    alive: AtomicUsize,
    /// Wie viele Verbindungen aus dem Cluster schon zur App gingen.
    pub served: AtomicU64,
    /// Zuletzt hat die lokale App eine Verbindung angenommen, für eine Anfrage oder eine Probe.
    pub app_ms: AtomicU64,
    wake: Notify,
}

impl Pool {
    /// Steht mindestens eine Verbindung zum Weiterleiter?
    pub fn connected(&self) -> bool {
        self.alive.load(Ordering::SeqCst) > 0
    }
}

/// Hält Verbindungen zum Weiterleiter offen. `tunnel` ist der lokale Port des Forwards zum
/// Tunnel-Port im Pod, `ports` legt Ports der App auf andere lokale Ports.
pub fn spawn_pool(tunnel: u16, ports: BTreeMap<u16, u16>, pool: Arc<Pool>) -> JoinHandle<()> {
    tokio::spawn(async move {
        let ports = Arc::new(ports);
        let mut failures: u32 = 0;
        loop {
            while pool.idle.load(Ordering::SeqCst) < POOL {
                match TcpStream::connect(("127.0.0.1", tunnel)).await {
                    Ok(stream) => {
                        let _ = stream.set_nodelay(true);
                        pool.idle.fetch_add(1, Ordering::SeqCst);
                        let (pool, ports) = (pool.clone(), ports.clone());
                        tokio::spawn(async move { serve_tunnel(stream, &ports, &pool).await });
                    }
                    Err(_) => break,
                }
            }
            if pool.connected() {
                failures = 0;
                // Bis eine Verbindung ihre Aufgabe bekommt oder abbricht.
                let _ = tokio::time::timeout(Duration::from_secs(1), pool.wake.notified()).await;
            } else {
                // Brechen die Verbindungen sofort wieder ab, lauscht im Pod noch niemand (der Weiterleiter
                // startet noch): langsamer versuchen, sonst flutete ocdeck `oc port-forward` mit Versuchen.
                failures = (failures + 1).min(5);
                tokio::time::sleep(Duration::from_millis(400 * u64::from(failures))).await;
            }
        }
    })
}

/// Eine Verbindung zum Weiterleiter, bis sie eine Verbindung zur App getragen hat oder abbricht.
async fn serve_tunnel(mut stream: TcpStream, ports: &BTreeMap<u16, u16>, pool: &Pool) {
    let mut idle = true;
    let mut alive = false;
    let opened = tokio::time::Instant::now();
    let release = |idle: &mut bool, alive: &mut bool| {
        if std::mem::take(idle) {
            pool.idle.fetch_sub(1, Ordering::SeqCst);
        }
        if std::mem::take(alive) {
            pool.alive.fetch_sub(1, Ordering::SeqCst);
        }
        pool.wake.notify_one();
    };
    loop {
        let read = if alive {
            stream.read_u8().await
        } else {
            match tokio::time::timeout(QUICK_CLOSE.saturating_sub(opened.elapsed()), stream.read_u8()).await {
                Ok(r) => r,
                Err(_) => {
                    alive = true;
                    pool.alive.fetch_add(1, Ordering::SeqCst);
                    continue;
                }
            }
        };
        let Ok(kind) = read else {
            release(&mut idle, &mut alive);
            return;
        };
        if !alive {
            alive = true;
            pool.alive.fetch_add(1, Ordering::SeqCst);
        }
        if kind == 0 {
            continue;
        }
        let Ok(port) = stream.read_u16().await else {
            release(&mut idle, &mut alive);
            return;
        };
        let local = ports.get(&port).copied().unwrap_or(port);
        let app = tokio::time::timeout(CONNECT_LOCAL, TcpStream::connect(("127.0.0.1", local))).await.ok().and_then(Result::ok);
        if app.is_some() {
            pool.app_ms.store(now_ms(), Ordering::SeqCst);
        }
        match (kind, app) {
            (2, app) => {
                if stream.write_u8(u8::from(app.is_some())).await.is_err() {
                    release(&mut idle, &mut alive);
                    return;
                }
            }
            (1, Some(mut app)) => {
                release(&mut idle, &mut alive);
                pool.served.fetch_add(1, Ordering::SeqCst);
                let _ = app.set_nodelay(true);
                if stream.write_u8(1).await.is_ok() {
                    let _ = tokio::io::copy_bidirectional(&mut stream, &mut app).await;
                }
                return;
            }
            _ => {
                release(&mut idle, &mut alive);
                let _ = stream.write_u8(0).await;
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workload() -> Value {
        json!({
            "apiVersion": "apps/v1",
            "kind": "Deployment",
            "metadata": {"name": "orders-api", "uid": "u-1", "annotations": {"other": "x"}},
            "spec": {"replicas": 3, "template": {"spec": {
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
        assert_eq!(old.ports, vec![8080, 8081]);
        assert_eq!(old.ready, 8081, "benannter Port der Readiness-Probe fehlt in ports, also die der Liveness-Probe");
        assert_eq!((old.tunnel, old.health), (47990, 47991));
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
        assert_eq!(old.env, vec![json!({"name": "JAVA_TOOL_OPTIONS", "valueFrom": {"configMapKeyRef": {"name": "jvm", "key": "opts"}}})]);
        let saved: Before = serde_json::from_str(patch["metadata"]["annotations"][MARK].as_str().unwrap()).unwrap();
        assert_eq!(saved, old);
        assert_eq!(saved.lifecycle, w["spec"]["template"]["spec"]["containers"][0].get("lifecycle").cloned());
    }

    #[test]
    fn coming_back_restores_what_was_there() {
        let mut w = workload();
        let (_, old) = start_patch(&w, "anna", 42).unwrap();
        w["metadata"]["annotations"][MARK] = json!(serde_json::to_string(&old).unwrap());
        // Wie im Cluster während der Umleitung: Probe des Weiterleiters, keine Liveness-Probe.
        let c = &mut w["spec"]["template"]["spec"]["containers"][0];
        c["readinessProbe"] = json!({"httpGet": {"path": "/ocdeck/ready", "port": 47991}});
        c.as_object_mut().unwrap().remove("livenessProbe");
        // Ein zweites Umleiten desselben Nutzers ändert nichts, ein anderer Nutzer wird abgewiesen.
        assert!(start_patch(&w, "anna", 43).unwrap().0.is_none());
        assert_eq!(start_patch(&w, "ben", 43).unwrap_err().message, "Der Dienst läuft schon lokal bei anna.");
        let patch = stop_patch(&w).unwrap();
        let c = &patch["spec"]["template"]["spec"]["containers"][0];
        assert_eq!(c["command"], json!(["/opt/java/bin/java", "-jar", "/app.jar"]));
        assert!(c["args"].is_null() && c["startupProbe"].is_null(), "fehlte vorher, wird also gelöscht");
        assert_eq!(c["livenessProbe"]["httpGet"]["port"], 8081);
        assert!(c["livenessProbe"].get("$patch").is_none(), "fehlt gerade, also ohne replace");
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
        assert!(patch["metadata"]["annotations"][MARK].is_null());
        assert!(stop_patch(&workload()).is_none());
    }

    #[test]
    fn without_ports_the_pods_only_stop() {
        let w = json!({"metadata": {"name": "worker"}, "spec": {"replicas": 2, "template": {"spec": {"containers": [{"name": "w"}]}}}});
        let (patch, old) = start_patch(&w, "anna", 1).unwrap();
        let patch = patch.unwrap();
        assert!(old.ports.is_empty());
        assert_eq!(patch["spec"]["replicas"], 0);
        assert!(patch["spec"].get("template").is_none());
        let mut w2 = w.clone();
        w2["metadata"]["annotations"] = json!({MARK: serde_json::to_string(&old).unwrap()});
        assert_eq!(stop_patch(&w2).unwrap(), json!({"metadata": {"annotations": {MARK: null}}, "spec": {"replicas": 2}}));
        assert!(mark(&w2).unwrap().stopped_only);
    }

    #[test]
    fn the_debugger_and_the_relay_exclude_each_other() {
        let mut w = workload();
        w["spec"]["template"]["spec"]["containers"][0]["env"] = json!([{"name": "JAVA_TOOL_OPTIONS", "value": crate::debug::AGENT}]);
        assert!(start_patch(&w, "anna", 1).unwrap_err().message.contains("Debugger"));
    }

    #[test]
    fn the_original_container_comes_back_from_the_annotation() {
        let mut w = workload();
        let (patch, old) = start_patch(&w, "anna", 42).unwrap();
        let c = &mut w["spec"]["template"]["spec"]["containers"][0];
        c["command"] = patch.unwrap()["spec"]["template"]["spec"]["containers"][0]["command"].clone();
        c["volumeMounts"] = json!([{"name": "data", "mountPath": "/data"}, {"name": VOLUME, "mountPath": MOUNT}]);
        c["env"] = json!([{"name": "A", "value": "1"}, {"name": "JAVA_TOOL_OPTIONS", "value": ""}, {"name": "JDK_JAVA_OPTIONS", "value": ""}]);
        w["metadata"]["annotations"][MARK] = json!(serde_json::to_string(&old).unwrap());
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
        let broken = json!({"items": [{"spec": {"containers": [{"name": "app", "command": ["java", CLASS_NAME]}]},
            "status": {"containerStatuses": [{"name": "app", "state": {"waiting": {"reason": "RunContainerError",
                "message": "exec: \"java\": executable file not found in $PATH"}}}]}}]});
        assert!(relay_problem(&broken).unwrap().contains("kein Java"));
    }

    #[test]
    fn the_configmap_carries_the_class_and_belongs_to_the_workload() {
        let cm = configmap(&workload());
        assert_eq!(cm["metadata"]["ownerReferences"][0]["uid"], "u-1");
        let data = cm["binaryData"]["OcdeckRelay.class"].as_str().unwrap();
        let bytes = base64::engine::general_purpose::STANDARD.decode(data).unwrap();
        assert_eq!(&bytes[..4], &[0xCA, 0xFE, 0xBA, 0xBE]);
        // Klassendatei für Java 8 (Version 52), damit sie in jedem Image läuft.
        assert_eq!(u16::from_be_bytes([bytes[6], bytes[7]]), 52);
        assert_eq!(configmap_name(&"x".repeat(300)).len(), 240);
    }

    /// Mit einem `oc`, das die Pods mit dem Weiterleiter eines StatefulSets nicht löschen darf.
    #[cfg(unix)]
    #[tokio::test]
    async fn returning_a_stateful_set_reports_relay_pods_it_cannot_delete() {
        use std::os::unix::fs::PermissionsExt;
        let mut redirected = workload();
        let (patch, _) = start_patch(&redirected, "anna", 42).unwrap();
        redirected["metadata"]["annotations"] = patch.unwrap()["metadata"]["annotations"].clone();
        let relay_pod = |name: &str| json!({"metadata": {"name": name}, "spec": {"containers": [{"name": "app", "command": ["java", "-cp", MOUNT, CLASS_NAME]}]}});
        let pods = json!({"items": [relay_pod("orders-api-0"), relay_pod("orders-api-1")]});
        let dir = std::env::temp_dir().join(format!("ocdeck-restore-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("workload.json"), redirected.to_string()).unwrap();
        std::fs::write(dir.join("pods.json"), pods.to_string()).unwrap();
        let script = format!(
            "#!/bin/sh\ncase \"$*\" in\n\
             *' get statefulset/orders-api '*) cat '{d}/workload.json' ;;\n\
             *' get pods '*) cat '{d}/pods.json' ;;\n\
             *' delete pod '*) echo \"$*\" >> '{d}/deleted'; echo 'Error from server (Forbidden): pods are forbidden' >&2; exit 1 ;;\n\
             esac\n",
            d = dir.display()
        );
        let fake_oc = dir.join("oc");
        std::fs::write(&fake_oc, script).unwrap();
        std::fs::set_permissions(&fake_oc, std::fs::Permissions::from_mode(0o755)).unwrap();
        let oc = Oc::new(fake_oc.display().to_string(), tokio::sync::broadcast::channel(16).0);
        let returned = restore(&oc, "dev", "shop", "statefulset/orders-api", None).await;
        let deleted = std::fs::read_to_string(dir.join("deleted")).unwrap_or_default();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(deleted.contains("orders-api-0") && deleted.contains("orders-api-1"), "{deleted}");
        let hint = returned.unwrap().expect("ein Hinweis auf die Pods");
        assert!(hint.contains("Weiterleiter") && hint.contains("Forbidden"), "{hint}");
    }

    /// Weiterleiter und Gegenstelle zusammen, mit einer echten JVM, falls es eine gibt.
    #[tokio::test]
    async fn a_connection_travels_through_the_relay_to_the_local_app() {
        if std::process::Command::new("java").arg("-version").output().is_err() {
            eprintln!("kein java, übersprungen");
            return;
        }
        let dir = std::env::temp_dir().join(format!("ocdeck-relay-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("OcdeckRelay.class"), RELAY_CLASS).unwrap();
        let free = || std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let (tunnel, health, app_port, local_app) = (free(), free(), free(), free());
        let mut relay = tokio::process::Command::new("java")
            .args(["-cp", &dir.display().to_string(), CLASS_NAME])
            .args([tunnel, health, app_port, app_port].map(|p| p.to_string()))
            .stdout(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        // Die lokale App: ein Echo mit Vorsilbe.
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", local_app)).await.unwrap();
        let app = tokio::spawn(async move {
            while let Ok((mut s, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut buf = [0u8; 64];
                    if let Ok(n) = s.read(&mut buf).await {
                        let _ = s.write_all(&[b"lokal:", &buf[..n]].concat()).await;
                    }
                });
            }
        });
        let ready = || async move {
            let Ok(mut s) = TcpStream::connect(("127.0.0.1", health)).await else { return String::new() };
            let _ = s.write_all(b"GET /ocdeck/ready HTTP/1.1\r\nHost: x\r\n\r\n").await;
            let mut out = String::new();
            let _ = s.read_to_string(&mut out).await;
            out
        };
        let until = |deadline: u64| tokio::time::Instant::now() + Duration::from_millis(deadline);
        // Ohne ocdeck ist der Pod nicht bereit.
        let end = until(15000);
        let mut first = String::new();
        while tokio::time::Instant::now() < end {
            first = ready().await;
            if !first.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        assert!(first.starts_with("HTTP/1.1 503") && first.contains("ocdeck ist nicht verbunden"), "{first}");

        // Trägt die einzige Verbindung von ocdeck gerade eine Anfrage, ist ocdeck trotzdem verbunden.
        let mut busy = TcpStream::connect(("127.0.0.1", tunnel)).await.unwrap();
        let client = TcpStream::connect(("127.0.0.1", app_port)).await.unwrap();
        assert_eq!(busy.read_u8().await.unwrap(), 1);
        assert_eq!(busy.read_u16().await.unwrap(), app_port);
        busy.write_u8(1).await.unwrap();
        let answer = ready().await;
        assert!(answer.starts_with("HTTP/1.1 503") && answer.contains("Alle Verbindungen von ocdeck sind belegt"), "{answer}");
        drop((busy, client));

        let pool = Arc::new(Pool::default());
        let task = spawn_pool(tunnel, BTreeMap::from([(app_port, local_app)]), pool.clone());
        let end = until(10000);
        let mut answer = String::new();
        while tokio::time::Instant::now() < end {
            answer = ready().await;
            if answer.starts_with("HTTP/1.1 200") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
        assert!(pool.connected());

        // Mehrere Verbindungen gleichzeitig, mehr als im Vorrat.
        let mut calls = Vec::new();
        for i in 0..10 {
            calls.push(tokio::spawn(async move {
                let mut s = TcpStream::connect(("127.0.0.1", app_port)).await.unwrap();
                s.write_all(format!("anfrage {i}").as_bytes()).await.unwrap();
                let mut out = String::new();
                let _ = tokio::time::timeout(Duration::from_secs(10), s.read_to_string(&mut out)).await;
                out
            }));
        }
        for (i, call) in calls.into_iter().enumerate() {
            assert_eq!(call.await.unwrap(), format!("lokal:anfrage {i}"));
        }
        assert!(pool.served.load(Ordering::SeqCst) >= 10);

        // Ist die App weg, ist der Pod nicht mehr bereit.
        app.abort();
        let end = until(10000);
        while tokio::time::Instant::now() < end {
            answer = ready().await;
            if answer.starts_with("HTTP/1.1 503") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        assert!(answer.starts_with("HTTP/1.1 503") && answer.contains("Die App antwortet nicht"), "{answer}");
        task.abort();
        let _ = relay.kill().await;
        std::fs::remove_dir_all(dir).unwrap();
    }
}
