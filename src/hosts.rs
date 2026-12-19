//! Names from the cluster for the local app, for example the Kafka brokers.
//!
//! After the first contact, Kafka tells the client the addresses of its brokers
//! (`kafka-0.kafka-brokers.ns.svc:9093`), and the client connects to them directly. These names
//! don't exist on the machine, and rewriting them to `localhost` fails the name check with TLS. So
//! the app keeps the names. A small Java agent (`agent/OcdeckHosts.java`) makes its JVM resolve
//! exactly these names to addresses on the machine, and all others as usual. ocdeck accepts there
//! on the same port and passes the connection on unchanged to the forward to the Service or pod.
//! TLS stays end to end, including the name check.
//!
//! Every target gets its own address under 127.0.0.0/8, derived from the local port of its
//! forward. Where that doesn't work (macOS only knows 127.0.0.1 without setup), all share
//! 127.0.0.1, and ocdeck tells the target by the name in the TLS handshake (SNI).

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

/// The agent's compiled classes (see `agent/`), with their path in the jar.
const CLASSES: &[(&str, &[u8])] = &[
    ("OcdeckHosts.class", include_bytes!("../agent/OcdeckHosts.class")),
    ("OcdeckHosts$1.class", include_bytes!("../agent/OcdeckHosts$1.class")),
    ("OcdeckHosts$2.class", include_bytes!("../agent/OcdeckHosts$2.class")),
    ("OcdeckResolver.class", include_bytes!("../agent/OcdeckResolver.class")),
    ("OcdeckResolver$1.class", include_bytes!("../agent/OcdeckResolver$1.class")),
];
const MANIFEST: &str = "Manifest-Version: 1.0\r\nPremain-Class: OcdeckHosts\r\n\r\n";
/// From Java 18 on, the ServiceLoader finds the resolver through this.
const SERVICE: (&str, &str) = ("META-INF/services/java.net.spi.InetAddressResolverProvider", "OcdeckResolver\n");

/// How long ocdeck waits for the start of the TLS handshake to tell the target.
const HELLO_WAIT: Duration = Duration::from_secs(3);
/// `sni` reads the first TLS record, which is a 5 byte header and at most 16 KB of content (RFC 8446, 5.1).
const HELLO_MAX: usize = 5 + (1 << 14);

/// The agent's jar.
pub fn agent_jar() -> Vec<u8> {
    let mut entries: Vec<(&str, &[u8])> = vec![("META-INF/MANIFEST.MF", MANIFEST.as_bytes()), (SERVICE.0, SERVICE.1.as_bytes())];
    entries.extend(CLASSES.iter().copied());
    zip(&entries)
}

/// A zip without compression, with a fixed date, so the same content gives the same bytes.
fn zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    // 1 January 2000, 00:00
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
                out.extend_from_slice(&20u16.to_le_bytes()); // made by
            }
            out.extend_from_slice(&20u16.to_le_bytes()); // needs version 2.0
            out.extend_from_slice(&0x0800u16.to_le_bytes()); // names in UTF-8
            out.extend_from_slice(&0u16.to_le_bytes()); // stored, not compressed
            out.extend_from_slice(&TIME.to_le_bytes());
            out.extend_from_slice(&DATE.to_le_bytes());
            out.extend_from_slice(&crc.to_le_bytes());
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(&(name.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes()); // no extra field
            if central {
                out.extend_from_slice(&0u16.to_le_bytes()); // no comment
                out.extend_from_slice(&0u16.to_le_bytes()); // disk number
                out.extend_from_slice(&0u16.to_le_bytes()); // internal attributes
                out.extend_from_slice(&0u32.to_le_bytes()); // external attributes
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

/// Can more addresses under 127.0.0.0/8 be used? Yes on Linux and Windows, on macOS only after
/// setup. `OCDECK_SHARED_LOOPBACK` forces the macOS behavior (for the tests).
pub fn distinct_loopback() -> bool {
    static ANSWER: OnceLock<bool> = OnceLock::new();
    *ANSWER.get_or_init(|| {
        std::env::var_os("OCDECK_SHARED_LOOPBACK").is_none() && std::net::TcpListener::bind((Ipv4Addr::new(127, 0, 0, 2), 0)).is_ok()
    })
}

/// The address on the machine for a target. It comes from the local port of its forward, so it is
/// unique and stays the same across restarts (ocdeck remembers the ports).
fn ip_for(local_port: u16, distinct: bool) -> Ipv4Addr {
    let [hi, lo] = local_port.to_be_bytes();
    if !distinct || (hi == 0 && lo <= 1) {
        return Ipv4Addr::LOCALHOST;
    }
    Ipv4Addr::new(127, 0, hi, lo)
}

/// The address on the machine per name, in the order of `routes`. A name resolves to one address
/// only. If it comes with several ports (Kafka with and without TLS), the first one's address
/// applies to all.
fn addresses(routes: &[HostRoute], distinct: bool) -> Vec<(&str, Ipv4Addr)> {
    let mut out: Vec<(&str, Ipv4Addr)> = Vec::new();
    for r in routes {
        if !out.iter().any(|(host, _)| *host == r.host) {
            out.push((&r.host, ip_for(r.link.local_port, distinct)));
        }
    }
    out
}

/// The file for the agent, with lines as in /etc/hosts.
pub fn hosts_file(routes: &[HostRoute], distinct: bool) -> String {
    let mut out = String::from("# Written by ocdeck. Names from the cluster that the agent points to this machine.\n");
    for (host, ip) in addresses(routes, distinct) {
        out.push_str(&format!("{ip} {host}\n"));
    }
    out
}

/// Where ocdeck accepts for these names. Per name and port, the address from `hosts_file` with the target.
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

/// The name from the TLS ClientHello (SNI), once it is complete. `Err(())` means this is no TLS
/// handshake or it contains no name. `Ok(None)` means bytes are still missing.
fn sni(buf: &[u8]) -> Result<Option<String>, ()> {
    // TLS record with type 22 (handshake), version, length.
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
    // Handshake with type 1 (ClientHello), length (3 bytes), version, random, session, cipher, compression.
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
        // server_name has the list length, then entries (type 0 = host name, length, name).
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

/// A target at an address. The name as the app uses it, and the local port of the forward.
/// `pod` means the target is a single pod (a broker). Without a name in the handshake, a connection
/// goes to a Service, because the first contact (bootstrap) can hit any broker.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Target {
    pub pod: bool,
    pub host: String,
    pub forward_port: u16,
}

/// Which forward gets a connection. The one for the name from the handshake, otherwise a Service,
/// otherwise the first.
fn pick(targets: &[Target], host: Option<&str>) -> Option<u16> {
    let host = host.map(|h| h.trim_end_matches('.').to_ascii_lowercase());
    host.and_then(|h| targets.iter().find(|t| t.host == h))
        .or_else(|| targets.iter().find(|t| !t.pod))
        .or_else(|| targets.first())
        .map(|t| t.forward_port)
}

/// The addresses where ocdeck accepts for the local runs.
#[derive(Default)]
pub struct Routers {
    open: Mutex<HashMap<SocketAddrV4, (Arc<RwLock<Vec<Target>>>, JoinHandle<()>)>>,
}

impl Routers {
    /// Brings the addresses to the wanted state. Opens new ones, adjusts existing ones, closes the rest.
    /// Returns those that could not be opened.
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
                    problems
                        .push(format!("Can't open {addr} on this machine ({e}). Is something already running there, like a local Kafka?"));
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

/// Accepts at an address. Cancelling the task (`sync`) also ends its connections.
async fn serve(listener: TcpListener, targets: Arc<RwLock<Vec<Target>>>) {
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                // If the address accepts nothing any more, the task ends and `sync` can open it again.
                // The open connections should not go down with it.
                let Ok((socket, _)) = accepted else {
                    connections.detach_all();
                    return;
                };
                let targets = targets.clone();
                connections.spawn(async move {
                    let _ = pass_on(socket, &targets).await;
                });
            }
            // Clean up finished connections so the list doesn't grow.
            Some(_) = connections.join_next() => {}
        }
    }
}

/// One connection. Reads the start (with TLS up to the name), then passes it on to the matching forward.
async fn pass_on(mut socket: TcpStream, targets: &RwLock<Vec<Target>>) -> std::io::Result<()> {
    let _ = socket.set_nodelay(true);
    let mut buf = Vec::with_capacity(2048);
    let mut host = None;
    let deadline = tokio::time::Instant::now() + HELLO_WAIT;
    // Kafka talks first. If the client stays silent, go on without a name.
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
#[path = "../tests/unit/hosts.tests.rs"]
mod tests;
