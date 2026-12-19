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
