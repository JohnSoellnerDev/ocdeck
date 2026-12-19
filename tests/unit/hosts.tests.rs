use super::*;
use crate::local::Link;

/// A ClientHello as a JVM sends it, cut down to what is needed.
fn client_hello(host: Option<&str>) -> Vec<u8> {
    hello_with(host, &[])
}

/// Like `client_hello`, with the extensions `more` after the name.
fn hello_with(host: Option<&str>, more: &[u8]) -> Vec<u8> {
    let mut ext = Vec::new();
    // Another extension first (supported_versions).
    ext.extend_from_slice(&[0x00, 0x2b, 0x00, 0x03, 0x02, 0x03, 0x04]);
    if let Some(h) = host {
        let name = h.as_bytes();
        let entry_len = 3 + name.len();
        ext.extend_from_slice(&[0x00, 0x00]);
        ext.extend_from_slice(&((entry_len + 2) as u16).to_be_bytes());
        ext.extend_from_slice(&(entry_len as u16).to_be_bytes());
        ext.push(0);
        ext.extend_from_slice(&(name.len() as u16).to_be_bytes());
        ext.extend_from_slice(name);
    }
    ext.extend_from_slice(more);
    let mut body = vec![0x03, 0x03];
    body.extend_from_slice(&[7u8; 32]);
    body.push(0); // no session
    body.extend_from_slice(&[0x00, 0x02, 0x13, 0x01]);
    body.extend_from_slice(&[0x01, 0x00]);
    body.extend_from_slice(&(ext.len() as u16).to_be_bytes());
    body.extend_from_slice(&ext);
    let mut hs = vec![0x01];
    hs.extend_from_slice(&(body.len() as u32).to_be_bytes()[1..]);
    hs.extend_from_slice(&body);
    let mut record = vec![22, 0x03, 0x01];
    record.extend_from_slice(&(hs.len() as u16).to_be_bytes());
    record.extend_from_slice(&hs);
    record
}

#[test]
fn the_name_comes_from_the_tls_handshake() {
    let hello = client_hello(Some("Kafka-0.kafka-brokers.orders-dev.svc"));
    assert_eq!(sni(&hello), Ok(Some("kafka-0.kafka-brokers.orders-dev.svc".into())));
    // Incomplete, so keep reading.
    assert_eq!(sni(&hello[..3]), Ok(None));
    assert_eq!(sni(&hello[..hello.len() - 1]), Ok(None));
    // Without a name (for example with an IP address) and without TLS (Kafka without encryption).
    assert_eq!(sni(&client_hello(None)), Err(()));
    assert_eq!(sni(&[0, 0, 0, 20, 0, 18]), Err(()));
    assert_eq!(sni(&[]), Ok(None));
}

/// A ClientHello that fills a whole record (for example with large keys) and arrives in pieces.
#[tokio::test]
async fn the_name_is_found_in_a_hello_as_large_as_a_record() {
    let name = "kafka-0.kafka-brokers.ns.svc";
    // A “padding” extension (21) that fills the record to the edge.
    let fill = HELLO_MAX - client_hello(Some(name)).len() - 4;
    let mut padding = vec![0x00, 0x15];
    padding.extend_from_slice(&(fill as u16).to_be_bytes());
    padding.resize(4 + fill, 0);
    let hello = hello_with(Some(name), &padding);
    assert_eq!(hello.len(), HELLO_MAX);

    let named = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let other = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let targets = RwLock::new(vec![
        Target { pod: true, host: name.into(), forward_port: named.local_addr().unwrap().port() },
        Target { pod: false, host: "kafka.ns.svc".into(), forward_port: other.local_addr().unwrap().port() },
    ]);
    let incoming = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let mut client = TcpStream::connect(incoming.local_addr().unwrap()).await.unwrap();
    let (socket, _) = incoming.accept().await.unwrap();
    let passing = tokio::spawn(async move { pass_on(socket, &targets).await });
    for part in hello.chunks(1000) {
        client.write_all(part).await.unwrap();
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let reached = tokio::time::timeout(Duration::from_secs(5), named.accept()).await;
    assert!(reached.is_ok(), "the connection didn't go to the forward of its name");
    passing.abort();
}

#[test]
fn a_connection_goes_to_its_name_or_a_service() {
    let broker = Target { pod: true, host: "kafka-0.kafka-brokers.orders-dev.svc".into(), forward_port: 15002 };
    let targets = vec![broker.clone(), Target { pod: false, host: "kafka-bootstrap.orders-dev.svc".into(), forward_port: 15001 }];
    assert_eq!(pick(&targets, Some("KAFKA-0.kafka-brokers.orders-dev.svc.")), Some(15002));
    assert_eq!(pick(&targets, Some("other")), Some(15001));
    assert_eq!(pick(&targets, None), Some(15001));
    assert_eq!(pick(&[broker], None), Some(15002));
    assert_eq!(pick(&[], None), None);
}

#[test]
fn every_target_has_its_own_address_where_possible() {
    assert_eq!(ip_for(15004, true), Ipv4Addr::new(127, 0, 58, 156));
    assert_eq!(ip_for(15004, false), Ipv4Addr::LOCALHOST);
    assert_eq!(ip_for(1, true), Ipv4Addr::LOCALHOST);
    let link = |local_port: u16| Link { namespace: "ns".into(), service: "kafka".into(), port: 9093, local_port, pod: None };
    let routes = vec![
        HostRoute { host: "kafka.ns.svc".into(), port: 9093, link: link(15004) },
        HostRoute { host: "kafka-0.kafka-brokers.ns.svc".into(), port: 9093, link: link(15005) },
    ];
    let text = hosts_file(&routes, true);
    assert!(text.contains("\n127.0.58.156 kafka.ns.svc\n127.0.58.157 kafka-0.kafka-brokers.ns.svc\n"), "{text}");
    assert!(hosts_file(&routes, false).contains("\n127.0.0.1 kafka.ns.svc\n"));
}

#[test]
fn a_name_with_two_ports_listens_on_one_address() {
    let link = |port: u16, local_port: u16| Link { namespace: "ns".into(), service: "kafka".into(), port, local_port, pod: None };
    let routes = vec![
        HostRoute { host: "kafka.ns.svc".into(), port: 9092, link: link(9092, 15004) },
        HostRoute { host: "kafka.ns.svc".into(), port: 9093, link: link(9093, 15005) },
    ];
    // The JVM gets one address for the name, and both ports must be open there.
    assert_eq!(hosts_file(&routes, true).matches("kafka.ns.svc").count(), 1);
    let ip = Ipv4Addr::new(127, 0, 58, 156);
    let target = |forward_port: u16| Target { pod: false, host: "kafka.ns.svc".into(), forward_port };
    assert_eq!(listeners(&routes, true), vec![(SocketAddrV4::new(ip, 9092), target(15004)), (SocketAddrV4::new(ip, 9093), target(15005))]);
}

#[test]
fn the_agent_jar_is_a_valid_zip() {
    let jar = agent_jar();
    assert_eq!(&jar[..4], &[0x50, 0x4b, 0x03, 0x04]);
    assert_eq!(jar, agent_jar(), "same content, same bytes");
    let text = String::from_utf8_lossy(&jar);
    assert!(text.contains("Premain-Class: OcdeckHosts"));
    assert!(text.contains("META-INF/services/java.net.spi.InetAddressResolverProvider"));
    assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
}

#[cfg(unix)]
#[test]
#[expect(clippy::disallowed_methods, reason = "the test reads the archive with the JDK's jar tool")]
fn java_reads_the_agent_jar() {
    // Only if a JDK is there. `jar` must be able to read the archive.
    if std::process::Command::new("jar").arg("--version").output().is_err() {
        return;
    }
    let dir = crate::disk::TempDir::new("jar");
    let path = dir.join("a.jar");
    std::fs::write(&path, agent_jar()).unwrap();
    let out = std::process::Command::new("jar").arg("tf").arg(&path).output().unwrap();
    let list = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(out.status.success(), "{list}");
    assert!(list.contains("OcdeckHosts.class") && list.contains("OcdeckResolver$1.class"), "{list}");
}

#[tokio::test]
async fn connections_reach_the_forward_of_their_name() {
    // Two “forwards” that answer with their name.
    async fn echo_server(tag: &'static str) -> u16 {
        let l = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = l.local_addr().unwrap().port();
        tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = l.accept().await else { return };
                tokio::spawn(async move {
                    let mut first = vec![0u8; 1];
                    let _ = s.read_exact(&mut first).await;
                    let _ = s.write_all(tag.as_bytes()).await;
                    let _ = s.shutdown().await;
                    // Read everything first, then close. With unread data the system would send a
                    // reset, and Windows then also drops the answer before it.
                    let mut rest = Vec::new();
                    let _ = s.read_to_end(&mut rest).await;
                });
            }
        });
        port
    }
    let bootstrap = echo_server("bootstrap").await;
    let broker = echo_server("broker").await;
    // A third one that keeps its connection open.
    let hold = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let holding = hold.local_addr().unwrap().port();
    let held = tokio::spawn(async move { hold.accept().await.unwrap().0 });
    // Where possible, at an address of its own, so the test doesn't get in the way of others.
    // Another test can still grab a port that was released a moment ago. Then try again.
    let ip = if distinct_loopback() { Ipv4Addr::new(127, 0, 0, 3) } else { Ipv4Addr::LOCALHOST };
    let routers = Routers::default();
    let mut opened = None;
    for _ in 0..5 {
        let free = std::net::TcpListener::bind((ip, 0)).unwrap();
        let addr = match free.local_addr().unwrap() {
            std::net::SocketAddr::V4(a) => a,
            _ => unreachable!(),
        };
        drop(free);
        let problems = routers.sync(HashMap::from([(
            addr,
            vec![
                Target { pod: true, host: "kafka-0.kafka-brokers.ns.svc".into(), forward_port: broker },
                Target { pod: true, host: "kafka-1.kafka-brokers.ns.svc".into(), forward_port: holding },
                Target { pod: false, host: "kafka-bootstrap.ns.svc".into(), forward_port: bootstrap },
            ],
        )]));
        if problems.is_empty() {
            opened = Some(addr);
            break;
        }
    }
    let addr = opened.expect("no free address for the test");
    let ask = |bytes: Vec<u8>| async move {
        let mut s = TcpStream::connect(addr).await.unwrap();
        s.write_all(&bytes).await.unwrap();
        let mut back = String::new();
        s.read_to_string(&mut back).await.unwrap();
        back
    };
    assert_eq!(ask(client_hello(Some("kafka-bootstrap.ns.svc"))).await, "bootstrap");
    assert_eq!(ask(client_hello(Some("kafka-0.kafka-brokers.ns.svc"))).await, "broker");
    // Without TLS (no name) it goes to the Service, even if the pod was named first.
    assert_eq!(ask(vec![0, 0, 0, 9]).await, "bootstrap");
    // Taken. A second instance reports the problem.
    let other = Routers::default();
    let again = other.sync(HashMap::from([(addr, vec![Target { pod: false, host: "x".into(), forward_port: broker }])]));
    assert_eq!(again.len(), 1, "{again:?}");
    // When the address is closed, its open connections end too.
    let mut open = TcpStream::connect(addr).await.unwrap();
    open.write_all(&client_hello(Some("kafka-1.kafka-brokers.ns.svc"))).await.unwrap();
    let _upstream = held.await.unwrap();
    routers.sync(HashMap::new());
    let end = tokio::time::timeout(Duration::from_secs(5), open.read(&mut [0u8; 1])).await;
    assert!(matches!(end, Ok(Ok(0) | Err(_))), "{end:?}");
}
