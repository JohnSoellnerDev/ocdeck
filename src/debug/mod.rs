//! Java-Code im Pod debuggen, mit Breakpoints aus der IDE.
//!
//! Den Debug-Agenten der JVM (JDWP) schaltet `JAVA_TOOL_OPTIONS` ein; die liest jede JVM beim Start,
//! egal wie das Image sie aufruft. Der Agent lauscht nur auf 127.0.0.1 im Pod: Andere Pods kommen
//! nicht an ihn heran, nur `oc port-forward` (Recht `pods/portforward`) und Container im selben Pod.
//! Wer sich verbindet, kann in der JVM beliebigen Code ausführen; deshalb nur in Dev-Umgebungen.
//!
//! Die IDE wartet auf localhost (IntelliJ: Remote JVM Debug, „Listen to remote JVM“, „Auto
//! restart“). ocdeck hält einen Forward zum Agenten offen und verbindet beide, sobald beide da
//! sind; nach einem Neustart des Pods von selbst wieder. ocdeck spricht dafür nur localhost an.
//!
//! Eingeschaltet wird am Deployment (StatefulSet, DeploymentConfig); das startet seine Pods neu.
//! Debuggt wird ab dem Start wie lokal: Die JVM wartet vor der ersten Zeile auf den Debugger
//! (`suspend=y`), damit auch Breakpoints im Startcode halten. Damit OpenShift den Pod dabei und an
//! Breakpoints nicht neu startet, nimmt ocdeck Liveness- und Startup-Probe heraus. Es geht auf einen
//! Pod herunter, sonst wartete jeder weitere auf einen eigenen Debugger. Der alte Stand steht in
//! der Annotation `ocdeck/debug-before`; „Beenden“ stellt ihn wieder her, auch über das Ende von
//! ocdeck hinaus. Alles geht in einem Patch, also mit einem Neustart.
//!
//! Steht `JAVA_TOOL_OPTIONS` schon anderswo (ConfigMap, `envFrom`, Image), lässt ocdeck es in Ruhe:
//! Ein eigener Wert am Container würde den vorhandenen verdecken.

mod session;

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{
    forward::ForwardManager,
    kube::{self, list, str_at, text, valid_resource_name, WorkloadRef},
    oc::Oc,
    rework::{self, Remembered},
    settings::SettingsStore,
    Error,
};

pub use session::{Session, Sessions};

/// Port des Agenten im Pod.
pub const REMOTE_PORT: u16 = 5005;
/// So steht der Agent in `JAVA_TOOL_OPTIONS`. `suspend=y`: Die JVM wartet beim Start auf den
/// Debugger. Nur 127.0.0.1: von außen nur über `oc port-forward`. Der Port ist `REMOTE_PORT`.
pub const AGENT: &str = "-agentlib:jdwp=transport=dt_socket,server=y,suspend=y,address=127.0.0.1:5005";
/// Die Form bis 0.6.0, ohne Warten. ocdeck erkennt sie, nimmt sie heraus und ersetzt sie.
const OLD_AGENT: &str = "-agentlib:jdwp=transport=dt_socket,server=y,suspend=n,address=127.0.0.1:5005";
const VAR: &str = "JAVA_TOOL_OPTIONS";
/// Die Probes, die ocdeck beim Debuggen herausnimmt; wie sie vorher waren, merkt sich `Before`.
const PROBES: [&str; 2] = ["livenessProbe", "startupProbe"];

/// Wie `JAVA_TOOL_OPTIONS` in einem Container gesetzt ist.
#[derive(Debug, PartialEq)]
enum ToolOptions {
    Unset,
    Value(String),
    /// Aus einer ConfigMap oder einem Secret (`valueFrom`). Daran ändert ocdeck nichts.
    FromSource,
}

fn tool_options(container: &Value) -> ToolOptions {
    match kube::named(container, "/env", VAR) {
        None => ToolOptions::Unset,
        Some(e) if e.get("valueFrom").is_some() => ToolOptions::FromSource,
        Some(e) => ToolOptions::Value(text(e, "/value").unwrap_or_default()),
    }
}

fn is_ours(option: &str) -> bool {
    option == AGENT || option == OLD_AGENT
}

/// Hat der Container den Agenten von ocdeck, auch in der Form bis 0.6.0?
pub fn has_agent(container: &Value) -> bool {
    matches!(tool_options(container), ToolOptions::Value(v) if v.split_whitespace().any(is_ours))
}

/// Der Wert mit dem Agenten. `Ok(None)`: Er steht schon so drin.
fn with_agent(current: &ToolOptions) -> Result<Option<String>, Error> {
    let value = match current {
        ToolOptions::FromSource => {
            return Err(Error::invalid(format!("{VAR} kommt in diesem Container aus einer ConfigMap oder einem Secret. ocdeck ändert es dort nicht.")))
        }
        ToolOptions::Value(v) => v.as_str(),
        ToolOptions::Unset => "",
    };
    if value.split_whitespace().any(|o| o.contains("jdwp") && !is_ours(o)) {
        return Err(Error::invalid(format!("In {VAR} steht schon ein anderer Debug-Agent. Den bitte zuerst entfernen.")));
    }
    let mut options: Vec<&str> = value.split_whitespace().filter(|o| !is_ours(o)).collect();
    options.push(AGENT);
    let next = options.join(" ");
    Ok((next != value.trim()).then_some(next))
}

/// Der Wert ohne den Agenten. `None`: nichts zu tun; `Some(None)`: die Variable entfernen.
fn without_agent(current: &ToolOptions) -> Option<Option<String>> {
    let ToolOptions::Value(v) = current else { return None };
    if !v.split_whitespace().any(is_ours) {
        return None;
    }
    let rest = v.split_whitespace().filter(|o| !is_ours(o)).collect::<Vec<_>>().join(" ");
    Some((!rest.is_empty()).then_some(rest))
}

/// Der Stand vor dem Debuggen, soweit ocdeck ihn ändert; als JSON in der Annotation.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Before {
    /// Der Container mit dem Agenten.
    container: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    replicas: Option<u64>,
    /// Die Probes aus `PROBES`, wie sie vorher waren.
    #[serde(flatten)]
    probes: BTreeMap<String, Value>,
}

impl Remembered for Before {
    const KEY: &'static str = "ocdeck/debug-before";

    fn decode(text: &str) -> Option<Self> {
        serde_json::from_str(text).ok()
    }

    fn encode(&self) -> String {
        rework::to_json(self)
    }
}

/// Debuggt ocdeck gerade im Workload? Auch ohne Annotation, wenn ocdeck bis 0.6.0 den Agenten
/// eingeschaltet hat.
pub fn is_active(workload: &Value) -> bool {
    Before::of(workload).is_some() || list(workload, "/spec/template/spec/containers").any(has_agent)
}

/// Beginnt das Debuggen: Agent im Workload einschalten und die Sitzung öffnen. Was an der Sitzung
/// scheitern kann (Port der IDE, Einstellungen), kommt vorher; so bleibt der Workload unberührt,
/// wenn sie nicht zustande käme. Scheitert das Einschalten, steht der Port der IDE wieder wie vorher
/// in den Einstellungen (siehe `Sessions::rollback`).
pub async fn start(oc: &Oc, sessions: &Sessions, forwards: &ForwardManager, settings: &SettingsStore, w: &WorkloadRef) -> Result<Session, Error> {
    let prepared = sessions.prepare(settings, w)?;
    if let Err(e) = enable(oc, w).await {
        sessions.rollback(settings, w, prepared);
        return Err(e);
    }
    Ok(sessions.attach(forwards, w, prepared))
}

/// Beendet das Debuggen: Sitzung schließen, dann den Stand von vor dem Debuggen wiederherstellen.
pub async fn stop(oc: &Oc, sessions: &Sessions, forwards: &ForwardManager, w: &WorkloadRef) -> Result<(), Error> {
    sessions.disconnect(forwards, w).await;
    disable(oc, w).await
}

/// Schaltet den Agenten im Workload ein; seine Pods starten dabei neu, die JVM wartet auf den Debugger.
async fn enable(oc: &Oc, w: &WorkloadRef) -> Result<(), Error> {
    let workload = w.get(oc).await?;
    allow_debug(&workload)?;
    let container = kube::app_container(&workload)?;
    let current = tool_options(container);
    if current != ToolOptions::Unset {
        let options = with_agent(&current)?;
        return rework::apply(oc, w, &start_patch(&workload, container, options.as_deref())).await;
    }
    let pods = w.ready_pods(oc, &workload).await.unwrap_or_default();
    if set_elsewhere(oc, w, container, pods.first()).await {
        return Err(Error::invalid(
            "JAVA_TOOL_OPTIONS kommt im Container aus dem Image oder über envFrom. Ein eigener Wert würde ihn verdecken, deshalb ändert ocdeck nichts.",
        ));
    }
    // Das Nachsehen dauert. Der Patch baut auf dem Workload danach auf, damit sich die Annotation
    // keinen Stand merkt, den inzwischen etwa ein Deploy oder eine Umleitung geändert hat.
    let workload = w.get(oc).await?;
    allow_debug(&workload)?;
    let container = kube::app_container(&workload)?;
    let options = with_agent(&tool_options(container))?;
    rework::apply(oc, w, &start_patch(&workload, container, options.as_deref())).await
}

/// Darf ocdeck im Workload debuggen, so wie er gerade dasteht?
fn allow_debug(workload: &Value) -> Result<(), Error> {
    rework::allow(&rework::Active { redirect: rework::redirect_owner(workload), ..Default::default() }, rework::Action::Debug)
}

/// Nimmt den Agenten heraus und stellt den Stand von vor dem Debuggen wieder her; die Pods starten
/// dabei neu.
async fn disable(oc: &Oc, w: &WorkloadRef) -> Result<(), Error> {
    rework::undo(oc, w, stop_patch).await
}

/// Der Patch (Strategic Merge) zum Einschalten: Agent in `JAVA_TOOL_OPTIONS` (`options`, falls
/// er noch fehlt), ohne Liveness- und Startup-Probe, ein Pod, und der alte Stand in der Annotation.
/// Steht die Annotation schon da, bleibt sie: Sie hält den Stand von vor dem ersten Einschalten.
fn start_patch(workload: &Value, container: &Value, options: Option<&str>) -> Value {
    let name = text(container, "/name").unwrap_or_default();
    let replicas = kube::u64_at(workload, "/spec/replicas");
    let mut c = json!({"name": name});
    for key in PROBES {
        c[key] = Value::Null;
    }
    if let Some(v) = options {
        c["env"] = json!([rework::set_env(VAR, Some(v))]);
    }
    let mut patch = json!({"spec": {"template": {"spec": {"containers": [c]}}}});
    if replicas.is_some_and(|r| r != 1) {
        patch["spec"]["replicas"] = json!(1);
    }
    if Before::of(workload).is_none() {
        let old = Before { container: name, replicas: replicas.filter(|r| *r != 1), probes: rework::save_fields(container, &PROBES) };
        old.remember(&mut patch);
    }
    patch
}

/// Der Patch zum Beenden: Agent heraus, Probes und Anzahl der Pods wie vorher, Annotation weg.
/// Ohne Annotation (eingeschaltet von ocdeck bis 0.6.0) nur der Agent. Findet sich weder der
/// gemerkte Container noch einer mit dem Agenten, kommen trotzdem Anzahl und Annotation zurück.
/// `None`: nichts zu tun.
fn stop_patch(workload: &Value) -> Option<Value> {
    let old = Before::of(workload);
    let container = rework::container(workload, old.as_ref().map(|b| b.container.as_str()), has_agent);
    if old.is_none() && container.is_none() {
        return None;
    }
    let mut patch = json!({});
    if let Some(b) = &old {
        if let Some(r) = b.replicas {
            patch["spec"]["replicas"] = json!(r);
        }
        Before::forget(&mut patch);
    }
    if let Some(container) = container {
        let mut c = json!({"name": text(container, "/name").unwrap_or_default()});
        if let Some(rest) = without_agent(&tool_options(container)) {
            c["env"] = json!([rework::set_env(VAR, rest.as_deref())]);
        }
        if let Some(b) = &old {
            rework::restore_fields(&mut c, &PROBES, &b.probes, container);
        }
        patch["spec"]["template"] = json!({"spec": {"containers": [c]}});
    }
    Some(patch)
}

/// Kommt `JAVA_TOOL_OPTIONS` im Container von woanders als aus `env`: aus einer ConfigMap oder einem
/// Secret über `envFrom` oder aus dem Image? Gefragt wird zuerst der laufende Pod selbst; geht das
/// nicht (kein `printenv` im Image, kein Recht auf `oc exec`), werden die Quellen von `envFrom`
/// durchgesehen. Was im Image steht, bleibt dann unbemerkt.
async fn set_elsewhere(oc: &Oc, w: &WorkloadRef, container: &Value, pod: Option<&Value>) -> bool {
    let name = str_at(container, "/name").unwrap_or_default();
    if let Some(target) = pod.and_then(|pod| w.pod(pod, Some(name)).ok()) {
        match oc.run(&target.exec(&[], &["printenv", VAR])).await {
            Ok(value) => return !value.trim().is_empty(),
            // printenv endet mit 1, wenn es die Variable nicht gibt.
            Err(e) if e.message.ends_with("exit code 1") => return false,
            // Sonst ließ sich nicht nachsehen; dann wenigstens die Quellen von envFrom prüfen.
            Err(_) => {}
        }
    }
    for source in list(container, "/envFrom") {
        let Some(key) = VAR.strip_prefix(str_at(source, "/prefix").unwrap_or_default()) else { continue };
        let (kind, source_name) = match (text(source, "/configMapRef/name"), text(source, "/secretRef/name")) {
            (Some(n), _) => ("configmap", n),
            (None, Some(n)) => ("secret", n),
            _ => continue,
        };
        // Auch Namen aus dem Cluster prüfen: Als Argument an `oc` gälte einer mit `-` vorn als Option.
        if !valid_resource_name(&source_name) {
            continue;
        }
        // Nur die Schlüssel; Werte aus Secrets braucht es dafür nicht.
        let keys = r#"go-template={{range $k, $v := .data}}{{$k}}{{"\n"}}{{end}}"#;
        if let Ok(out) = oc.run(&Oc::in_namespace(w.context(), w.namespace(), &["get", kind, &source_name], &["-o", keys])).await {
            if out.lines().any(|l| l.trim() == key) {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::{events::Event, oc::FakeReply};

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
        assert!(AGENT.ends_with(&format!("address=127.0.0.1:{REMOTE_PORT}")));
    }

    #[test]
    fn the_agent_of_0_6_0_is_recognized_and_replaced() {
        let old = ToolOptions::Value(format!("-Xmx512m {OLD_AGENT}"));
        assert!(has_agent(&container(json!([{"name": "JAVA_TOOL_OPTIONS", "value": OLD_AGENT}]))));
        assert_eq!(with_agent(&old).unwrap(), Some(format!("-Xmx512m {AGENT}")));
        assert_eq!(without_agent(&old), Some(Some("-Xmx512m".into())));
    }

    fn workload(replicas: u64, container: Value, annotations: Value) -> Value {
        json!({"metadata": {"annotations": annotations}, "spec": {"replicas": replicas, "template": {"spec": {"containers": [container]}}}})
    }

    #[test]
    fn starting_takes_out_the_probes_goes_to_one_pod_and_remembers_the_rest() {
        let liveness = json!({"httpGet": {"path": "/actuator/health", "port": 8081}, "periodSeconds": 10});
        let app = json!({"name": "app", "livenessProbe": liveness, "readinessProbe": {"tcpSocket": {"port": 8080}}});
        let w = workload(3, app.clone(), json!({}));
        let patch = start_patch(&w, &app, Some(AGENT));
        let c = &patch["spec"]["template"]["spec"]["containers"][0];
        assert_eq!(c["name"], "app");
        assert_eq!(c["env"], json!([{"name": VAR, "value": AGENT, "valueFrom": null}]));
        // null löscht beim Strategic Merge; die Readiness-Probe bleibt.
        assert!(c["livenessProbe"].is_null() && c.get("livenessProbe").is_some() && c.get("readinessProbe").is_none());
        assert_eq!(patch["spec"]["replicas"], 1);
        let marked = workload(1, app.clone(), patch["metadata"]["annotations"].clone());
        let old = Before::of(&marked).unwrap();
        assert_eq!(old, Before { container: "app".into(), replicas: Some(3), probes: BTreeMap::from([("livenessProbe".into(), liveness)]) });

        // Noch einmal eingeschaltet: Die Annotation mit dem ersten Stand bleibt.
        let again = start_patch(&marked, &app, None);
        assert!(again.get("metadata").is_none() && again["spec"].get("replicas").is_none());
        assert!(again["spec"]["template"]["spec"]["containers"][0].get("env").is_none());
    }

    #[test]
    fn stopping_restores_what_was_there() {
        let liveness = json!({"tcpSocket": {"port": 8080}});
        let app = json!({"name": "app", "livenessProbe": liveness});
        let start = start_patch(&workload(2, app.clone(), json!({})), &app, Some(&format!("-Xmx1g {AGENT}")));
        let debugging = json!({"name": "app", "env": [{"name": VAR, "value": format!("-Xmx1g {AGENT}")}]});
        let w = workload(1, debugging, start["metadata"]["annotations"].clone());
        let patch = stop_patch(&w).unwrap();
        let c = &patch["spec"]["template"]["spec"]["containers"][0];
        assert_eq!(c["env"], json!([{"name": VAR, "value": "-Xmx1g", "valueFrom": null}]));
        assert_eq!(c["livenessProbe"], liveness);
        // Eine Startup-Probe gab es vorher nicht; eine inzwischen gesetzte kommt wieder weg.
        assert!(c["startupProbe"].is_null() && c.get("startupProbe").is_some());
        assert_eq!(patch["spec"]["replicas"], 2);
        assert!(patch["metadata"]["annotations"][Before::KEY].is_null());

        // Hat jemand inzwischen eine andere Probe gesetzt, ersetzt die alte sie ganz, statt sich mit
        // ihr zu mischen.
        let other = json!({"httpGet": {"path": "/health", "port": 8081}});
        let changed = workload(1, json!({"name": "app", "env": [{"name": VAR, "value": AGENT}], "livenessProbe": other}), start["metadata"]["annotations"].clone());
        let c = &stop_patch(&changed).unwrap()["spec"]["template"]["spec"]["containers"][0];
        assert_eq!(c["livenessProbe"], json!({"tcpSocket": {"port": 8080}, "$patch": "replace"}));

        // Nur der Agent stand in der Variablen: Sie kommt ganz weg.
        let alone = workload(1, json!({"name": "app", "env": [{"name": VAR, "value": AGENT}]}), start["metadata"]["annotations"].clone());
        assert_eq!(stop_patch(&alone).unwrap()["spec"]["template"]["spec"]["containers"][0]["env"], json!([{"name": VAR, "$patch": "delete"}]));
        // Eingeschaltet von 0.6.0, ohne Annotation: nur den Agenten heraus.
        let legacy = workload(1, json!({"name": "app", "env": [{"name": VAR, "value": OLD_AGENT}]}), json!({}));
        let p = stop_patch(&legacy).unwrap();
        assert!(p.get("metadata").is_none() && p["spec"].get("replicas").is_none());
        // Nichts von ocdeck da: nichts zu tun.
        assert_eq!(stop_patch(&workload(1, json!({"name": "app"}), json!({}))), None);

        // Der vermerkte Container heißt inzwischen anders: Es gilt der mit dem Agenten.
        let marks = start["metadata"]["annotations"].clone();
        let renamed = workload(1, json!({"name": "api", "env": [{"name": VAR, "value": AGENT}]}), marks.clone());
        let p = stop_patch(&renamed).unwrap();
        assert_eq!(
            p["spec"]["template"]["spec"]["containers"][0],
            json!({"name": "api", "env": [{"name": VAR, "$patch": "delete"}], "livenessProbe": liveness, "startupProbe": null})
        );
        assert_eq!(p["spec"]["replicas"], 2);
        // Auch der ist weg: Anzahl und Annotation kommen trotzdem zurück.
        let gone = workload(1, json!({"name": "api"}), marks);
        assert_eq!(stop_patch(&gone).unwrap(), json!({"metadata": {"annotations": {Before::KEY: null}}, "spec": {"replicas": 2}}));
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

    /// Ein `oc`, das den Workload beim ersten Lesen wie `first` und danach wie `then` liefert, einen
    /// bereiten Pod ohne `JAVA_TOOL_OPTIONS` hat und jeden Aufruf in `calls` festhält.
    fn cluster(first: Value, then: Value, calls: Arc<Mutex<Vec<Vec<String>>>>) -> Oc {
        let reads = Mutex::new(0);
        Oc::fake(tokio::sync::broadcast::channel(64).0, move |args| {
            calls.lock().unwrap().push(args.to_vec());
            let has = |a: &str| args.iter().any(|x| x == a);
            if has("deployment/orders-api") && has("get") {
                let mut n = reads.lock().unwrap();
                *n += 1;
                return FakeReply::json(if *n == 1 { &first } else { &then });
            }
            if has("pods") && has("get") {
                let pod = json!({"metadata": {"name": "orders-api-1"}, "status": {"phase": "Running", "conditions": [{"type": "Ready", "status": "True"}]}});
                return FakeReply::json(&json!({"items": [pod]}));
            }
            if has("exec") {
                return FakeReply::err(1, "command terminated with exit code 1");
            }
            if has("patch") {
                return FakeReply::ok("deployment.apps/orders-api patched");
            }
            FakeReply::err(1, format!("unerwartet: {args:?}"))
        })
    }

    fn deployed(replicas: u64, annotations: Value) -> Value {
        json!({"metadata": {"name": "orders-api", "annotations": annotations}, "spec": {"replicas": replicas,
            "selector": {"matchLabels": {"app": "orders-api"}},
            "template": {"spec": {"containers": [{"name": "app", "livenessProbe": {"tcpSocket": {"port": 8080}}}]}}}})
    }

    fn patches(calls: &Mutex<Vec<Vec<String>>>) -> Vec<Value> {
        let calls = calls.lock().unwrap();
        calls.iter().filter(|a| a.iter().any(|x| x == "patch")).map(|a| serde_json::from_str(a.last().unwrap()).unwrap()).collect()
    }

    #[tokio::test]
    async fn enabling_builds_the_patch_from_the_workload_read_after_the_slow_checks() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let oc = cluster(deployed(2, json!({})), deployed(5, json!({})), calls.clone());
        let w = WorkloadRef::new("dev", "shop", "deployment/orders-api").unwrap();
        enable(&oc, &w).await.unwrap();
        assert!(calls.lock().unwrap().iter().any(|a| a.iter().any(|x| x == "printenv")), "fragt den Pod nach JAVA_TOOL_OPTIONS");
        let patches = patches(&calls);
        assert_eq!(patches.len(), 1);
        let marked = json!({"metadata": {"annotations": patches[0]["metadata"]["annotations"].clone()}});
        assert_eq!(Before::of(&marked).unwrap().replicas, Some(5), "nicht der Stand vom ersten Lesen (2)");
        assert_eq!(patches[0]["spec"]["replicas"], 1);
    }

    #[tokio::test]
    async fn a_redirect_that_starts_during_the_checks_stops_the_debugger() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let redirected = deployed(1, json!({rework::REDIRECT: r#"{"user":"ben","since":1}"#}));
        let oc = cluster(deployed(2, json!({})), redirected, calls.clone());
        let w = WorkloadRef::new("dev", "shop", "deployment/orders-api").unwrap();
        let e = enable(&oc, &w).await.unwrap_err();
        assert!(e.message.contains("läuft gerade auf einem Rechner"), "{}", e.message);
        assert!(patches(&calls).is_empty());
    }

    /// Alles für `start` und `stop`: Sitzungen, Forwards und Einstellungen in `dir`, die
    /// `Event`s dazu in `seen`.
    struct Deck {
        oc: Arc<Oc>,
        sessions: Sessions,
        forwards: ForwardManager,
        settings: SettingsStore,
        seen: tokio::sync::broadcast::Receiver<Event>,
        _dir: crate::disk::TempDir,
    }

    impl Deck {
        fn new(dir: crate::disk::TempDir, handler: impl Fn(&[String]) -> FakeReply + Send + Sync + 'static) -> Self {
            let (events, seen) = tokio::sync::broadcast::channel(256);
            let oc = Arc::new(Oc::fake(events.clone(), handler));
            let forwards = ForwardManager::new(oc.clone(), events.clone());
            let settings = SettingsStore::load(&dir).unwrap();
            Self { oc, sessions: Sessions::new(events), forwards, settings, seen, _dir: dir }
        }

        async fn start(&self, w: &WorkloadRef) -> Result<Session, Error> {
            start(&self.oc, &self.sessions, &self.forwards, &self.settings, w).await
        }

        /// Wie oft seit dem letzten Mal `Event::Debug` kam.
        fn announced(&mut self) -> usize {
            std::iter::from_fn(|| self.seen.try_recv().ok()).filter(|e| matches!(e, Event::Debug)).count()
        }
    }

    fn orders() -> WorkloadRef {
        WorkloadRef::new("dev", "shop", "deployment/orders-api").unwrap()
    }

    #[tokio::test]
    async fn without_a_free_ide_port_the_workload_stays_untouched() {
        let deck = Deck::new(crate::disk::TempDir::new("debug-full"), |args| FakeReply::err(1, format!("unerwartet: {args:?}")));
        // Alle 100 Ports ab 5005 hat sich schon ein anderer Workload gemerkt.
        deck.settings.update(|s| s.debug_ports.extend((0..100).map(|i| (format!("w{i}"), 5005 + i)))).unwrap();
        let e = deck.start(&orders()).await.unwrap_err();
        assert_eq!(e.message, "Zu viele Debug-Sitzungen.");
        assert!(deck.oc.history().is_empty(), "kein Aufruf von oc");
        assert!(deck.sessions.list().is_empty());
    }

    #[tokio::test]
    async fn when_the_settings_cannot_be_written_the_workload_stays_untouched() {
        let dir = crate::disk::TempDir::new("debug-readonly");
        // Wo die Einstellungen ihre Nachbardatei schreiben wollen, liegt ein Ordner.
        std::fs::create_dir(dir.join("settings.json.ocdeck-tmp")).unwrap();
        let deck = Deck::new(dir, |args| FakeReply::err(1, format!("unerwartet: {args:?}")));
        assert!(deck.start(&orders()).await.is_err());
        assert!(deck.oc.history().is_empty(), "kein Aufruf von oc");
        assert!(deck.sessions.list().is_empty());
    }

    #[tokio::test]
    async fn when_enabling_fails_no_session_opens_and_no_port_is_remembered() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let redirected = deployed(1, json!({rework::REDIRECT: r#"{"user":"ben","since":1}"#}));
        let oc_calls = calls.clone();
        let mut deck = Deck::new(crate::disk::TempDir::new("debug-redirected"), move |args| {
            oc_calls.lock().unwrap().push(args.to_vec());
            if args.iter().any(|a| a == "get") {
                return FakeReply::json(&redirected);
            }
            FakeReply::err(1, format!("unerwartet: {args:?}"))
        });
        let w = orders();
        let e = deck.start(&w).await.unwrap_err();
        assert!(e.message.contains("läuft gerade auf einem Rechner"), "{}", e.message);
        assert!(patches(&calls).is_empty());
        assert!(deck.sessions.list().is_empty());
        assert_eq!(deck.announced(), 0);
        assert_eq!(deck.settings.get().debug_ports.get(&w.key()), None);

        // Ein Port, den sich ocdeck schon vorher gemerkt hat, bleibt.
        deck.settings.update(|s| _ = s.debug_ports.insert(w.key(), 5010)).unwrap();
        assert!(deck.start(&w).await.is_err());
        assert_eq!(deck.settings.get().debug_ports.get(&w.key()), Some(&5010));
    }

    #[tokio::test]
    async fn a_failed_start_gives_the_previous_ide_port_back() {
        let redirected = deployed(1, json!({rework::REDIRECT: r#"{"user":"ben","since":1}"#}));
        let deck = Deck::new(crate::disk::TempDir::new("debug-previous-port"), move |args| {
            if args.iter().any(|a| a == "get") {
                return FakeReply::json(&redirected);
            }
            FakeReply::err(1, format!("unerwartet: {args:?}"))
        });
        let (w, other) = (orders(), WorkloadRef::new("dev", "shop", "deployment/billing").unwrap());
        // Den gemerkten Port 5010 hat gerade die Sitzung eines anderen Workloads.
        deck.settings.update(|s| s.debug_ports.extend([(w.key(), 5010), (other.key(), 5010)])).unwrap();
        assert_eq!(deck.sessions.connect(&deck.forwards, &deck.settings, &other).unwrap().port, 5010);

        assert!(deck.start(&w).await.is_err());
        assert_eq!(deck.settings.get().debug_ports.get(&w.key()), Some(&5010));
        assert_eq!(deck.sessions.list().len(), 1);
    }

    #[tokio::test]
    async fn a_rollback_leaves_the_port_of_a_session_opened_meanwhile() {
        let deck = Deck::new(crate::disk::TempDir::new("debug-rollback"), |args| FakeReply::err(1, format!("unerwartet: {args:?}")));
        let w = orders();
        // Dieser Start merkt sich den Port; ein gleichzeitiger öffnet die Sitzung, bevor dieser scheitert.
        let prepared = deck.sessions.prepare(&deck.settings, &w).unwrap();
        assert_eq!(deck.settings.get().debug_ports.get(&w.key()), Some(&5005));
        let session = deck.sessions.connect(&deck.forwards, &deck.settings, &w).unwrap();
        assert_eq!(session.port, 5005);

        deck.sessions.rollback(&deck.settings, &w, prepared);
        assert_eq!(deck.settings.get().debug_ports.get(&w.key()), Some(&5005));
        assert_eq!(deck.sessions.list(), vec![session]);
    }

    #[tokio::test]
    async fn starting_enables_the_agent_and_opens_the_session_stopping_undoes_both() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        // Der Workload, wie der Cluster ihn gerade hat: Jeder Patch setzt ihn auf den Stand danach.
        let current = Arc::new(Mutex::new(deployed(2, json!({}))));
        let (oc_calls, state) = (calls.clone(), current.clone());
        let mut deck = Deck::new(crate::disk::TempDir::new("debug-start"), move |args| {
            oc_calls.lock().unwrap().push(args.to_vec());
            let has = |a: &str| args.iter().any(|x| x == a);
            if has("deployment/orders-api") && has("get") {
                return FakeReply::json(&state.lock().unwrap());
            }
            if has("pods") && has("get") {
                let pod = json!({"metadata": {"name": "orders-api-1"}, "status": {"phase": "Running", "conditions": [{"type": "Ready", "status": "True"}]}});
                return FakeReply::json(&json!({"items": [pod]}));
            }
            if has("exec") {
                return FakeReply::err(1, "command terminated with exit code 1");
            }
            if has("patch") {
                let patch: Value = serde_json::from_str(args.last().unwrap()).unwrap();
                let mut w = state.lock().unwrap();
                *w = match patch["metadata"]["annotations"][Before::KEY].as_str() {
                    Some(before) => {
                        let mut on = deployed(1, json!({Before::KEY: before}));
                        on["spec"]["template"]["spec"]["containers"][0] = json!({"name": "app", "env": [{"name": VAR, "value": AGENT}]});
                        on
                    }
                    None => deployed(2, json!({})),
                };
                return FakeReply::ok("deployment.apps/orders-api patched");
            }
            FakeReply::err(1, format!("unerwartet: {args:?}"))
        });
        let w = orders();

        let session = deck.start(&w).await.unwrap();
        assert_eq!((session.port, session.workload.key()), (5005, w.key()));
        assert_eq!(deck.sessions.list(), vec![session]);
        assert_eq!(deck.settings.get().debug_ports.get(&w.key()), Some(&5005));
        assert_eq!(deck.announced(), 1);
        assert!(is_active(&current.lock().unwrap()));

        stop(&deck.oc, &deck.sessions, &deck.forwards, &w).await.unwrap();
        assert!(deck.sessions.list().is_empty());
        assert_eq!(deck.announced(), 1);
        assert!(!is_active(&current.lock().unwrap()));
        let patches = patches(&calls);
        assert_eq!(patches.len(), 2);
        assert_eq!((&patches[0]["spec"]["replicas"], &patches[1]["spec"]["replicas"]), (&json!(1), &json!(2)));
    }
}
