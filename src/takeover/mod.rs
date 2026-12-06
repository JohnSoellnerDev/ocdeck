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

pub mod live;
pub mod tunnel;

use std::{collections::BTreeMap, path::Path};

use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{
    kube::{self, i64_at, list, port_at, str_at, text, u64_at, PortRef, WorkloadKind, WorkloadRef},
    local::JVM_VARS,
    oc::{now_ms, Oc},
    rework::{self, Remembered},
    Error,
};

/// Die übersetzte Klasse des Weiterleiters (siehe `relay/OcdeckRelay.java`).
const RELAY_CLASS: &[u8] = include_bytes!("../../relay/OcdeckRelay.class");
const CLASS_NAME: &str = "OcdeckRelay";
const VOLUME: &str = "ocdeck-relay";
const MOUNT: &str = "/ocdeck-relay";
/// Erster Kandidat für Tunnel- und Health-Port im Pod.
const FIRST_PORT: u16 = 47990;
/// Die Felder des Containers, die der Weiterleiter ersetzt oder herausnimmt. Wie sie vorher waren,
/// merkt sich `Relay`; beim Zurückholen kommen sie so wieder.
const REPLACED: [&str; 6] = ["command", "args", "readinessProbe", "livenessProbe", "startupProbe", "lifecycle"];

/// Der Stand vor dem Umleiten, soweit ocdeck ihn ändert; als JSON in `rework::REDIRECT`. Die Felder
/// von `Relay` stehen dort flach daneben, so wie jede Version von ocdeck sie liest und schreibt.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Before {
    container: String,
    /// Wer umgeleitet hat (`oc whoami`).
    pub user: String,
    /// Seit wann, in Millisekunden seit 1970.
    pub since: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    replicas: Option<u64>,
    /// `None`: Der Container hat keine Ports, der Workload ist nur auf 0 Pods.
    #[serde(flatten)]
    pub relay: Option<Relay>,
}

/// Der Weiterleiter im Pod: seine Ports und was er am Container ersetzt.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Relay {
    /// Ports der App, auf denen der Weiterleiter lauscht.
    pub ports: Vec<u16>,
    /// Port, an dem die Readiness der lokalen App gemessen wird.
    pub ready: u16,
    pub tunnel: u16,
    health: u16,
    /// Die Einträge aus `env` für `JVM_VARS`, wie sie vorher waren.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    env: Vec<Value>,
    /// Die Felder aus `REPLACED`, wie sie vorher waren.
    #[serde(flatten)]
    replaced: BTreeMap<String, Value>,
}

impl Remembered for Before {
    const KEY: &'static str = rework::REDIRECT;

    fn decode(text: &str) -> Option<Self> {
        let before: Self = serde_json::from_str(text).ok()?;
        // Ohne Weiterleiter fehlen die Ports oder stehen leer da; beides liest jede Version von
        // ocdeck als „nur gestoppt“.
        Some(Self { relay: before.relay.filter(|r| !r.ports.is_empty()), ..before })
    }

    fn encode(&self) -> String {
        rework::to_json(self)
    }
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
    Before::of(workload).map(|b| Mark { user: b.user, since: b.since, stopped_only: b.relay.is_none() })
}

/// Name der ConfigMap mit dem Weiterleiter für einen Workload.
fn configmap_name(workload_name: &str) -> String {
    let mut name = format!("ocdeck-relay-{workload_name}");
    // Ein Name im Cluster hat höchstens 253 Zeichen. Die Grenze hier bleibt, wie sie ist: Über den
    // Namen findet ocdeck die ConfigMap einer laufenden Umleitung wieder.
    name.truncate(240);
    name.trim_end_matches(['-', '.']).to_string()
}

/// Die ConfigMap mit der Klasse. Sie gehört dem Workload und verschwindet mit ihm.
fn configmap(workload: &Value) -> Value {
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
    let port = ["/httpGet/port", "/tcpSocket/port", "/grpc/port"].iter().find_map(|p| PortRef::at(probe, p))?;
    port.resolve(list(container, "/ports"))
}

/// Die Ports der App: alle TCP-Ports des Containers und die ihrer Probes.
pub fn app_ports(container: &Value) -> Vec<u16> {
    let mut ports: Vec<u16> = list(container, "/ports")
        .filter(|p| str_at(p, "/protocol").is_none_or(|proto| proto == "TCP"))
        .filter_map(|p| port_at(p, "/containerPort"))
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
    str_at(container, "/command/0").filter(|c| *c == "java" || c.ends_with("/java")).unwrap_or("java")
}

/// Ein Eintrag aus `env` für eine der `JVM_VARS`?
fn is_jvm_var(entry: &Value) -> bool {
    str_at(entry, "/name").is_some_and(|n| JVM_VARS.contains(&n))
}

impl Relay {
    /// Der Weiterleiter an Stelle von `container`, der auf `ports` lauscht (nicht leer).
    fn new(container: &Value, ports: Vec<u16>) -> Self {
        let mut free = (FIRST_PORT..u16::MAX).filter(|p| !ports.contains(p));
        Self {
            tunnel: free.next().unwrap_or(FIRST_PORT),
            health: free.next().unwrap_or(FIRST_PORT + 1),
            ready: ready_port(container, ports[0]),
            env: list(container, "/env").filter(|e| is_jvm_var(e)).cloned().collect(),
            replaced: rework::save_fields(container, &REPLACED),
            ports,
        }
    }

    /// Der Container im Patch zum Umleiten: Er startet den Weiterleiter statt der App.
    fn in_place_of(&self, container: &Value) -> Value {
        // Der Weiterleiter soll schnell stehen und den Pod wenig kosten: kleiner Heap, kleiner Stack
        // je Thread (er hat einen je Verbindung), ein einfacher GC und nur der schnelle JIT. Ohne
        // PerfData schreibt die JVM nichts nach /tmp.
        let mut command: Vec<String> = [java_of(container), "-XX:+UseSerialGC", "-Xmx32m", "-Xss512k", "-XX:TieredStopAtLevel=1", "-XX:-UsePerfData", "-cp", MOUNT, CLASS_NAME]
            .iter()
            .map(|s| s.to_string())
            .collect();
        command.extend([self.tunnel, self.health, self.ready].iter().chain(&self.ports).map(u16::to_string));
        // Erst nach drei Fehlschlägen nicht mehr bereit: Eine einzelne langsame Antwort (etwa wenn der
        // Knoten ausgelastet ist oder Tunnel abbrechen, siehe `notReady` in `OcdeckRelay`) soll den
        // Dienst nicht für alle unterbrechen.
        let readiness = json!({
            "httpGet": {"path": "/ocdeck/ready", "port": self.health},
            "periodSeconds": 2,
            "timeoutSeconds": 5,
            "failureThreshold": 3,
            "successThreshold": 1
        });
        let mut c = json!({
            "name": text(container, "/name").unwrap_or_default(),
            // Diese Variablen liest auch die JVM des Weiterleiters; ein anderer GC oder ein Agent der App
            // brächte ihn zum Absturz. Leer verdeckt auch Werte aus `envFrom` und dem Image.
            "env": JVM_VARS.iter().map(|n| rework::set_env(n, Some(""))).collect::<Vec<_>>(),
            "volumeMounts": [{"name": VOLUME, "mountPath": MOUNT, "readOnly": true}]
        });
        // Von `REPLACED` setzt der Weiterleiter nur Befehl und Readiness-Probe; der Rest gehört zur App
        // und fällt weg.
        for key in REPLACED {
            c[key] = Value::Null;
        }
        c["command"] = json!(command);
        c["readinessProbe"] = rework::replacing(&readiness, container.get("readinessProbe"));
        c
    }

    /// Die Einträge für `JVM_VARS` wie vorher, als Teil eines Strategic-Merge-Patches: Was es gab,
    /// kommt genau so zurück, was fehlte, wird gelöscht.
    fn original_env(&self) -> Vec<Value> {
        JVM_VARS
            .iter()
            .map(|name| match self.env.iter().find(|e| str_at(e, "/name") == Some(*name)) {
                Some(entry) => {
                    let mut e = entry.clone();
                    for key in ["value", "valueFrom"] {
                        if e.get(key).is_none() {
                            e[key] = Value::Null;
                        }
                    }
                    e
                }
                None => rework::set_env(name, None),
            })
            .collect()
    }
}

/// Der Patch (Strategic Merge) zum Umleiten und der alte Stand. `Ok(None)` als Patch: Es ist
/// schon von diesem Nutzer umgeleitet.
fn start_patch(workload: &Value, user: &str, now: u64) -> Result<(Option<Value>, Before), Error> {
    let active = rework::Active { debug: crate::debug::is_active(workload), redirect: rework::redirect_owner(workload), ..Default::default() };
    rework::allow(&active, rework::Action::Redirect { user })?;
    if let Some(b) = Before::of(workload) {
        return Ok((None, b));
    }
    let container = kube::app_container(workload)?;
    let ports = app_ports(container);
    let relay = (!ports.is_empty()).then(|| Relay::new(container, ports));
    let mut patch = json!({"spec": {"replicas": 0}});
    if let Some(relay) = &relay {
        let cm = configmap_name(&text(workload, "/metadata/name").unwrap_or_default());
        patch["spec"] = json!({"replicas": 1, "template": {"spec": {
            "containers": [relay.in_place_of(container)],
            "volumes": [{"name": VOLUME, "configMap": {"name": cm}}]
        }}});
    }
    let old = Before {
        container: text(container, "/name").unwrap_or_default(),
        user: user.to_string(),
        since: now,
        replicas: u64_at(workload, "/spec/replicas").or(Some(1)),
        relay,
    };
    old.remember(&mut patch);
    Ok((Some(patch), old))
}

/// Der Patch zum Zurückholen: alles wie vorher, Annotation weg. Findet sich weder der gemerkte
/// Container noch einer mit dem Weiterleiter, kommen trotzdem Anzahl, Volume und Annotation zurück.
/// `None`: Es ist nicht umgeleitet.
fn stop_patch(workload: &Value) -> Option<Value> {
    let old = Before::of(workload)?;
    let mut patch = json!({"spec": {}});
    if let Some(r) = old.replicas {
        patch["spec"]["replicas"] = json!(r);
    }
    if let Some(relay) = &old.relay {
        let mut spec = json!({"volumes": [{"name": VOLUME, "$patch": "delete"}]});
        if let Some(current) = rework::container(workload, Some(&old.container), runs_relay) {
            let mut c = json!({
                "name": text(current, "/name").unwrap_or_default(),
                "env": relay.original_env(),
                "volumeMounts": [{"mountPath": MOUNT, "$patch": "delete"}]
            });
            rework::restore_fields(&mut c, &REPLACED, &relay.replaced, current);
            spec["containers"] = json!([c]);
        }
        patch["spec"]["template"] = json!({"spec": spec});
    }
    Before::forget(&mut patch);
    Some(patch)
}

/// Der Container, wie er ohne Umleitung aussieht: Befehl, Argumente und Variablen der JVM aus der Annotation.
pub fn original_container(workload: &Value) -> Result<Value, Error> {
    let mut container = kube::app_container(workload)?.clone();
    let relay = Before::of(workload).and_then(|b| b.relay);
    if let (Some(relay), Some(obj)) = (relay, container.as_object_mut()) {
        for key in ["command", "args"] {
            match relay.replaced.get(key) {
                Some(v) => obj.insert(key.into(), v.clone()),
                None => obj.remove(key),
            };
        }
        if let Some(mounts) = obj.get_mut("volumeMounts").and_then(Value::as_array_mut) {
            mounts.retain(|m| str_at(m, "/mountPath") != Some(MOUNT));
        }
        if let Some(env) = obj.get_mut("env").and_then(Value::as_array_mut) {
            env.retain(|e| !is_jvm_var(e));
            env.extend(relay.env.iter().cloned());
        }
    }
    Ok(container)
}

/// Läuft in diesem Pod der Weiterleiter? Bereit muss er nicht sein: Das wird er erst, wenn ocdeck
/// verbunden ist und die lokale App antwortet.
pub fn is_relay_pod(pod: &Value) -> bool {
    kube::runs_container(pod, runs_relay)
}

/// Warum der Weiterleiter in den Pods nicht startet, etwa weil das Image kein Java hat.
pub fn relay_problem(pods: &[Value]) -> Option<String> {
    for pod in pods {
        for status in kube::containers(pod).filter(|c| !c.init && runs_relay(c.spec)).filter_map(|c| c.status) {
            let waiting = str_at(status, "/state/waiting/reason").unwrap_or_default();
            let message = str_at(status, "/state/waiting/message").unwrap_or_default();
            if matches!(waiting, "CreateContainerError" | "RunContainerError" | "StartError") {
                return Some(if message.contains("java") {
                    "Im Image des Dienstes gibt es kein Java; der Weiterleiter von ocdeck braucht es.".into()
                } else {
                    format!("Der Weiterleiter startet nicht: {message}")
                });
            }
            let restarts = u64_at(status, "/restartCount").unwrap_or(0);
            if restarts >= 2 {
                let code = i64_at(status, "/lastState/terminated/exitCode").unwrap_or(0);
                return Some(format!("Der Weiterleiter bricht im Pod ab (Exit-Code {code}). Die Logs des Pods nennen den Grund."));
            }
        }
    }
    None
}

/// Leitet den Workload um, wie er gerade im Cluster steht: erst die ConfigMap mit dem Weiterleiter,
/// dann der Patch. Hat derselbe Nutzer schon umgeleitet, bleibt alles, wie es ist. Gibt den Stand
/// von vorher zurück.
pub async fn redirect(oc: &Oc, w: &WorkloadRef, user: &str, scratch: &Path) -> Result<Before, Error> {
    // Frisch gelesen: Bis hierher kann jemand debuggen, umgeleitet oder neu ausgerollt haben.
    let workload = w.get(oc).await?;
    let (patch, old) = start_patch(&workload, user, now_ms())?;
    if let Some(patch) = patch {
        if old.relay.is_some() {
            put_configmap(oc, w, &workload, scratch).await?;
        }
        rework::apply(oc, w, &patch).await?;
    }
    Ok(old)
}

/// Legt die ConfigMap mit dem Weiterleiter an oder bringt sie auf den Stand dieser Version.
async fn put_configmap(oc: &Oc, w: &WorkloadRef, workload: &Value, scratch: &Path) -> Result<(), Error> {
    let file = scratch.join(format!("relay-{}.json", uuid::Uuid::new_v4().simple()));
    crate::disk::write_private(&file, configmap(workload).to_string().as_bytes())?;
    let path = file.display().to_string();
    let result = oc.run(&Oc::in_namespace(w.context(), w.namespace(), &["apply"], &["-f", &path])).await;
    let _ = std::fs::remove_file(&file);
    result.map(|_| ())
}

async fn delete_configmap(oc: &Oc, w: &WorkloadRef) {
    let name = configmap_name(w.name());
    let _ = oc.run(&Oc::in_namespace(w.context(), w.namespace(), &["delete", "configmap", &name], &["--ignore-not-found", "--wait=false"])).await;
}

/// Holt einen Workload zurück in den Cluster: Patch und ConfigMap. Mit `expected` (Nutzer,
/// Zeitpunkt) nur die eigene Umleitung, nicht eine, die inzwischen jemand anderes gestartet hat;
/// war er nicht (mehr) so umgeleitet, geschieht nichts. Ein Fehler heißt: Er ist noch umgeleitet,
/// außer bei `NotFound` (es gibt ihn nicht mehr).
/// Lassen sich danach nur die Pods mit dem Weiterleiter nicht löschen, kommt das als Hinweis zurück.
pub async fn restore(oc: &Oc, w: &WorkloadRef, expected: Option<(&str, u64)>) -> Result<Option<String>, Error> {
    let workload = w.get(oc).await?;
    let Some(old) = Before::of(&workload) else { return Ok(None) };
    if expected.is_some_and(|(user, since)| old.user != user || old.since != since) {
        return Ok(None);
    }
    let Some(patch) = stop_patch(&workload) else { return Ok(None) };
    rework::apply(oc, w, &patch).await?;
    delete_configmap(oc, w).await;
    // Ein StatefulSet ersetzt einen Pod, der nicht bereit ist, nicht von selbst durch das alte
    // Template; der Weiterleiter ist ohne ocdeck nie bereit. Also seine Pods löschen.
    if w.kind() == WorkloadKind::StatefulSet && old.relay.is_some() {
        if let Err(e) = delete_relay_pods(oc, w, &workload).await {
            return Ok(Some(format!(
                "{} ist zurück im Cluster, aber die Pods mit dem Weiterleiter ließen sich nicht löschen; das StatefulSet ersetzt sie nicht von selbst. {}",
                w.name(), e.message
            )));
        }
    }
    Ok(None)
}

/// Löscht alle Pods mit dem Weiterleiter, auch wenn einer scheitert; der Fehler ist der erste.
async fn delete_relay_pods(oc: &Oc, w: &WorkloadRef, workload: &Value) -> Result<(), Error> {
    let pods = w.pods(oc, workload).await?;
    let mut result = Ok(());
    for name in pods.iter().filter(|p| carries_relay(p)).filter_map(|p| str_at(p, "/metadata/name")) {
        let deleted = oc.run(&Oc::in_namespace(w.context(), w.namespace(), &["delete", "pod", name], &["--ignore-not-found", "--wait=false"])).await;
        result = result.and(deleted.map(|_| ()));
    }
    result
}

/// Läuft in einem der Pods noch der Weiterleiter? Auch ein Pod, der gerade beendet wird, zählt: Bis
/// er weg ist, können ihn noch Anfragen erreichen.
pub fn has_relay_pods(pods: &[Value]) -> bool {
    pods.iter().any(carries_relay)
}

/// Ist der Pod für den Weiterleiter gebaut, ob der nun läuft oder nicht?
fn carries_relay(pod: &Value) -> bool {
    list(pod, "/spec/containers").any(runs_relay)
}

/// Startet der Container (aus der Spezifikation) den Weiterleiter?
fn runs_relay(container: &Value) -> bool {
    list(container, "/command").any(|a| a.as_str() == Some(CLASS_NAME))
}

#[cfg(test)]
mod tests {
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
        assert_eq!(relay.ready, 8081, "benannter Port der Readiness-Probe fehlt in ports, also die der Liveness-Probe");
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
        // In der Annotation stehen alle Felder flach nebeneinander, wie jede Version von ocdeck sie liest.
        let saved: Value = serde_json::from_str(patch["metadata"]["annotations"][rework::REDIRECT].as_str().unwrap()).unwrap();
        assert_eq!((&saved["user"], &saved["ports"], &saved["tunnel"]), (&json!("anna"), &json!([8080, 8081]), &json!(47990)));
        assert_eq!(saved["lifecycle"], w["spec"]["template"]["spec"]["containers"][0]["lifecycle"]);
        assert!(saved.get("args").is_none(), "fehlte vorher");
    }

    #[test]
    fn coming_back_restores_what_was_there() {
        let mut w = workload();
        let (_, old) = start_patch(&w, "anna", 42).unwrap();
        w["metadata"]["annotations"][rework::REDIRECT] = json!(serde_json::to_string(&old).unwrap());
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
        assert!(patch["metadata"]["annotations"][rework::REDIRECT].is_null());
        assert!(stop_patch(&workload()).is_none());

        // Heißt der Container inzwischen anders, gilt der mit dem Weiterleiter. Gibt es keinen,
        // kommen trotzdem Anzahl, Volume und Annotation zurück.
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
        // So steht es da, wenn eine andere Version von ocdeck die Pods gestoppt hat.
        w2["metadata"]["annotations"][rework::REDIRECT] = json!(r#"{"container":"w","user":"ben","since":1,"replicas":2,"ports":[],"ready":0,"tunnel":0,"health":0}"#);
        assert_eq!(Before::of(&w2).unwrap().relay, None);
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

    /// Ein `oc`, das `get` auf den Workload mit `workload` beantwortet, `get pods` mit `pods` und
    /// alles andere mit `other`; jeder Aufruf landet in `calls`.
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

    /// Mit einem `oc`, das die Pods mit dem Weiterleiter eines StatefulSets nicht löschen darf.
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
        let hint = returned.unwrap().expect("ein Hinweis auf die Pods");
        assert!(hint.contains("Weiterleiter") && hint.contains("Forbidden"), "{hint}");
    }

    #[tokio::test]
    async fn redirecting_reads_the_workload_itself_and_patches_what_it_found() {
        let mut current = workload();
        current["spec"]["replicas"] = json!(7);
        current["metadata"]["uid"] = json!("u-frisch");
        let calls = Arc::new(Mutex::new(Vec::new()));
        // Die ConfigMap, wie `oc apply -f` sie aus der Datei liest, solange es sie gibt.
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
        assert_eq!(called(&calls, "apply").len(), 1, "die ConfigMap mit dem Weiterleiter");
        // Die ConfigMap gehört dem Workload, wie er jetzt dasteht.
        assert_eq!(configmaps.lock().unwrap()[0]["metadata"]["ownerReferences"][0]["uid"], "u-frisch");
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
        for (current, expected) in [(debugging, "Debugger"), (taken, "läuft schon lokal bei ben.")] {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let oc = cluster("deployment/orders-api", current, json!({"items": []}), calls.clone(), |_| FakeReply::ok(""));
            let orders = WorkloadRef::new("dev", "shop", "deployment/orders-api").unwrap();
            let scratch = crate::disk::TempDir::new("redirect");
            let e = redirect(&oc, &orders, "anna", &scratch).await.unwrap_err();
            assert!(e.message.contains(expected), "{}", e.message);
            assert!(called(&calls, "apply").is_empty() && called(&calls, "patch").is_empty());
        }
    }
}
