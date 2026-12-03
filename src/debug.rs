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
//! Der Agent bleibt an, bis „Beenden“ ihn wieder herausnimmt, auch über das Ende von ocdeck hinaus.
//! Steht `JAVA_TOOL_OPTIONS` schon anderswo (ConfigMap, `envFrom`, Image), lässt ocdeck es in Ruhe:
//! Ein eigener Wert am Container würde den vorhandenen verdecken.

use std::{
    collections::{BTreeMap, HashMap},
    net::TcpListener,
    sync::{Arc, Mutex},
    time::Duration,
};

use serde::Serialize;
use serde_json::Value;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::broadcast,
    task::JoinHandle,
    time::timeout,
};

use crate::{
    cluster::{self, list, text},
    events::Event,
    forward::{ForwardManager, Key, States},
    oc::{Oc, OcError},
    profiles::valid_resource_name,
    settings::SettingsStore,
};

/// Port des Agenten im Pod.
pub const REMOTE_PORT: u16 = 5005;
/// So steht der Agent in `JAVA_TOOL_OPTIONS`. Nur 127.0.0.1: von außen nur über `oc port-forward`.
pub const AGENT: &str = "-agentlib:jdwp=transport=dt_socket,server=y,suspend=n,address=127.0.0.1:5005";
const VAR: &str = "JAVA_TOOL_OPTIONS";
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
    pub context: String,
    pub namespace: String,
    /// z. B. `deployment/payment-api`.
    pub target: String,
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
    pub fn connect(
        &self,
        forwards: &ForwardManager,
        settings: &SettingsStore,
        context: &str,
        namespace: &str,
        target: &str,
    ) -> Result<Session, String> {
        let id = cluster::workload_key(context, namespace, target);
        let key: Key = (FORWARD_PROFILE.into(), id.clone());
        let mut open = self.open.lock().unwrap();
        if let Some(entry) = open.get_mut(&id) {
            // Läuft schon; nach einem Fehlschlag (z. B. abgelaufene Anmeldung) neu ansetzen.
            forwards.start_extra(key.clone(), context, namespace, target, REMOTE_PORT, entry.session.tunnel, pod_has_agent);
            if entry.bridge.is_finished() {
                entry.bridge = self.spawn_bridge(key, &entry.session, forwards.states());
            }
            return Ok(entry.session.clone());
        }
        let in_use: Vec<u16> = open.values().map(|e| e.session.port).collect();
        let port = ide_port(&id, &settings.get().debug_ports, &in_use).ok_or("Zu viele Debug-Sitzungen.")?;
        if settings.get().debug_ports.get(&id) != Some(&port) {
            settings.update(|s| {
                s.debug_ports.insert(id.clone(), port);
            })?;
        }
        let tunnel = TcpListener::bind(("127.0.0.1", 0))
            .and_then(|l| l.local_addr())
            .map_err(|e| format!("Kein freier lokaler Port: {e}"))?
            .port();
        let session = Session {
            context: context.into(),
            namespace: namespace.into(),
            target: target.into(),
            port,
            forward_id: id.clone(),
            ide: Ide::Waiting,
            tunnel,
        };
        forwards.start_extra(key.clone(), context, namespace, target, REMOTE_PORT, tunnel, pod_has_agent);
        let bridge = self.spawn_bridge(key, &session, forwards.states());
        open.insert(id, Entry { session: session.clone(), bridge });
        Ok(session)
    }

    fn spawn_bridge(&self, key: Key, session: &Session, forwards: States) -> JoinHandle<()> {
        let link = Link { key, port: session.port, tunnel: session.tunnel, forwards, open: self.open.clone(), events: self.events.clone() };
        tokio::spawn(bridge(link))
    }

    pub async fn disconnect(&self, forwards: &ForwardManager, context: &str, namespace: &str, target: &str) {
        let id = cluster::workload_key(context, namespace, target);
        let removed = self.open.lock().unwrap().remove(&id);
        if let Some(entry) = removed {
            // Mit dem Eintrag endet auch die Brücke.
            drop(entry);
            forwards.stop_forward(FORWARD_PROFILE, &id).await;
            forwards.forget_forward(FORWARD_PROFILE, &id);
        }
    }
}

/// Was die Brücke einer Sitzung braucht.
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
        assert!(pod_has_agent(&pod(AGENT)));
        assert!(!pod_has_agent(&pod("-Xmx1g")));
    }
}
