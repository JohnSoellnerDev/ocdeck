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

use std::{
    collections::{BTreeMap, HashMap},
    net::TcpListener,
    sync::{Arc, Mutex},
    time::Duration,
};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::broadcast,
    task::JoinHandle,
    time::timeout,
};

use crate::{
    events::Event,
    forward::{Extra, ForwardManager, Key, States},
    kube::{self, list, text, PodContainer, WorkloadRef},
    oc::Oc,
    profiles::valid_resource_name,
    settings::SettingsStore,
    takeover, Error,
};

/// Port des Agenten im Pod.
pub const REMOTE_PORT: u16 = 5005;
/// So steht der Agent in `JAVA_TOOL_OPTIONS`. `suspend=y`: Die JVM wartet beim Start auf den
/// Debugger. Nur 127.0.0.1: von außen nur über `oc port-forward`. Der Port ist `REMOTE_PORT`.
pub const AGENT: &str = "-agentlib:jdwp=transport=dt_socket,server=y,suspend=y,address=127.0.0.1:5005";
/// Die Form bis 0.6.0, ohne Warten. ocdeck erkennt sie, nimmt sie heraus und ersetzt sie.
const OLD_AGENT: &str = "-agentlib:jdwp=transport=dt_socket,server=y,suspend=n,address=127.0.0.1:5005";
const VAR: &str = "JAVA_TOOL_OPTIONS";
/// Annotation am Workload mit dem Stand vor dem Debuggen, als JSON (`Before`).
pub const MARK: &str = "ocdeck/debug-before";
/// Port der IDE für den ersten Dienst, jeder weitere bekommt den nächsten; 5005 ist der übliche in IntelliJ.
const FIRST_IDE_PORT: u16 = 5005;
const IDE_PORTS: u16 = 100;
/// Damit beginnt der Debugger jede Verbindung, und der Agent antwortet dasselbe.
pub const HANDSHAKE: &[u8; 14] = b"JDWP-Handshake";
/// So oft schaut ocdeck nach, ob die IDE wartet.
const POLL: Duration = Duration::from_secs(1);
/// So lange darf der Debugger mit seinem Gruß brauchen.
const GREETING: Duration = Duration::from_secs(3);
/// Antwortet auf dem Port etwas anderes als ein Debugger, schaut ocdeck seltener nach.
const FOREIGN_RETRY: Duration = Duration::from_secs(15);
/// Antwortet der Agent nicht (die JVM startet gerade neu), wartet ocdeck etwas länger, bevor es
/// die IDE wieder anruft; jeder Versuch erscheint dort als abgebrochene Verbindung.
const AGENT_RETRY: Duration = Duration::from_secs(5);
/// Profilname der Debug-Forwards beim `ForwardManager`. Kein echtes Profil hat ihn: Deren Kennungen
/// bestehen aus 12 Hex-Zeichen.
pub const FORWARD_PROFILE: &str = "debug";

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

/// Kommt der Pod als Ziel des Forwards in Frage? Er muss den Agenten haben und sein Container mit
/// dem Agenten laufen; bereit muss er nicht sein: Mit `suspend=y` wird er das erst, wenn der
/// Debugger verbunden ist.
pub fn is_target(pod: &Value) -> bool {
    kube::is_running(pod) && kube::containers(pod).any(|c| !c.init && has_agent(c.spec) && c.running())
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

/// Der Stand vor dem Debuggen, soweit ocdeck ihn ändert.
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Before {
    /// Der Container mit dem Agenten.
    pub container: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub replicas: Option<u64>,
    #[serde(rename = "livenessProbe", skip_serializing_if = "Option::is_none")]
    pub liveness: Option<Value>,
    #[serde(rename = "startupProbe", skip_serializing_if = "Option::is_none")]
    pub startup: Option<Value>,
}

/// Was in der Annotation steht, falls ocdeck gerade debuggt.
pub fn before(workload: &Value) -> Option<Before> {
    serde_json::from_str(kube::annotation(workload, MARK)?).ok()
}

/// Debuggt ocdeck gerade im Workload? Auch ohne Annotation, wenn ocdeck bis 0.6.0 den Agenten
/// eingeschaltet hat.
pub fn is_active(workload: &Value) -> bool {
    before(workload).is_some() || list(workload, "/spec/template/spec/containers").any(has_agent)
}

/// Schaltet den Agenten im Workload ein; seine Pods starten dabei neu, die JVM wartet auf den Debugger.
pub async fn enable(oc: &Oc, w: &WorkloadRef) -> Result<(), Error> {
    let workload = w.get(oc).await?;
    if takeover::before(&workload).is_some() {
        return Err(Error::invalid("Der Dienst läuft gerade auf einem Rechner. Erst zurück in den Cluster holen, dann debuggen."));
    }
    let container = kube::app_container(&workload).ok_or_else(|| Error::other("Der Workload hat keinen Container."))?;
    let current = tool_options(container);
    if current == ToolOptions::Unset {
        let pods = kube::ready_pods(oc, &w.context, &w.namespace, &workload).await.unwrap_or_default();
        if set_elsewhere(oc, w, container, pods.first()).await {
            return Err(Error::invalid(
                "JAVA_TOOL_OPTIONS kommt im Container aus dem Image oder über envFrom. Ein eigener Wert würde ihn verdecken, deshalb ändert ocdeck nichts.",
            ));
        }
    }
    let options = with_agent(&current)?;
    apply(oc, w, &start_patch(&workload, container, options.as_deref())).await
}

/// Nimmt den Agenten heraus und stellt den Stand von vor dem Debuggen wieder her; die Pods starten
/// dabei neu.
pub async fn disable(oc: &Oc, w: &WorkloadRef) -> Result<(), Error> {
    match stop_patch(&w.get(oc).await?) {
        Some(patch) => apply(oc, w, &patch).await,
        None => Ok(()),
    }
}

/// Der Patch (Strategic Merge) zum Einschalten: Agent in `JAVA_TOOL_OPTIONS` (`options`, falls
/// er noch fehlt), ohne Liveness- und Startup-Probe, ein Pod, und der alte Stand in der Annotation.
/// Steht die Annotation schon da, bleibt sie: Sie hält den Stand von vor dem ersten Einschalten.
fn start_patch(workload: &Value, container: &Value, options: Option<&str>) -> Value {
    let name = text(container, "/name").unwrap_or_default();
    let replicas = kube::u64_at(workload, "/spec/replicas");
    let mut c = json!({"name": name, "livenessProbe": null, "startupProbe": null});
    if let Some(v) = options {
        c["env"] = json!([{"name": VAR, "value": v}]);
    }
    let mut patch = json!({"spec": {"template": {"spec": {"containers": [c]}}}});
    if replicas.is_some_and(|r| r != 1) {
        patch["spec"]["replicas"] = json!(1);
    }
    if before(workload).is_none() {
        let old = Before {
            container: name,
            replicas: replicas.filter(|r| *r != 1),
            liveness: container.get("livenessProbe").cloned(),
            startup: container.get("startupProbe").cloned(),
        };
        patch["metadata"] = json!({"annotations": {MARK: serde_json::to_string(&old).unwrap_or_default()}});
    }
    patch
}

/// Der Patch zum Beenden: Agent heraus, Probes und Anzahl der Pods wie vorher, Annotation weg.
/// Ohne Annotation (eingeschaltet von ocdeck bis 0.6.0) nur der Agent. Heißt der vermerkte
/// Container inzwischen anders, gilt der mit dem Agenten; gibt es auch den nicht mehr, kommen
/// trotzdem Anzahl und Annotation zurück. `None`: nichts zu tun.
fn stop_patch(workload: &Value) -> Option<Value> {
    let old = before(workload);
    let named = old.as_ref().and_then(|b| kube::named(workload, "/spec/template/spec/containers", &b.container));
    let container = named.or_else(|| list(workload, "/spec/template/spec/containers").find(|c| has_agent(c)));
    if old.is_none() && container.is_none() {
        return None;
    }
    let mut patch = json!({});
    if let Some(b) = &old {
        if let Some(r) = b.replicas {
            patch["spec"] = json!({"replicas": r});
        }
        patch["metadata"] = json!({"annotations": {MARK: null}});
    }
    if let Some(container) = container {
        let mut c = json!({"name": text(container, "/name").unwrap_or_default()});
        match without_agent(&tool_options(container)) {
            Some(Some(rest)) => c["env"] = json!([{"name": VAR, "value": rest}]),
            Some(None) => c["env"] = json!([{"name": VAR, "$patch": "delete"}]),
            None => {}
        }
        if let Some(probe) = old.as_ref().and_then(|b| b.liveness.as_ref()) {
            c["livenessProbe"] = replacing(probe, container.get("livenessProbe"));
        }
        if let Some(probe) = old.as_ref().and_then(|b| b.startup.as_ref()) {
            c["startupProbe"] = replacing(probe, container.get("startupProbe"));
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
    let name = text(container, "/name").unwrap_or_default();
    if let Some(pod) = pod.and_then(|p| text(p, "/metadata/name")).filter(|_| valid_resource_name(&name)) {
        let target = PodContainer { context: w.context.clone(), namespace: w.namespace.clone(), pod, container: Some(name) };
        match oc.run(&target.exec(&[], &["printenv", VAR])).await {
            Ok(value) => return !value.trim().is_empty(),
            // printenv endet mit 1, wenn es die Variable nicht gibt.
            Err(e) if e.message.ends_with("exit code 1") => return false,
            // Sonst ließ sich nicht nachsehen; dann wenigstens die Quellen von envFrom prüfen.
            Err(_) => {}
        }
    }
    for source in list(container, "/envFrom") {
        let Some(key) = VAR.strip_prefix(kube::str_at(source, "/prefix").unwrap_or_default()) else { continue };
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
        if let Ok(out) = oc.run(&Oc::in_namespace(&w.context, &w.namespace, &["get", kind, &source_name], &["-o", keys])).await {
            if out.lines().any(|l| l.trim() == key) {
                return true;
            }
        }
    }
    false
}

/// Ein Wert für einen Strategic-Merge-Patch, der `current` ganz ersetzt, statt sich mit ihm zu
/// mischen: Bliebe etwa ein `tcpSocket` einer anderen Probe stehen, hätte sie zwei Handler.
/// `$patch: replace` an einem Feld, das fehlt, ließe der Cluster stillschweigend aus; dort steht
/// der Wert deshalb ohne.
pub fn replacing(value: &Value, current: Option<&Value>) -> Value {
    match value {
        Value::Object(map) if current.is_some_and(Value::is_object) => {
            let mut map = map.clone();
            map.insert("$patch".into(), json!("replace"));
            Value::Object(map)
        }
        other => other.clone(),
    }
}

/// Wendet einen Strategic-Merge-Patch am Workload an, beim Debuggen wie beim Umleiten (`takeover`).
/// Das startet seine Pods neu.
pub async fn apply(oc: &Oc, w: &WorkloadRef, patch: &Value) -> Result<(), Error> {
    oc.run(&w.args(&["patch"], &["--type=strategic", "-p", &patch.to_string()])).await.map(|_| ())
}

/// Wie weit die IDE ist.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Ide {
    /// Auf dem Port wartet noch kein Debugger, oder der Forward zum Pod steht noch nicht.
    Waiting,
    /// Die IDE ist mit dem Agenten im Pod verbunden.
    Connected,
    /// Auf dem Port lauscht ein Programm, das kein Debugger ist.
    Foreign,
}

/// Eine Debug-Sitzung: der Forward zum Agenten und die Verbindung zur IDE.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Session {
    #[serde(flatten)]
    pub workload: WorkloadRef,
    /// Hier lauscht die IDE.
    pub port: u16,
    /// Kennung des Forwards beim `ForwardManager` (Profil `debug`).
    pub forward_id: String,
    pub ide: Ide,
    /// Lokaler Port des Forwards zum Agenten; die IDE braucht ihn nicht.
    #[serde(skip)]
    tunnel: u16,
}

struct Entry {
    session: Session,
    bridge: JoinHandle<()>,
}

impl Drop for Entry {
    fn drop(&mut self) {
        self.bridge.abort();
    }
}

/// Die Debug-Sitzungen dieses Laufs von ocdeck.
pub struct Sessions {
    open: Arc<Mutex<HashMap<String, Entry>>>,
    events: broadcast::Sender<Event>,
}

impl Sessions {
    pub fn new(events: broadcast::Sender<Event>) -> Self {
        Self { open: Arc::default(), events }
    }

    pub fn list(&self) -> Vec<Session> {
        let mut out: Vec<Session> = self.open.lock().unwrap().values().map(|e| e.session.clone()).collect();
        out.sort_by(|a, b| a.forward_id.cmp(&b.forward_id));
        out
    }

    /// Startet den Forward zum Agenten und die Brücke zur IDE, falls sie noch nicht laufen.
    pub fn connect(&self, forwards: &ForwardManager, settings: &SettingsStore, w: &WorkloadRef) -> Result<Session, Error> {
        let (id, target) = (w.key(), w.target());
        let key: Key = (FORWARD_PROFILE.into(), id.clone());
        // Der Forward zeigt auf den jüngsten Pod mit Agent, auch wenn der noch nicht bereit ist.
        let to_agent = |local_port: u16| Extra { context: &w.context, namespace: &w.namespace, target: &target, remote_port: REMOTE_PORT, local_port, choose: is_target, drain: false };
        let mut open = self.open.lock().unwrap();
        if let Some(entry) = open.get_mut(&id) {
            // Läuft schon; nach einem Fehlschlag (z. B. abgelaufene Anmeldung) neu ansetzen.
            forwards.start_extra(key.clone(), to_agent(entry.session.tunnel));
            if entry.bridge.is_finished() {
                entry.bridge = self.spawn_bridge(key, &entry.session, forwards.states());
            }
            return Ok(entry.session.clone());
        }
        let in_use: Vec<u16> = open.values().map(|e| e.session.port).collect();
        let port = ide_port(&id, &settings.get().debug_ports, &in_use).ok_or_else(|| Error::invalid("Zu viele Debug-Sitzungen."))?;
        if settings.get().debug_ports.get(&id) != Some(&port) {
            settings.update(|s| {
                s.debug_ports.insert(id.clone(), port);
            })?;
        }
        let tunnel = TcpListener::bind(("127.0.0.1", 0))
            .and_then(|l| l.local_addr())
            .map_err(|e| Error::io(format!("Kein freier lokaler Port: {e}")))?
            .port();
        let session = Session {
            workload: w.clone(),
            port,
            forward_id: id.clone(),
            ide: Ide::Waiting,
            tunnel,
        };
        forwards.start_extra(key.clone(), to_agent(tunnel));
        let bridge = self.spawn_bridge(key, &session, forwards.states());
        open.insert(id, Entry { session: session.clone(), bridge });
        Ok(session)
    }

    fn spawn_bridge(&self, key: Key, session: &Session, forwards: States) -> JoinHandle<()> {
        let link = Link { key, port: session.port, tunnel: session.tunnel, forwards, open: self.open.clone(), events: self.events.clone() };
        tokio::spawn(bridge(link))
    }

    pub async fn disconnect(&self, forwards: &ForwardManager, w: &WorkloadRef) {
        let id = w.key();
        let removed = self.open.lock().unwrap().remove(&id);
        if let Some(entry) = removed {
            // Mit dem Eintrag endet auch die Brücke.
            drop(entry);
            forwards.stop_forward(FORWARD_PROFILE, &id).await;
            forwards.forget_forward(FORWARD_PROFILE, &id);
        }
    }
}

struct Link {
    key: Key,
    port: u16,
    tunnel: u16,
    forwards: States,
    open: Arc<Mutex<HashMap<String, Entry>>>,
    events: broadcast::Sender<Event>,
}

impl Link {
    fn report(&self, ide: Ide) {
        let mut open = self.open.lock().unwrap();
        let Some(entry) = open.get_mut(&self.key.1) else { return };
        if entry.session.ide != ide {
            entry.session.ide = ide;
            drop(open);
            let _ = self.events.send(Event::Debug);
        }
    }
}

/// Der Port der IDE für einen Workload: der gemerkte, sonst der erste, den kein anderer Workload
/// hat. Die IDE hält ihren Port selbst; ob er gerade frei ist, sagt deshalb nichts.
fn ide_port(id: &str, remembered: &BTreeMap<String, u16>, in_use: &[u16]) -> Option<u16> {
    if let Some(&port) = remembered.get(id).filter(|p| !in_use.contains(p)) {
        return Some(port);
    }
    let others: Vec<u16> = remembered.iter().filter(|(k, _)| *k != id).map(|(_, p)| *p).collect();
    (FIRST_IDE_PORT..FIRST_IDE_PORT + IDE_PORTS).find(|p| !in_use.contains(p) && !others.contains(p))
}

#[derive(Debug)]
enum Attach {
    /// Der Forward steht noch nicht, oder die IDE wartet nicht.
    NotReady,
    /// Auf dem Port antwortet kein Debugger.
    Foreign,
    /// Die IDE hat gegrüßt, der Agent im Pod aber nicht geantwortet.
    AgentSilent,
    /// IDE und Agent, nach dem Gruß in beide Richtungen.
    Linked(TcpStream, TcpStream),
}

/// Verbindet die wartende IDE mit dem Agenten im Pod, sobald beide da sind, und danach immer wieder.
/// Läuft, bis die Sitzung endet.
async fn bridge(link: Link) {
    loop {
        let pause = match attach(&link).await {
            Attach::NotReady => {
                link.report(Ide::Waiting);
                POLL
            }
            Attach::Foreign => {
                link.report(Ide::Foreign);
                FOREIGN_RETRY
            }
            Attach::AgentSilent => {
                link.report(Ide::Waiting);
                AGENT_RETRY
            }
            Attach::Linked(mut ide, mut agent) => {
                link.report(Ide::Connected);
                // Endet eine Richtung, ist die Sitzung vorbei; dann beide Verbindungen schließen.
                let (mut ide_in, mut ide_out) = ide.split();
                let (mut agent_in, mut agent_out) = agent.split();
                tokio::select! {
                    _ = tokio::io::copy(&mut ide_in, &mut agent_out) => {}
                    _ = tokio::io::copy(&mut agent_in, &mut ide_out) => {}
                }
                link.report(Ide::Waiting);
                POLL
            }
        };
        tokio::time::sleep(pause).await;
    }
}

async fn attach(link: &Link) -> Attach {
    // Erst den Forward abwarten: Die IDE nimmt den Ruf sonst an und verliert ihn gleich wieder.
    if !link.forwards.active(&link.key) {
        return Attach::NotReady;
    }
    let Ok(Ok(mut ide)) = timeout(POLL, TcpStream::connect(("127.0.0.1", link.port))).await else {
        return Attach::NotReady;
    };
    // Ein Debugger grüßt zuerst. Ein Programm, das selbst auf einen Debugger wartet, schweigt.
    let mut hello = [0u8; HANDSHAKE.len()];
    match timeout(GREETING, ide.read_exact(&mut hello)).await {
        Ok(Ok(_)) if &hello == HANDSHAKE => {}
        _ => return Attach::Foreign,
    }
    // Den Agenten erst jetzt ansprechen: Eine Verbindung ohne Gruß meldet er im Log des Pods.
    let Ok(Ok(mut agent)) = timeout(GREETING, TcpStream::connect(("127.0.0.1", link.tunnel))).await else {
        return Attach::AgentSilent;
    };
    // `oc port-forward` nimmt die Verbindung auch an, wenn im Pod niemand lauscht; erst die Antwort
    // des Agenten zeigt, dass die JVM da ist.
    let mut reply = [0u8; HANDSHAKE.len()];
    let answered = agent.write_all(HANDSHAKE).await.is_ok()
        && matches!(timeout(GREETING, agent.read_exact(&mut reply)).await, Ok(Ok(_)))
        && &reply == HANDSHAKE;
    if !answered {
        return Attach::AgentSilent;
    }
    if ide.write_all(HANDSHAKE).await.is_err() {
        return Attach::NotReady;
    }
    Attach::Linked(ide, agent)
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
        assert_eq!(c["env"], json!([{"name": VAR, "value": AGENT}]));
        // null löscht beim Strategic Merge; die Readiness-Probe bleibt.
        assert!(c["livenessProbe"].is_null() && c.get("livenessProbe").is_some() && c.get("readinessProbe").is_none());
        assert_eq!(patch["spec"]["replicas"], 1);
        let marked = workload(1, app.clone(), patch["metadata"]["annotations"].clone());
        let old = before(&marked).unwrap();
        assert_eq!(old, Before { container: "app".into(), replicas: Some(3), liveness: Some(liveness), startup: None });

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
        assert_eq!(c["env"], json!([{"name": VAR, "value": "-Xmx1g"}]));
        assert_eq!(c["livenessProbe"], liveness);
        assert_eq!(patch["spec"]["replicas"], 2);
        assert!(patch["metadata"]["annotations"][MARK].is_null());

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
            json!({"name": "api", "env": [{"name": VAR, "$patch": "delete"}], "livenessProbe": liveness})
        );
        assert_eq!(p["spec"]["replicas"], 2);
        // Auch der ist weg: Anzahl und Annotation kommen trotzdem zurück.
        let gone = workload(1, json!({"name": "api"}), marks);
        assert_eq!(stop_patch(&gone).unwrap(), json!({"metadata": {"annotations": {MARK: null}}, "spec": {"replicas": 2}}));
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
    fn each_workload_keeps_its_ide_port() {
        let remembered = BTreeMap::from([("a".to_string(), 5005), ("b".to_string(), 5006)]);
        assert_eq!(ide_port("b", &remembered, &[]), Some(5006));
        assert_eq!(ide_port("a", &remembered, &[5006]), Some(5005));
        // Ein neuer Workload nimmt keinen Port, den ein anderer hat, auch wenn der gerade nicht läuft.
        assert_eq!(ide_port("c", &remembered, &[]), Some(5007));
        assert_eq!(ide_port("c", &BTreeMap::new(), &[5005]), Some(5006));
        let full: BTreeMap<String, u16> = (0..IDE_PORTS).map(|i| (format!("w{i}"), FIRST_IDE_PORT + i)).collect();
        assert_eq!(ide_port("neu", &full, &[]), None);
    }

    /// Eine Brücke zu `ide` und `agent`, deren Forward steht.
    fn link(ide: u16, agent: u16) -> Link {
        let key: Key = (FORWARD_PROFILE.into(), "ctx|ns|deployment/app".into());
        let (events, _) = broadcast::channel(4);
        Link { forwards: States::with_active(&key), key, port: ide, tunnel: agent, open: Arc::default(), events }
    }

    async fn listener() -> (tokio::net::TcpListener, u16) {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        (l, port)
    }

    #[tokio::test]
    async fn the_bridge_joins_a_waiting_ide_and_the_agent() {
        let (ide, ide_port) = listener().await;
        let (agent, agent_port) = listener().await;
        let ide_side = tokio::spawn(async move {
            let (mut s, _) = ide.accept().await.unwrap();
            s.write_all(HANDSHAKE).await.unwrap();
            let mut reply = [0u8; 14];
            s.read_exact(&mut reply).await.unwrap();
            s.write_all(b"ping").await.unwrap();
            // Die Verbindung bleibt offen, wie bei einer IDE in der Sitzung.
            (reply, s)
        });
        let agent_side = tokio::spawn(async move {
            let (mut s, _) = agent.accept().await.unwrap();
            let mut hello = [0u8; 14];
            s.read_exact(&mut hello).await.unwrap();
            s.write_all(HANDSHAKE).await.unwrap();
            let mut ping = [0u8; 4];
            s.read_exact(&mut ping).await.unwrap();
            (hello, ping)
        });
        let Attach::Linked(mut i, mut a) = attach(&link(ide_port, agent_port)).await else { panic!("nicht verbunden") };
        let (reply, _ide_stream) = ide_side.await.unwrap();
        assert_eq!(&reply, HANDSHAKE);
        // Was die IDE nach dem Gruß schickt, kommt beim Agenten an.
        let pipe = tokio::spawn(async move {
            let (mut i_in, mut i_out) = i.split();
            let (mut a_in, mut a_out) = a.split();
            tokio::select! {
                _ = tokio::io::copy(&mut i_in, &mut a_out) => {}
                _ = tokio::io::copy(&mut a_in, &mut i_out) => {}
            }
        });
        let (hello, ping) = agent_side.await.unwrap();
        assert_eq!((&hello, &ping), (HANDSHAKE, b"ping"));
        pipe.abort();
    }

    #[tokio::test]
    async fn a_silent_program_on_the_port_is_no_ide() {
        let (ide, ide_port) = listener().await;
        let (_agent, agent_port) = listener().await;
        let held = tokio::spawn(async move { ide.accept().await.map(|(s, _)| s) });
        assert!(matches!(attach(&link(ide_port, agent_port)).await, Attach::Foreign));
        drop(held);
    }

    #[tokio::test]
    async fn without_an_answer_from_the_agent_the_ide_is_let_go() {
        let (ide, ide_port) = listener().await;
        let (agent, agent_port) = listener().await;
        let ide_side = tokio::spawn(async move {
            let (mut s, _) = ide.accept().await.unwrap();
            s.write_all(HANDSHAKE).await.unwrap();
            // ocdeck schließt die Verbindung, ohne zu antworten.
            let mut rest = Vec::new();
            s.read_to_end(&mut rest).await.unwrap();
            rest
        });
        // Nimmt an wie `oc port-forward`, aber niemand antwortet.
        let held = tokio::spawn(async move { agent.accept().await.map(|(s, _)| s) });
        assert!(matches!(attach(&link(ide_port, agent_port)).await, Attach::AgentSilent));
        assert!(ide_side.await.unwrap().is_empty());
        drop(held);
    }

    #[tokio::test]
    async fn nothing_happens_before_the_forward_stands() {
        let (ide, ide_port) = listener().await;
        let mut l = link(ide_port, 1);
        l.forwards = States::with_active(&("debug".into(), "anderer".into()));
        assert!(matches!(attach(&l).await, Attach::NotReady));
        assert!(timeout(Duration::from_millis(100), ide.accept()).await.is_err());
    }

    #[test]
    fn only_pods_with_the_agent_are_targets() {
        let pod = |value: &str| json!({"spec": {"containers": [
            {"name": "proxy"},
            {"name": "app", "env": [{"name": "JAVA_TOOL_OPTIONS", "value": value}]}
        ]}});
        assert!(list(&pod(AGENT), "/spec/containers").any(has_agent));
        assert!(!list(&pod("-Xmx1g"), "/spec/containers").any(has_agent));

        // Ziel ist ein Pod mit laufendem Container samt Agent, auch wenn er nicht bereit ist.
        let mut waiting = pod(AGENT);
        waiting["status"] = json!({"phase": "Running", "conditions": [{"type": "Ready", "status": "False"}],
            "containerStatuses": [{"name": "proxy", "state": {"running": {}}}, {"name": "app", "state": {"running": {}}}]});
        assert!(is_target(&waiting));
        let mut creating = waiting.clone();
        creating["status"]["containerStatuses"][1]["state"] = json!({"waiting": {"reason": "ContainerCreating"}});
        assert!(!is_target(&creating));
        let mut leaving = waiting.clone();
        leaving["metadata"] = json!({"deletionTimestamp": "2026-12-03T08:00:00Z"});
        assert!(!is_target(&leaving));
        let mut without = pod("-Xmx1g");
        without["status"] = waiting["status"].clone();
        assert!(!is_target(&without));
    }
}
