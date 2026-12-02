//! Java-Code im Pod debuggen, mit Breakpoints aus der IDE.
//!
//! Den Debug-Agenten der JVM (JDWP) schaltet `JAVA_TOOL_OPTIONS` ein; die liest jede JVM beim Start,
//! egal wie das Image sie aufruft. Der Agent lauscht nur auf 127.0.0.1 im Pod: Andere Pods kommen
//! nicht an ihn heran, nur `oc port-forward` (Recht `pods/portforward`) und Container im selben Pod.
//! Wer sich verbindet, kann in der JVM beliebigen Code ausführen; deshalb nur in Dev-Umgebungen.
//! ocdeck hält den Forward offen, die IDE verbindet sich mit localhost.
//!
//! Eingeschaltet wird am Deployment (StatefulSet, DeploymentConfig); das startet seine Pods neu.
//! Der Agent bleibt an, bis „Beenden“ ihn wieder herausnimmt, auch über das Ende von ocdeck hinaus.
//! Steht `JAVA_TOOL_OPTIONS` schon anderswo (ConfigMap, `envFrom`, Image), lässt ocdeck es in Ruhe:
//! Ein eigener Wert am Container würde den vorhandenen verdecken.

use std::{collections::HashMap, net::TcpListener, sync::Mutex};

use serde::Serialize;
use serde_json::Value;

use crate::{
    cluster::{self, list, text},
    forward::ForwardManager,
    oc::{Oc, OcError},
    profiles::valid_resource_name,
};

/// Port des Agenten im Pod.
pub const REMOTE_PORT: u16 = 5005;
/// So steht der Agent in `JAVA_TOOL_OPTIONS`. Nur 127.0.0.1: von außen nur über `oc port-forward`.
pub const AGENT: &str = "-agentlib:jdwp=transport=dt_socket,server=y,suspend=n,address=127.0.0.1:5005";
const VAR: &str = "JAVA_TOOL_OPTIONS";
/// Ab hier sucht ocdeck einen freien lokalen Port; 5005 ist der übliche in IntelliJ.
const FIRST_LOCAL_PORT: u16 = 5005;
/// Profilname der Debug-Forwards beim `ForwardManager`. Kein echtes Profil hat ihn: Deren Kennungen
/// bestehen aus 12 Hex-Zeichen.
pub const FORWARD_PROFILE: &str = "debug";

/// Wie `JAVA_TOOL_OPTIONS` in einem Container gesetzt ist.
#[derive(Debug, PartialEq)]
pub enum ToolOptions {
    Unset,
    Value(String),
    /// Aus einer ConfigMap oder einem Secret (`valueFrom`). Daran ändert ocdeck nichts.
    FromSource,
}

pub fn tool_options(container: &Value) -> ToolOptions {
    match list(container, "/env").find(|e| text(e, "/name").as_deref() == Some(VAR)) {
        None => ToolOptions::Unset,
        Some(e) if e.get("valueFrom").is_some() => ToolOptions::FromSource,
        Some(e) => ToolOptions::Value(text(e, "/value").unwrap_or_default()),
    }
}

/// Hat der Container den Agenten von ocdeck?
pub fn has_agent(container: &Value) -> bool {
    matches!(tool_options(container), ToolOptions::Value(v) if v.contains(AGENT))
}

/// Läuft in einem Pod ein Container mit dem Agenten? Nur auf solche Pods zeigt der Forward.
pub fn pod_has_agent(pod: &Value) -> bool {
    list(pod, "/spec/containers").any(has_agent)
}

/// Der Wert mit dem Agenten. `Ok(None)`: Er ist schon drin.
pub fn with_agent(current: &ToolOptions) -> Result<Option<String>, String> {
    match current {
        ToolOptions::FromSource => Err(format!(
            "{VAR} kommt in diesem Container aus einer ConfigMap oder einem Secret. ocdeck ändert es dort nicht."
        )),
        ToolOptions::Value(v) if v.contains(AGENT) => Ok(None),
        ToolOptions::Value(v) if v.contains("jdwp") => {
            Err(format!("In {VAR} steht schon ein anderer Debug-Agent. Den bitte zuerst entfernen."))
        }
        ToolOptions::Value(v) if !v.trim().is_empty() => Ok(Some(format!("{} {AGENT}", v.trim_end()))),
        _ => Ok(Some(AGENT.to_string())),
    }
}

/// Der Wert ohne den Agenten. `None`: nichts zu tun; `Some(None)`: die Variable entfernen.
pub fn without_agent(current: &ToolOptions) -> Option<Option<String>> {
    let ToolOptions::Value(v) = current else { return None };
    if !v.contains(AGENT) {
        return None;
    }
    let rest = v.replace(AGENT, " ").split_whitespace().collect::<Vec<_>>().join(" ");
    Some((!rest.is_empty()).then_some(rest))
}

/// Der erste Container im Pod-Template eines Workloads (`oc get deployment/NAME -o json`). Dort
/// läuft die App; Sidecars hängt der Cluster erst an die Pods selbst.
pub fn app_container(workload: &Value) -> Option<&Value> {
    list(workload, "/spec/template/spec/containers").next()
}

/// Kommt `JAVA_TOOL_OPTIONS` im Container von woanders als aus `env`: aus einer ConfigMap oder einem
/// Secret über `envFrom` oder aus dem Image? Gefragt wird zuerst der laufende Pod selbst; geht das
/// nicht (kein `printenv` im Image, kein Recht auf `oc exec`), werden die Quellen von `envFrom`
/// durchgesehen. Was im Image steht, bleibt dann unbemerkt.
pub async fn set_elsewhere(oc: &Oc, context: &str, namespace: &str, container: &Value, pod: Option<&Value>) -> bool {
    let ns = format!("--namespace={namespace}");
    let name = text(container, "/name").unwrap_or_default();
    if let Some(pod) = pod.and_then(|p| text(p, "/metadata/name")).filter(|_| valid_resource_name(&name)) {
        let c = format!("--container={name}");
        match oc.run(Some(context), &["exec", &ns, &pod, &c, "--", "printenv", VAR]).await {
            Ok(value) => return !value.trim().is_empty(),
            // printenv endet mit 1, wenn es die Variable nicht gibt.
            Err(e) if e.message.ends_with("exit code 1") => return false,
            // Sonst ließ sich nicht nachsehen; dann wenigstens die Quellen von envFrom prüfen.
            Err(_) => {}
        }
    }
    for source in list(container, "/envFrom") {
        let prefix = text(source, "/prefix").unwrap_or_default();
        let Some(key) = VAR.strip_prefix(prefix.as_str()) else { continue };
        let (kind, source_name) = match (text(source, "/configMapRef/name"), text(source, "/secretRef/name")) {
            (Some(n), _) => ("configmap", n),
            (None, Some(n)) => ("secret", n),
            _ => continue,
        };
        if !valid_resource_name(&source_name) {
            continue;
        }
        // Nur die Schlüssel; Werte aus Secrets braucht es dafür nicht.
        let keys = r#"go-template={{range $k, $v := .data}}{{$k}}{{"\n"}}{{end}}"#;
        if let Ok(out) = oc.run(Some(context), &["get", kind, &source_name, &ns, "-o", keys]).await {
            if out.lines().any(|l| l.trim() == key) {
                return true;
            }
        }
    }
    false
}

/// Setzt oder entfernt `JAVA_TOOL_OPTIONS` am Workload. Das startet seine Pods neu.
pub async fn set_tool_options(
    oc: &Oc,
    context: &str,
    namespace: &str,
    target: &str,
    container: &str,
    value: Option<&str>,
) -> Result<(), OcError> {
    let ns = format!("--namespace={namespace}");
    let container = format!("--containers={container}");
    let assignment = match value {
        Some(v) => format!("{VAR}={v}"),
        None => format!("{VAR}-"),
    };
    oc.run(Some(context), &["set", "env", target, &ns, &container, &assignment]).await.map(|_| ())
}

/// Ein laufender Debug-Forward.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Session {
    pub context: String,
    pub namespace: String,
    /// z. B. `deployment/payment-api`.
    pub target: String,
    pub port: u16,
    /// Kennung des Forwards beim `ForwardManager` (Profil `debug`).
    pub forward_id: String,
}

/// Die Debug-Forwards dieser Sitzung von ocdeck.
#[derive(Default)]
pub struct Sessions {
    open: Mutex<HashMap<String, Session>>,
}

impl Sessions {
    pub fn list(&self) -> Vec<Session> {
        let mut out: Vec<Session> = self.open.lock().unwrap().values().cloned().collect();
        out.sort_by(|a, b| a.forward_id.cmp(&b.forward_id));
        out
    }

    /// Startet den Forward zum Agenten, falls er noch nicht läuft, und nennt den lokalen Port.
    pub fn connect(&self, forwards: &ForwardManager, context: &str, namespace: &str, target: &str) -> Result<Session, String> {
        let key = cluster::workload_key(context, namespace, target);
        let mut open = self.open.lock().unwrap();
        if let Some(s) = open.get(&key) {
            // Läuft schon; nach einem Fehlschlag (z. B. abgelaufene Anmeldung) neu ansetzen.
            forwards.start_extra(
                (FORWARD_PROFILE.into(), s.forward_id.clone()),
                context,
                namespace,
                target,
                REMOTE_PORT,
                s.port,
                pod_has_agent,
            );
            return Ok(s.clone());
        }
        let taken: Vec<u16> = open.values().map(|s| s.port).collect();
        let port = (FIRST_LOCAL_PORT..FIRST_LOCAL_PORT + 100)
            .find(|p| !taken.contains(p) && TcpListener::bind(("127.0.0.1", *p)).is_ok())
            .ok_or("Kein freier lokaler Port zwischen 5005 und 5104.")?;
        let session = Session {
            context: context.into(),
            namespace: namespace.into(),
            target: target.into(),
            port,
            forward_id: key.clone(),
        };
        forwards.start_extra((FORWARD_PROFILE.into(), key.clone()), context, namespace, target, REMOTE_PORT, port, pod_has_agent);
        open.insert(key, session.clone());
        Ok(session)
    }

    pub async fn disconnect(&self, forwards: &ForwardManager, context: &str, namespace: &str, target: &str) {
        let key = cluster::workload_key(context, namespace, target);
        let removed = self.open.lock().unwrap().remove(&key);
        if removed.is_some() {
            forwards.stop_forward(FORWARD_PROFILE, &key).await;
            forwards.forget_forward(FORWARD_PROFILE, &key);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn container(env: Value) -> Value {
        json!({"name": "app", "env": env})
    }

    #[test]
    fn the_agent_is_added_and_removed_without_touching_other_options() {
        let none = tool_options(&container(json!([{"name": "OTHER", "value": "x"}])));
        assert_eq!(none, ToolOptions::Unset);
        assert_eq!(with_agent(&none).unwrap().as_deref(), Some(AGENT));

        let heap = tool_options(&container(json!([{"name": "JAVA_TOOL_OPTIONS", "value": "-Xmx512m "}])));
        let on = with_agent(&heap).unwrap().unwrap();
        assert_eq!(on, format!("-Xmx512m {AGENT}"));
        assert_eq!(without_agent(&ToolOptions::Value(on.clone())), Some(Some("-Xmx512m".into())));
        assert_eq!(with_agent(&ToolOptions::Value(on)).unwrap(), None);

        assert_eq!(without_agent(&ToolOptions::Value(AGENT.into())), Some(None));
        assert_eq!(without_agent(&ToolOptions::Value("-Xmx1g".into())), None);
        assert_eq!(without_agent(&ToolOptions::Unset), None);
    }

    #[test]
    fn foreign_settings_are_left_alone() {
        let from_map = tool_options(&container(json!([{"name": "JAVA_TOOL_OPTIONS", "valueFrom": {"configMapKeyRef": {"name": "jvm", "key": "opts"}}}])));
        assert_eq!(from_map, ToolOptions::FromSource);
        assert!(with_agent(&from_map).is_err());
        let other_agent = ToolOptions::Value("-agentlib:jdwp=transport=dt_socket,server=y,address=*:8000".into());
        assert!(with_agent(&other_agent).is_err());
        assert!(!has_agent(&container(json!([{"name": "JAVA_TOOL_OPTIONS", "value": "-agentlib:jdwp=transport=dt_socket,address=*:5005"}]))));
    }

    #[test]
    fn only_pods_with_the_agent_are_targets() {
        let pod = |value: &str| json!({"spec": {"containers": [
            {"name": "proxy"},
            {"name": "app", "env": [{"name": "JAVA_TOOL_OPTIONS", "value": value}]}
        ]}});
        assert!(pod_has_agent(&pod(AGENT)));
        assert!(!pod_has_agent(&pod("-Xmx1g")));
        let workload = json!({"spec": {"template": {"spec": {"containers": [{"name": "app"}, {"name": "proxy"}]}}}});
        assert_eq!(app_container(&workload).and_then(|c| c.get("name")).and_then(Value::as_str), Some("app"));
    }
}
