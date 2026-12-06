//! Debug-Sitzungen: der Forward zum Agenten im Pod und die Brücke zur IDE, die auf localhost wartet
//! (siehe `debug`).

use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Mutex},
    time::Duration,
};

use serde::Serialize;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::broadcast,
    task::JoinHandle,
    time::timeout,
};

use super::{has_agent, REMOTE_PORT};
use crate::{
    events::Event,
    forward::{ForwardManager, Key, Owner, Spec, States},
    kube::{self, WorkloadRef},
    ports,
    settings::SettingsStore,
    Error,
};

/// Port der IDE für den ersten Dienst, jeder weitere bekommt den nächsten; 5005 ist der übliche in IntelliJ.
const FIRST_IDE_PORT: u16 = 5005;
const IDE_PORTS: u16 = 100;
/// Damit beginnt der Debugger jede Verbindung, und der Agent antwortet dasselbe.
const HANDSHAKE: &[u8; 14] = b"JDWP-Handshake";
/// So oft schaut ocdeck nach, ob die IDE wartet.
const POLL: Duration = Duration::from_secs(1);
/// So lange darf der Debugger mit seinem Gruß brauchen.
const GREETING: Duration = Duration::from_secs(3);
/// Antwortet auf dem Port etwas anderes als ein Debugger, schaut ocdeck seltener nach.
const FOREIGN_RETRY: Duration = Duration::from_secs(15);
/// Antwortet der Agent nicht (die JVM startet gerade neu), wartet ocdeck etwas länger, bevor es
/// die IDE wieder anruft; jeder Versuch erscheint dort als abgebrochene Verbindung.
const AGENT_RETRY: Duration = Duration::from_secs(5);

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
    /// Kennung des Forwards beim `ForwardManager` (`Owner::Debug`).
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

/// Die Ports einer Sitzung, bevor sie beginnt (siehe `Sessions::prepare`).
pub(super) struct Prepared {
    port: u16,
    tunnel: u16,
    /// Der Port der IDE stand so noch nicht in den Einstellungen: Vorher stand dort dieser (`None`:
    /// keiner). `None`: Die Einstellungen blieben unverändert.
    previous_port: Option<Option<u16>>,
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
        let prepared = self.prepare(settings, w)?;
        Ok(self.attach(forwards, w, prepared))
    }

    /// Alles, was an einer Sitzung scheitern kann, bevor sie beginnt: der Port der IDE (gemerkt in
    /// den Einstellungen) und ein freier lokaler Port für den Forward (`attach` sucht ihn kurz vor
    /// dem Start noch einmal). Läuft die Sitzung schon, gelten ihre Ports.
    pub(super) fn prepare(&self, settings: &SettingsStore, w: &WorkloadRef) -> Result<Prepared, Error> {
        let id = w.key();
        // Die Sperre hält bis zum Merken des Ports, damit kein anderer Workload denselben bekommt.
        let open = self.open.lock().unwrap();
        if let Some(entry) = open.get(&id) {
            return Ok(Prepared { port: entry.session.port, tunnel: entry.session.tunnel, previous_port: None });
        }
        let in_use: Vec<u16> = open.values().map(|e| e.session.port).collect();
        let port = ide_port(&id, &settings.get().debug_ports, &in_use).ok_or_else(|| Error::invalid("Zu viele Debug-Sitzungen."))?;
        let tunnel = ports::free()?;
        let previous = settings.get().debug_ports.get(&id).copied();
        let previous_port = (previous != Some(port)).then_some(previous);
        if previous_port.is_some() {
            settings.update(|s| {
                s.debug_ports.insert(id.clone(), port);
            })?;
        }
        Ok(Prepared { port, tunnel, previous_port })
    }

    /// Nimmt zurück, was `prepare` gemerkt hat, wenn die Sitzung nicht zustande kam: Der Port der IDE
    /// steht wieder wie vorher in den Einstellungen. Hat inzwischen ein anderer Start die Sitzung
    /// geöffnet, gilt deren Port und bleibt.
    pub(super) fn rollback(&self, settings: &SettingsStore, w: &WorkloadRef, prepared: Prepared) {
        let id = w.key();
        // Die Sperre hält wie in `prepare` bis nach dem Schreiben der Einstellungen.
        let open = self.open.lock().unwrap();
        if open.contains_key(&id) {
            return;
        }
        if let Some(old) = prepared.previous_port {
            let _ = settings.update(|s| match old {
                Some(p) => {
                    s.debug_ports.insert(id, p);
                }
                None => {
                    s.debug_ports.remove(&id);
                }
            });
        }
    }

    /// Startet Forward und Brücke mit den Ports aus `prepare`; scheitern kann das nicht mehr. Läuft
    /// die Sitzung inzwischen schon, bleibt sie und wird nur neu angesetzt.
    pub(super) fn attach(&self, forwards: &ForwardManager, w: &WorkloadRef, prepared: Prepared) -> Session {
        let id = w.key();
        let key = Key::new(Owner::Debug, &id);
        let mut open = self.open.lock().unwrap();
        if let Some(entry) = open.get_mut(&id) {
            // Läuft schon; nach einem Fehlschlag (z. B. abgelaufene Anmeldung) neu ansetzen.
            forwards.launch(to_agent(w, &key, entry.session.tunnel));
            if entry.bridge.is_finished() {
                entry.bridge = self.spawn_bridge(key, &entry.session, forwards.states());
            }
            return entry.session.clone();
        }
        // Seit `prepare` kann ein anderes Programm den Port genommen haben: kurz vor dem Start neu.
        let tunnel = ports::free().unwrap_or(prepared.tunnel);
        let session = Session {
            workload: w.clone(),
            port: prepared.port,
            forward_id: id.clone(),
            ide: Ide::Waiting,
            tunnel,
        };
        forwards.launch(to_agent(w, &key, tunnel));
        let bridge = self.spawn_bridge(key, &session, forwards.states());
        open.insert(id, Entry { session: session.clone(), bridge });
        drop(open);
        let _ = self.events.send(Event::Debug);
        session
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
            forwards.stop(&Key::new(Owner::Debug, id)).await;
            let _ = self.events.send(Event::Debug);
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
        let Some(entry) = open.get_mut(&self.key.forward) else { return };
        if entry.session.ide != ide {
            entry.session.ide = ide;
            drop(open);
            let _ = self.events.send(Event::Debug);
        }
    }
}

/// Der Forward zum Agenten im Pod des Workloads, lokal auf `local_port`.
fn to_agent(w: &WorkloadRef, key: &Key, local_port: u16) -> Spec {
    Spec {
        key: key.clone(),
        context: w.context().to_string(),
        namespace: w.namespace().to_string(),
        target: w.target(),
        remote_port: REMOTE_PORT,
        local_port,
        host: None,
        // Der Forward zeigt auf den jüngsten Pod, in dem der Agent läuft. Bereit muss er nicht sein:
        // Mit `suspend=y` wird er das erst, wenn der Debugger verbunden ist.
        choose: |pod| kube::runs_container(pod, has_agent),
        drain: false,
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
    use crate::oc::Oc;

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
        let key = Key::new(Owner::Debug, "ctx|ns|deployment/app");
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

    /// Auch andere Fenster erfahren, wenn eine Sitzung beginnt oder endet.
    #[tokio::test]
    async fn starting_and_ending_a_session_is_announced() {
        let (events, mut seen) = broadcast::channel(256);
        // Ein `oc`, das es nicht gibt: Der Forward scheitert, die Sitzung besteht trotzdem.
        let oc = Arc::new(Oc::new("/gibt/es/nicht/oc".into(), events.clone()));
        let forwards = ForwardManager::new(oc, events.clone());
        let dir = crate::disk::TempDir::new("debug");
        let settings = SettingsStore::load(&dir).unwrap();
        let sessions = Sessions::new(events);
        let w = WorkloadRef::new("dev", "shop", "deployment/orders-api").unwrap();
        let mut announced = || std::iter::from_fn(|| seen.try_recv().ok()).filter(|e| matches!(e, Event::Debug)).count();

        sessions.connect(&forwards, &settings, &w).unwrap();
        assert_eq!(announced(), 1);
        // Schon verbunden: Es ändert sich nichts.
        sessions.connect(&forwards, &settings, &w).unwrap();
        assert_eq!(announced(), 0);
        sessions.disconnect(&forwards, &w).await;
        assert_eq!(announced(), 1);
        assert!(sessions.list().is_empty());
    }

    #[tokio::test]
    async fn nothing_happens_before_the_forward_stands() {
        let (ide, ide_port) = listener().await;
        let mut l = link(ide_port, 1);
        l.forwards = States::with_active(&Key::new(Owner::Debug, "anderer"));
        assert!(matches!(attach(&l).await, Attach::NotReady));
        assert!(timeout(Duration::from_millis(100), ide.accept()).await.is_err());
    }
}
