//! Namen aus dem Cluster für die lokale App, etwa die Broker von Kafka.
//!
//! Kafka nennt dem Client nach dem ersten Kontakt die Adressen seiner Broker
//! (`kafka-0.kafka-brokers.ns.svc:9093`), und der Client verbindet sich direkt dorthin. Auf dem
//! Rechner gibt es diese Namen nicht, und ein Umschreiben auf `localhost` scheitert bei TLS an der
//! Prüfung des Namens. Deshalb behält die App die Namen: Ein kleiner Java-Agent
//! (`agent/OcdeckHosts.java`) lässt ihre JVM genau diese Namen auf Adressen auf dem Rechner auflösen,
//! alle anderen wie immer. Dort nimmt ocdeck am selben Port an und reicht die Verbindung
//! unverändert an den Forward zum Service oder Pod weiter. TLS bleibt Ende zu Ende, mitsamt der
//! Prüfung des Namens.
//!
//! Jedes Ziel bekommt eine eigene Adresse unter 127.0.0.0/8, abgeleitet aus dem lokalen Port seines
//! Forwards. Wo das nicht geht (macOS kennt ohne Einrichtung nur 127.0.0.1), teilen sich alle
//! 127.0.0.1, und ocdeck erkennt das Ziel am Namen im TLS-Handshake (SNI).

use std::{
    collections::HashMap,
    net::{Ipv4Addr, SocketAddrV4},
    sync::{Arc, Mutex, OnceLock, RwLock},
    time::Duration,
};

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    task::{JoinHandle, JoinSet},
};

use crate::local::HostRoute;

/// Die übersetzten Klassen des Agenten (siehe `agent/`), mit Pfad im Jar.
const CLASSES: &[(&str, &[u8])] = &[
    ("OcdeckHosts.class", include_bytes!("../agent/OcdeckHosts.class")),
    ("OcdeckHosts$1.class", include_bytes!("../agent/OcdeckHosts$1.class")),
    ("OcdeckHosts$2.class", include_bytes!("../agent/OcdeckHosts$2.class")),
    ("OcdeckResolver.class", include_bytes!("../agent/OcdeckResolver.class")),
    ("OcdeckResolver$1.class", include_bytes!("../agent/OcdeckResolver$1.class")),
];
const MANIFEST: &str = "Manifest-Version: 1.0\r\nPremain-Class: OcdeckHosts\r\n\r\n";
/// Ab Java 18 findet der ServiceLoader die Auflösung hierüber.
const SERVICE: (&str, &str) = ("META-INF/services/java.net.spi.InetAddressResolverProvider", "OcdeckResolver\n");

/// So lange wartet ocdeck auf den Anfang des TLS-Handshakes, um das Ziel zu erkennen.
const HELLO_WAIT: Duration = Duration::from_secs(3);
/// `sni` liest den ersten TLS-Record: 5 Bytes Kopf und höchstens 16 KB Inhalt (RFC 8446, 5.1).
const HELLO_MAX: usize = 5 + (1 << 14);

/// Das Jar des Agenten.
pub fn agent_jar() -> Vec<u8> {
    let mut entries: Vec<(&str, &[u8])> = vec![("META-INF/MANIFEST.MF", MANIFEST.as_bytes()), (SERVICE.0, SERVICE.1.as_bytes())];
    entries.extend(CLASSES.iter().copied());
    zip(&entries)
}

/// Ein Zip ohne Kompression, mit festem Datum: Gleicher Inhalt gibt gleiche Bytes.
fn zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    // 1.1.2000, 00:00
    const TIME: u16 = 0;
    const DATE: u16 = (20 << 9) | (1 << 5) | 1;
    let mut out = Vec::new();
    let mut central = Vec::new();
    for (name, data) in entries {
        let offset = out.len() as u32;
        let crc = crc32(data);
        let header = |out: &mut Vec<u8>, central: bool| {
            out.extend_from_slice(if central { &[0x50, 0x4b, 0x01, 0x02] } else { &[0x50, 0x4b, 0x03, 0x04] });
            if central {
                out.extend_from_slice(&20u16.to_le_bytes()); // erstellt mit
            }
            out.extend_from_slice(&20u16.to_le_bytes()); // braucht Version 2.0
            out.extend_from_slice(&0x0800u16.to_le_bytes()); // Namen in UTF-8
            out.extend_from_slice(&0u16.to_le_bytes()); // gespeichert, nicht komprimiert
            out.extend_from_slice(&TIME.to_le_bytes());
            out.extend_from_slice(&DATE.to_le_bytes());
            out.extend_from_slice(&crc.to_le_bytes());
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(&(name.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes()); // kein Zusatzfeld
            if central {
                out.extend_from_slice(&0u16.to_le_bytes()); // kein Kommentar
                out.extend_from_slice(&0u16.to_le_bytes()); // Datenträger
                out.extend_from_slice(&0u16.to_le_bytes()); // interne Attribute
                out.extend_from_slice(&0u32.to_le_bytes()); // externe Attribute
                out.extend_from_slice(&offset.to_le_bytes());
            }
            out.extend_from_slice(name.as_bytes());
        };
        header(&mut out, false);
        out.extend_from_slice(data);
        header(&mut central, true);
    }
    let start = out.len() as u32;
    out.extend_from_slice(&central);
    out.extend_from_slice(&[0x50, 0x4b, 0x05, 0x06, 0, 0, 0, 0]);
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(central.len() as u32).to_le_bytes());
    out.extend_from_slice(&start.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xedb8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

/// Lassen sich weitere Adressen unter 127.0.0.0/8 belegen? Linux und Windows ja, macOS nur nach
/// Einrichtung. `OCDECK_SHARED_LOOPBACK` erzwingt das Verhalten von macOS (für die Tests).
pub fn distinct_loopback() -> bool {
    static ANSWER: OnceLock<bool> = OnceLock::new();
    *ANSWER.get_or_init(|| {
        std::env::var_os("OCDECK_SHARED_LOOPBACK").is_none() && std::net::TcpListener::bind((Ipv4Addr::new(127, 0, 0, 2), 0)).is_ok()
    })
}

/// Die Adresse auf dem Rechner für ein Ziel: aus dem lokalen Port seines Forwards, also eindeutig
/// und über Neustarts gleich (die Ports merkt sich ocdeck).
fn ip_for(local_port: u16, distinct: bool) -> Ipv4Addr {
    let [hi, lo] = local_port.to_be_bytes();
    if !distinct || (hi == 0 && lo <= 1) {
        return Ipv4Addr::LOCALHOST;
    }
    Ipv4Addr::new(127, 0, hi, lo)
}

/// Die Adresse auf dem Rechner je Name, in der Reihenfolge von `routes`. Ein Name löst sich nur
/// auf eine Adresse auf: Steht er mit mehreren Ports da (Kafka mit und ohne TLS), gilt für alle
/// die des ersten.
fn addresses(routes: &[HostRoute], distinct: bool) -> Vec<(&str, Ipv4Addr)> {
    let mut out: Vec<(&str, Ipv4Addr)> = Vec::new();
    for r in routes {
        if !out.iter().any(|(host, _)| *host == r.host) {
            out.push((&r.host, ip_for(r.link.local_port, distinct)));
        }
    }
    out
}

/// Die Datei für den Agenten, Zeilen wie in /etc/hosts.
pub fn hosts_file(routes: &[HostRoute], distinct: bool) -> String {
    let mut out = String::from("# Von ocdeck geschrieben: Namen aus dem Cluster, die der Agent auf den Rechner zeigen lässt.\n");
    for (host, ip) in addresses(routes, distinct) {
        out.push_str(&format!("{ip} {host}\n"));
    }
    out
}

/// Wo ocdeck für diese Namen annimmt: je Name und Port die Adresse aus `hosts_file` mit dem Ziel.
pub fn listeners(routes: &[HostRoute], distinct: bool) -> Vec<(SocketAddrV4, Target)> {
    let addresses = addresses(routes, distinct);
    routes
        .iter()
        .filter_map(|r| {
            let (_, ip) = addresses.iter().find(|(host, _)| *host == r.host)?;
            let target = Target { pod: r.link.pod.is_some(), host: r.host.clone(), forward_port: r.link.local_port };
            Some((SocketAddrV4::new(*ip, r.port), target))
        })
        .collect()
}

/// Der Name aus dem TLS-ClientHello (SNI), sobald er vollständig da ist. `Err(())`: Das ist kein
/// TLS-Handshake oder er enthält keinen Namen; `Ok(None)`: Es fehlen noch Bytes.
fn sni(buf: &[u8]) -> Result<Option<String>, ()> {
    // TLS-Record: Typ 22 (Handshake), Version, Länge.
    if buf.is_empty() {
        return Ok(None);
    }
    if buf[0] != 22 {
        return Err(());
    }
    if buf.len() < 5 {
        return Ok(None);
    }
    let len = usize::from(u16::from_be_bytes([buf[3], buf[4]]));
    if buf.len() < 5 + len {
        return Ok(None);
    }
    let mut r = Reader { buf: &buf[5..5 + len], pos: 0 };
    // Handshake: Typ 1 (ClientHello), Länge (3 Bytes), Version, Zufall, Session, Cipher, Kompression.
    if r.u8()? != 1 {
        return Err(());
    }
    r.skip(3)?;
    r.skip(2 + 32)?;
    let n = usize::from(r.u8()?);
    r.skip(n)?;
    let n = usize::from(r.u16()?);
    r.skip(n)?;
    let n = usize::from(r.u8()?);
    r.skip(n)?;
    let total = usize::from(r.u16()?);
    let end = r.pos + total;
    while r.pos + 4 <= end {
        let kind = r.u16()?;
        let n = usize::from(r.u16()?);
        if kind != 0 {
            r.skip(n)?;
            continue;
        }
        // server_name: Listenlänge, dann Einträge (Typ 0 = Hostname, Länge, Name).
        let list_end = r.pos + 2 + usize::from(r.u16()?);
        while r.pos + 3 <= list_end {
            let name_type = r.u8()?;
            let n = usize::from(r.u16()?);
            let name = r.take(n)?;
            if name_type == 0 {
                return std::str::from_utf8(name).map(|s| Some(s.to_ascii_lowercase())).map_err(|_| ());
            }
        }
        return Err(());
    }
    Err(())
}

struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], ()> {
        let out = self.buf.get(self.pos..self.pos + n).ok_or(())?;
        self.pos += n;
        Ok(out)
    }
    fn skip(&mut self, n: usize) -> Result<(), ()> {
        self.take(n).map(|_| ())
    }
    fn u8(&mut self) -> Result<u8, ()> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16, ()> {
        let b = self.take(2)?;
        Ok(u16::from_be_bytes([b[0], b[1]]))
    }
}

/// Ein Ziel an einer Adresse: der Name, wie ihn die App benutzt, und der lokale Port des Forwards.
/// `pod`: Das Ziel ist ein einzelner Pod (ein Broker). Ohne Namen im Handshake geht eine Verbindung
/// an einen Service, denn der erste Kontakt (Bootstrap) kann jeden Broker treffen.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Target {
    pub pod: bool,
    pub host: String,
    pub forward_port: u16,
}

/// Welcher Forward eine Verbindung bekommt: der zum Namen aus dem Handshake, sonst ein Service,
/// sonst der erste.
fn pick(targets: &[Target], host: Option<&str>) -> Option<u16> {
    let host = host.map(|h| h.trim_end_matches('.').to_ascii_lowercase());
    host.and_then(|h| targets.iter().find(|t| t.host == h))
        .or_else(|| targets.iter().find(|t| !t.pod))
        .or_else(|| targets.first())
        .map(|t| t.forward_port)
}

/// Die Adressen, an denen ocdeck für die lokalen Starts annimmt.
#[derive(Default)]
pub struct Routers {
    open: Mutex<HashMap<SocketAddrV4, (Arc<RwLock<Vec<Target>>>, JoinHandle<()>)>>,
}

impl Routers {
    /// Bringt die Adressen auf den gewünschten Stand: neue öffnen, bestehende anpassen, übrige schließen.
    /// Gibt zurück, welche sich nicht öffnen ließen.
    pub fn sync(&self, wanted: HashMap<SocketAddrV4, Vec<Target>>) -> Vec<String> {
        let mut problems = Vec::new();
        let mut open = self.open.lock().unwrap();
        open.retain(|addr, (_, task)| {
            let keep = wanted.contains_key(addr) && !task.is_finished();
            if !keep {
                task.abort();
            }
            keep
        });
        for (addr, mut targets) in wanted {
            targets.sort();
            targets.dedup();
            if let Some((current, _)) = open.get(&addr) {
                *current.write().unwrap() = targets;
                continue;
            }
            let listener = match std::net::TcpListener::bind(addr).and_then(|l| l.set_nonblocking(true).map(|_| l)) {
                Ok(l) => l,
                Err(e) => {
                    problems.push(format!("{addr} lässt sich auf dem Rechner nicht öffnen ({e}). Läuft dort schon etwas, etwa ein lokales Kafka?"));
                    continue;
                }
            };
            let listener = match TcpListener::from_std(listener) {
                Ok(l) => l,
                Err(e) => {
                    problems.push(format!("{addr}: {e}"));
                    continue;
                }
            };
            let current = Arc::new(RwLock::new(targets));
            let task = tokio::spawn(serve(listener, current.clone()));
            open.insert(addr, (current, task));
        }
        problems
    }
}

impl Drop for Routers {
    fn drop(&mut self) {
        for (_, (_, task)) in self.open.lock().unwrap().drain() {
            task.abort();
        }
    }
}

/// Nimmt an einer Adresse an. Wer die Aufgabe abbricht (`sync`), beendet auch ihre Verbindungen.
async fn serve(listener: TcpListener, targets: Arc<RwLock<Vec<Target>>>) {
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                // Nimmt die Adresse nichts mehr an, endet die Aufgabe, und `sync` kann sie neu öffnen;
                // die offenen Verbindungen sollen das nicht mitreißen.
                let Ok((socket, _)) = accepted else {
                    connections.detach_all();
                    return;
                };
                let targets = targets.clone();
                connections.spawn(async move {
                    let _ = pass_on(socket, &targets).await;
                });
            }
            // Fertige Verbindungen abräumen, damit die Liste nicht wächst.
            Some(_) = connections.join_next() => {}
        }
    }
}

/// Eine Verbindung: den Anfang lesen (bei TLS bis zum Namen), dann zum passenden Forward durchreichen.
async fn pass_on(mut socket: TcpStream, targets: &RwLock<Vec<Target>>) -> std::io::Result<()> {
    let _ = socket.set_nodelay(true);
    let mut buf = Vec::with_capacity(2048);
    let mut host = None;
    let deadline = tokio::time::Instant::now() + HELLO_WAIT;
    // Kafka spricht zuerst; bleibt der Client still, geht es ohne Namen weiter.
    loop {
        match sni(&buf) {
            Ok(Some(h)) => {
                host = Some(h);
                break;
            }
            Err(()) => break,
            Ok(None) if buf.len() >= HELLO_MAX => break,
            Ok(None) => {}
        }
        let mut chunk = [0u8; 4096];
        match tokio::time::timeout_at(deadline, socket.read(&mut chunk)).await {
            Ok(Ok(0)) => return Ok(()),
            Ok(Ok(n)) => buf.extend_from_slice(&chunk[..n]),
            Ok(Err(e)) => return Err(e),
            Err(_) => break,
        }
    }
    let port = {
        let targets = targets.read().unwrap();
        pick(&targets, host.as_deref())
    };
    let Some(port) = port else { return Ok(()) };
    let mut upstream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await?;
    let _ = upstream.set_nodelay(true);
    upstream.write_all(&buf).await?;
    tokio::io::copy_bidirectional(&mut socket, &mut upstream).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local::Link;

    /// Ein ClientHello, wie ihn eine JVM schickt, gekürzt auf das Nötige.
    fn client_hello(host: Option<&str>) -> Vec<u8> {
        hello_with(host, &[])
    }

    /// Wie `client_hello`, mit den Erweiterungen `more` hinter dem Namen.
    fn hello_with(host: Option<&str>, more: &[u8]) -> Vec<u8> {
        let mut ext = Vec::new();
        // Eine andere Erweiterung vorweg (supported_versions).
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
        body.push(0); // keine Session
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
        // Unvollständig: weiter lesen.
        assert_eq!(sni(&hello[..3]), Ok(None));
        assert_eq!(sni(&hello[..hello.len() - 1]), Ok(None));
        // Ohne Namen (etwa bei einer IP-Adresse) und ohne TLS (Kafka ohne Verschlüsselung).
        assert_eq!(sni(&client_hello(None)), Err(()));
        assert_eq!(sni(&[0, 0, 0, 20, 0, 18]), Err(()));
        assert_eq!(sni(&[]), Ok(None));
    }

    /// Ein ClientHello, der einen ganzen Record füllt (etwa mit großen Schlüsseln) und in Stücken ankommt.
    #[tokio::test]
    async fn the_name_is_found_in_a_hello_as_large_as_a_record() {
        let name = "kafka-0.kafka-brokers.ns.svc";
        // Eine Erweiterung „padding“ (21), die den Record bis zum Rand füllt.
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
        assert!(reached.is_ok(), "die Verbindung ging nicht an den Forward ihres Namens");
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
        // Die JVM bekommt für den Namen eine Adresse; dort müssen beide Ports offen sein.
        assert_eq!(hosts_file(&routes, true).matches("kafka.ns.svc").count(), 1);
        let ip = Ipv4Addr::new(127, 0, 58, 156);
        let target = |forward_port: u16| Target { pod: false, host: "kafka.ns.svc".into(), forward_port };
        assert_eq!(
            listeners(&routes, true),
            vec![(SocketAddrV4::new(ip, 9092), target(15004)), (SocketAddrV4::new(ip, 9093), target(15005))]
        );
    }

    #[test]
    fn the_agent_jar_is_a_valid_zip() {
        let jar = agent_jar();
        assert_eq!(&jar[..4], &[0x50, 0x4b, 0x03, 0x04]);
        assert_eq!(jar, agent_jar(), "gleicher Inhalt, gleiche Bytes");
        let text = String::from_utf8_lossy(&jar);
        assert!(text.contains("Premain-Class: OcdeckHosts"));
        assert!(text.contains("META-INF/services/java.net.spi.InetAddressResolverProvider"));
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
    }

    #[cfg(unix)]
    #[test]
    fn java_reads_the_agent_jar() {
        // Nur, wenn ein JDK da ist: `jar` muss das Archiv lesen können.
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
        // Zwei „Forwards“, die sich mit ihrem Namen melden.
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
                        // Erst alles lesen, dann schließen: Mit ungelesenen Daten schickte das System
                        // einen Reset, und Windows verwirft dann auch die Antwort davor.
                        let mut rest = Vec::new();
                        let _ = s.read_to_end(&mut rest).await;
                    });
                }
            });
            port
        }
        let bootstrap = echo_server("bootstrap").await;
        let broker = echo_server("broker").await;
        // Ein dritter, der seine Verbindung offen hält.
        let hold = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let holding = hold.local_addr().unwrap().port();
        let held = tokio::spawn(async move { hold.accept().await.unwrap().0 });
        // Wo es geht, an einer eigenen Adresse: So kommt der Test anderen nicht in die Quere. Einen
        // eben freigegebenen Port kann ein anderer Test trotzdem erwischen; dann ein neuer Versuch.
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
        let addr = opened.expect("keine freie Adresse für den Test");
        let ask = |bytes: Vec<u8>| async move {
            let mut s = TcpStream::connect(addr).await.unwrap();
            s.write_all(&bytes).await.unwrap();
            let mut back = String::new();
            s.read_to_string(&mut back).await.unwrap();
            back
        };
        assert_eq!(ask(client_hello(Some("kafka-bootstrap.ns.svc"))).await, "bootstrap");
        assert_eq!(ask(client_hello(Some("kafka-0.kafka-brokers.ns.svc"))).await, "broker");
        // Ohne TLS (kein Name): an den Service, auch wenn der Pod zuerst genannt war.
        assert_eq!(ask(vec![0, 0, 0, 9]).await, "bootstrap");
        // Belegt: Eine zweite Instanz meldet das Problem.
        let other = Routers::default();
        let again = other.sync(HashMap::from([(addr, vec![Target { pod: false, host: "x".into(), forward_port: broker }])]));
        assert_eq!(again.len(), 1, "{again:?}");
        // Wird die Adresse geschlossen, enden auch ihre offenen Verbindungen.
        let mut open = TcpStream::connect(addr).await.unwrap();
        open.write_all(&client_hello(Some("kafka-1.kafka-brokers.ns.svc"))).await.unwrap();
        let _upstream = held.await.unwrap();
        routers.sync(HashMap::new());
        let end = tokio::time::timeout(Duration::from_secs(5), open.read(&mut [0u8; 1])).await;
        assert!(matches!(end, Ok(Ok(0) | Err(_))), "{end:?}");
    }
}
