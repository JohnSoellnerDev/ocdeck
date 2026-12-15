//! Debug sessions. Each has the forward to the agent in the pod and the bridge to the IDE, which
//! waits on localhost (see `debug`).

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

/// IDE port for the first service. Each further one gets the next port. 5005 is the usual one in IntelliJ.
const FIRST_IDE_PORT: u16 = 5005;
const IDE_PORTS: u16 = 100;
/// The debugger starts every connection with this, and the agent answers the same.
const HANDSHAKE: &[u8; 14] = b"JDWP-Handshake";
/// How often ocdeck checks whether the IDE is waiting.
const POLL: Duration = Duration::from_secs(1);
/// How long the debugger may take with its greeting.
const GREETING: Duration = Duration::from_secs(3);
/// If something other than a debugger answers on the port, ocdeck checks less often.
const FOREIGN_RETRY: Duration = Duration::from_secs(15);
/// If the agent doesn't answer (the JVM is restarting), ocdeck waits a bit longer before it calls the
/// IDE again. Every attempt shows up there as a dropped connection.
const AGENT_RETRY: Duration = Duration::from_secs(5);

/// How far along the IDE is.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Ide {
    /// No debugger is waiting on the port yet, or the forward to the pod is not up yet.
    Waiting,
    /// The IDE is connected to the agent in the pod.
    Connected,
    /// A program that is not a debugger listens on the port.
    Foreign,
}

/// A debug session, with the forward to the agent and the connection to the IDE.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Session {
    #[serde(flatten)]
    pub workload: WorkloadRef,
    /// The IDE listens here.
    pub port: u16,
    /// ID of the forward in the `ForwardManager` (`Owner::Debug`).
    pub forward_id: String,
    pub ide: Ide,
    /// Local port of the forward to the agent. The IDE doesn't need it.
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

/// The ports of a session before it begins (see `Sessions::prepare`).
pub(super) struct Prepared {
    port: u16,
    tunnel: u16,
    /// `Some` means the IDE port was not in the settings like this yet, and this one was there before
    /// (`None` for none). `None` means the settings stayed unchanged.
    previous_port: Option<Option<u16>>,
}

/// The debug sessions of this ocdeck run.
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

    /// Starts the forward to the agent and the bridge to the IDE, if they are not running yet.
    pub fn connect(&self, forwards: &ForwardManager, settings: &SettingsStore, w: &WorkloadRef) -> Result<Session, Error> {
        let prepared = self.prepare(settings, w)?;
        Ok(self.attach(forwards, w, prepared))
    }

    /// Everything about a session that can fail before it begins. That is the IDE port (remembered in
    /// the settings) and a free local port for the forward (`attach` looks for one again shortly
    /// before the start). If the session is running already, its ports count.
    pub(super) fn prepare(&self, settings: &SettingsStore, w: &WorkloadRef) -> Result<Prepared, Error> {
        let id = w.key();
        // The lock holds until the port is remembered, so no other workload gets the same one.
        let open = self.open.lock().unwrap();
        if let Some(entry) = open.get(&id) {
            return Ok(Prepared { port: entry.session.port, tunnel: entry.session.tunnel, previous_port: None });
        }
        let in_use: Vec<u16> = open.values().map(|e| e.session.port).collect();
        let port = ide_port(&id, &settings.get().debug_ports, &in_use).ok_or_else(|| Error::invalid("Too many debug sessions."))?;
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

    /// Takes back what `prepare` remembered if the session could not be set up. The IDE port is back in
    /// the settings as before. If another start has opened the session in the meantime, that
    /// session's port counts and stays.
    pub(super) fn rollback(&self, settings: &SettingsStore, w: &WorkloadRef, prepared: Prepared) {
        let id = w.key();
        // As in `prepare`, the lock holds until after the settings are written.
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

    /// Starts the forward and the bridge with the ports from `prepare`. This can't fail anymore. If the
    /// session is running by now, it stays and is only started again.
    pub(super) fn attach(&self, forwards: &ForwardManager, w: &WorkloadRef, prepared: Prepared) -> Session {
        let id = w.key();
        let key = Key::new(Owner::Debug, &id);
        let mut open = self.open.lock().unwrap();
        if let Some(entry) = open.get_mut(&id) {
            // Running already. After a failure (an expired login, for example) start it again.
            forwards.launch(to_agent(w, &key, entry.session.tunnel));
            if entry.bridge.is_finished() {
                entry.bridge = self.spawn_bridge(key, &entry.session, forwards.states());
            }
            return entry.session.clone();
        }
        // Another program may have taken the port since `prepare`, so look again shortly before the start.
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
            // The bridge ends with the entry.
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

/// The forward to the agent in the workload's pod, locally on `local_port`.
fn to_agent(w: &WorkloadRef, key: &Key, local_port: u16) -> Spec {
    Spec {
        key: key.clone(),
        context: w.context().to_string(),
        namespace: w.namespace().to_string(),
        target: w.target(),
        remote_port: REMOTE_PORT,
        local_port,
        host: None,
        // The forward points to the youngest pod the agent runs in. The pod doesn't have to be ready.
        // With `suspend=y` it only becomes ready once the debugger is connected.
        choose: |pod| kube::runs_container(pod, has_agent),
        drain: false,
    }
}

/// The IDE port for a workload. It is the remembered one, otherwise the first one no other workload
/// has. The IDE holds its port itself, so whether it is free right now says nothing.
fn ide_port(id: &str, remembered: &BTreeMap<String, u16>, in_use: &[u16]) -> Option<u16> {
    if let Some(&port) = remembered.get(id).filter(|p| !in_use.contains(p)) {
        return Some(port);
    }
    let others: Vec<u16> = remembered.iter().filter(|(k, _)| *k != id).map(|(_, p)| *p).collect();
    (FIRST_IDE_PORT..FIRST_IDE_PORT + IDE_PORTS).find(|p| !in_use.contains(p) && !others.contains(p))
}

#[derive(Debug)]
enum Attach {
    /// The forward is not up yet, or the IDE is not waiting.
    NotReady,
    /// No debugger answers on the port.
    Foreign,
    /// The IDE greeted, but the agent in the pod did not answer.
    AgentSilent,
    /// IDE and agent, after the greeting in both directions.
    Linked(TcpStream, TcpStream),
}

/// Joins the waiting IDE and the agent in the pod as soon as both are there, and again and again after
/// that. Runs until the session ends.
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
                // If one direction ends, the session is over. Then close both connections.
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
    // Wait for the forward first. Otherwise the IDE accepts the call and loses it again right away.
    if !link.forwards.active(&link.key) {
        return Attach::NotReady;
    }
    let Ok(Ok(mut ide)) = timeout(POLL, TcpStream::connect(("127.0.0.1", link.port))).await else {
        return Attach::NotReady;
    };
    // A debugger greets first. A program that waits for a debugger itself stays silent.
    let mut hello = [0u8; HANDSHAKE.len()];
    match timeout(GREETING, ide.read_exact(&mut hello)).await {
        Ok(Ok(_)) if &hello == HANDSHAKE => {}
        _ => return Attach::Foreign,
    }
    // Only now talk to the agent. It reports a connection without a greeting in the pod's log.
    let Ok(Ok(mut agent)) = timeout(GREETING, TcpStream::connect(("127.0.0.1", link.tunnel))).await else {
        return Attach::AgentSilent;
    };
    // `oc port-forward` accepts the connection even if nobody listens in the pod. Only the agent's
    // answer shows that the JVM is there.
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
        // A new workload doesn't take a port another one has, even if that one isn't running right now.
        assert_eq!(ide_port("c", &remembered, &[]), Some(5007));
        assert_eq!(ide_port("c", &BTreeMap::new(), &[5005]), Some(5006));
        let full: BTreeMap<String, u16> = (0..IDE_PORTS).map(|i| (format!("w{i}"), FIRST_IDE_PORT + i)).collect();
        assert_eq!(ide_port("new", &full, &[]), None);
    }

    /// A bridge to `ide` and `agent` whose forward is up.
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
            // The connection stays open, like with an IDE in the session.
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
        let Attach::Linked(mut i, mut a) = attach(&link(ide_port, agent_port)).await else { panic!("not connected") };
        let (reply, _ide_stream) = ide_side.await.unwrap();
        assert_eq!(&reply, HANDSHAKE);
        // What the IDE sends after the greeting arrives at the agent.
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
            // ocdeck closes the connection without answering.
            let mut rest = Vec::new();
            s.read_to_end(&mut rest).await.unwrap();
            rest
        });
        // Accepts like `oc port-forward`, but nobody answers.
        let held = tokio::spawn(async move { agent.accept().await.map(|(s, _)| s) });
        assert!(matches!(attach(&link(ide_port, agent_port)).await, Attach::AgentSilent));
        assert!(ide_side.await.unwrap().is_empty());
        drop(held);
    }

    /// Other windows also learn when a session begins or ends.
    #[tokio::test]
    async fn starting_and_ending_a_session_is_announced() {
        let (events, mut seen) = broadcast::channel(256);
        // An `oc` that doesn't exist. The forward fails, but the session still exists.
        let oc = Arc::new(Oc::new("/does/not/exist/oc".into(), events.clone()));
        let forwards = ForwardManager::new(oc, events.clone());
        let dir = crate::disk::TempDir::new("debug");
        let settings = SettingsStore::load(&dir).unwrap();
        let sessions = Sessions::new(events);
        let w = WorkloadRef::new("dev", "shop", "deployment/orders-api").unwrap();
        let mut announced = || std::iter::from_fn(|| seen.try_recv().ok()).filter(|e| matches!(e, Event::Debug)).count();

        sessions.connect(&forwards, &settings, &w).unwrap();
        assert_eq!(announced(), 1);
        // Connected already, so nothing changes.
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
        l.forwards = States::with_active(&Key::new(Owner::Debug, "other"));
        assert!(matches!(attach(&l).await, Attach::NotReady));
        assert!(timeout(Duration::from_millis(100), ide.accept()).await.is_err());
    }
}
