//! Die Gegenstelle des Weiterleiters (`relay/OcdeckRelay.java`) auf dem Rechner: ocdeck hält einige
//! Verbindungen zu seinem Tunnel-Port offen und reicht jede Verbindung, die er darüber anfragt, an
//! die App auf dem Rechner. Das Protokoll beschreibt die Javadoc von `OcdeckRelay`.

use std::{
    collections::BTreeMap,
    sync::{
        atomic::{AtomicU64, AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::Notify,
    task::{JoinHandle, JoinSet},
};

/// So viele Verbindungen hält ocdeck zum Weiterleiter offen.
const POOL: usize = 4;
/// Schließt sich eine Tunnel-Verbindung schneller, lauscht im Pod noch niemand.
const QUICK_CLOSE: Duration = Duration::from_millis(1500);
/// So lange darf die App auf dem Rechner brauchen, eine Verbindung anzunehmen. Bleibt unter
/// `PROBE_WAIT_MS` in `OcdeckRelay`: So lange wartet der Weiterleiter auf die Antwort zu einer
/// Probe, danach schließt er den Tunnel.
const CONNECT_LOCAL: Duration = Duration::from_secs(2);

/// Was der Weiterleiter auf einer wartenden Verbindung schickt, wie in `OcdeckRelay`.
const PING: u8 = 0;
const CONNECT: u8 = 1;
const PROBE: u8 = 2;
/// Die Antwort von ocdeck, wie in `OcdeckRelay`: Die App auf dem Rechner nimmt an oder nicht.
const YES: u8 = 1;
const NO: u8 = 0;

/// Wie es um den Tunnel steht.
#[derive(Default)]
pub struct Pool {
    /// Verbindungen, die gerade auf eine Aufgabe warten.
    idle: AtomicUsize,
    /// Verbindungen, die stehen (länger offen als `QUICK_CLOSE` oder mit einer Nachricht), wartend
    /// oder in Gebrauch; wie `LIVE` in `OcdeckRelay`.
    alive: AtomicUsize,
    /// Wie viele Verbindungen aus dem Cluster schon zur App gingen.
    pub served: AtomicU64,
    /// Zuletzt hat die lokale App eine Verbindung angenommen, für eine Anfrage oder eine Probe: für
    /// die Fristen und mit der Uhrzeit für die Oberfläche (`now_ms`).
    app_seen: std::sync::Mutex<Option<(tokio::time::Instant, u64)>>,
    wake: Notify,
}

impl Pool {
    /// Steht mindestens eine Verbindung zum Weiterleiter, wartend oder in Gebrauch?
    pub fn connected(&self) -> bool {
        self.alive.load(Ordering::SeqCst) > 0
    }

    /// Die lokale App hat gerade eine Verbindung angenommen.
    pub(crate) fn mark_app_seen(&self) {
        *self.app_seen.lock().unwrap() = Some((tokio::time::Instant::now(), crate::oc::now_ms()));
    }

    /// Wann die lokale App zuletzt eine Verbindung angenommen hat, für die Fristen und als Uhrzeit.
    pub(crate) fn app_seen(&self) -> Option<(tokio::time::Instant, u64)> {
        *self.app_seen.lock().unwrap()
    }
}

/// Wie eine Verbindung zum Weiterleiter im `Pool` zählt, solange sie offen ist: in `idle`, bis sie
/// eine Aufgabe bekommt, in `alive`, sobald sie steht.
struct Counted {
    pool: Arc<Pool>,
    idle: bool,
    alive: bool,
}

impl Counted {
    fn new(pool: Arc<Pool>) -> Self {
        pool.idle.fetch_add(1, Ordering::SeqCst);
        Self { pool, idle: true, alive: false }
    }

    fn mark_alive(&mut self) {
        if !std::mem::replace(&mut self.alive, true) {
            self.pool.alive.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// Die Verbindung wartet nicht mehr auf eine Aufgabe; der Vorrat öffnet eine neue.
    fn leave_idle(&mut self) {
        if std::mem::replace(&mut self.idle, false) {
            self.pool.idle.fetch_sub(1, Ordering::SeqCst);
            self.pool.wake.notify_one();
        }
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        self.leave_idle();
        if self.alive {
            self.pool.alive.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

/// Hält Verbindungen zum Weiterleiter offen. `tunnel` ist der lokale Port des Forwards zum
/// Tunnel-Port im Pod, `ports` legt Ports der App auf andere lokale Ports. Wer die Aufgabe
/// abbricht, beendet auch ihre Verbindungen.
pub fn spawn_pool(tunnel: u16, ports: BTreeMap<u16, u16>, pool: Arc<Pool>) -> JoinHandle<()> {
    tokio::spawn(async move {
        let ports = Arc::new(ports);
        let mut connections = JoinSet::new();
        let mut failures: u32 = 0;
        loop {
            while pool.idle.load(Ordering::SeqCst) < POOL {
                match TcpStream::connect(("127.0.0.1", tunnel)).await {
                    Ok(stream) => {
                        let _ = stream.set_nodelay(true);
                        let (counted, ports) = (Counted::new(pool.clone()), ports.clone());
                        connections.spawn(async move { serve_tunnel(stream, &ports, counted).await });
                    }
                    Err(_) => break,
                }
            }
            // Fertige Verbindungen abräumen, damit die Liste nicht wächst.
            while connections.try_join_next().is_some() {}
            if pool.connected() {
                failures = 0;
                // Bis eine Verbindung ihre Aufgabe bekommt oder abbricht.
                let _ = tokio::time::timeout(Duration::from_secs(1), pool.wake.notified()).await;
            } else {
                // Brechen die Verbindungen sofort wieder ab, lauscht im Pod noch niemand (der Weiterleiter
                // startet noch): langsamer versuchen, sonst flutete ocdeck `oc port-forward` mit Versuchen.
                failures = (failures + 1).min(5);
                tokio::time::sleep(Duration::from_millis(400 * u64::from(failures))).await;
            }
        }
    })
}

/// Eine Verbindung zum Weiterleiter, bis sie eine Verbindung zur App getragen hat oder abbricht.
async fn serve_tunnel(mut stream: TcpStream, ports: &BTreeMap<u16, u16>, mut counted: Counted) {
    let opened = tokio::time::Instant::now();
    loop {
        let read = if counted.alive {
            stream.read_u8().await
        } else {
            match tokio::time::timeout(QUICK_CLOSE.saturating_sub(opened.elapsed()), stream.read_u8()).await {
                Ok(r) => r,
                Err(_) => {
                    counted.mark_alive();
                    continue;
                }
            }
        };
        let Ok(kind) = read else { return };
        counted.mark_alive();
        if kind == PING {
            continue;
        }
        let Ok(port) = stream.read_u16().await else { return };
        let local = ports.get(&port).copied().unwrap_or(port);
        let app = tokio::time::timeout(CONNECT_LOCAL, TcpStream::connect(("127.0.0.1", local))).await.ok().and_then(Result::ok);
        if app.is_some() {
            counted.pool.mark_app_seen();
        }
        match (kind, app) {
            (PROBE, app) => {
                if stream.write_u8(if app.is_some() { YES } else { NO }).await.is_err() {
                    return;
                }
            }
            (CONNECT, Some(mut app)) => {
                counted.pool.served.fetch_add(1, Ordering::SeqCst);
                counted.leave_idle();
                let _ = app.set_nodelay(true);
                if stream.write_u8(YES).await.is_ok() {
                    let _ = tokio::io::copy_bidirectional(&mut stream, &mut app).await;
                }
                return;
            }
            _ => {
                let _ = stream.write_u8(NO).await;
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        disk::TempDir,
        takeover::{CLASS_NAME, RELAY_CLASS},
    };

    /// Weiterleiter und Gegenstelle zusammen, mit einer echten JVM, falls es eine gibt.
    #[tokio::test]
    async fn a_connection_travels_through_the_relay_to_the_local_app() {
        if std::process::Command::new("java").arg("-version").output().is_err() {
            eprintln!("kein java, übersprungen");
            return;
        }
        let dir = TempDir::new("relay");
        std::fs::write(dir.join("OcdeckRelay.class"), RELAY_CLASS).unwrap();
        let free = || std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let (tunnel, health, app_port, local_app) = (free(), free(), free(), free());
        let mut relay = tokio::process::Command::new("java")
            .args(["-cp", &dir.display().to_string(), CLASS_NAME])
            .args([tunnel, health, app_port, app_port].map(|p| p.to_string()))
            .stdout(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        // Die lokale App: ein Echo mit Vorsilbe.
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", local_app)).await.unwrap();
        let app = tokio::spawn(async move {
            while let Ok((mut s, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut buf = [0u8; 64];
                    if let Ok(n) = s.read(&mut buf).await {
                        let _ = s.write_all(&[b"lokal:", &buf[..n]].concat()).await;
                    }
                });
            }
        });
        let ready = || async move {
            let Ok(mut s) = TcpStream::connect(("127.0.0.1", health)).await else { return String::new() };
            let _ = s.write_all(b"GET /ocdeck/ready HTTP/1.1\r\nHost: x\r\n\r\n").await;
            let mut out = String::new();
            let _ = s.read_to_string(&mut out).await;
            out
        };
        let until = |deadline: u64| tokio::time::Instant::now() + Duration::from_millis(deadline);
        // Ohne ocdeck ist der Pod nicht bereit.
        let end = until(15000);
        let mut first = String::new();
        while tokio::time::Instant::now() < end {
            first = ready().await;
            if !first.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        assert!(first.starts_with("HTTP/1.1 503") && first.contains("ocdeck ist nicht verbunden"), "{first}");

        // Trägt die einzige Verbindung von ocdeck gerade eine Anfrage, ist ocdeck trotzdem verbunden.
        let mut busy = TcpStream::connect(("127.0.0.1", tunnel)).await.unwrap();
        let client = TcpStream::connect(("127.0.0.1", app_port)).await.unwrap();
        assert_eq!(busy.read_u8().await.unwrap(), CONNECT);
        assert_eq!(busy.read_u16().await.unwrap(), app_port);
        busy.write_u8(YES).await.unwrap();
        let answer = ready().await;
        assert!(answer.starts_with("HTTP/1.1 503") && answer.contains("Alle Verbindungen von ocdeck sind belegt"), "{answer}");
        drop((busy, client));

        let pool = Arc::new(Pool::default());
        let task = spawn_pool(tunnel, BTreeMap::from([(app_port, local_app)]), pool.clone());
        let end = until(10000);
        let mut answer = String::new();
        while tokio::time::Instant::now() < end {
            answer = ready().await;
            if answer.starts_with("HTTP/1.1 200") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
        assert!(pool.connected());

        // Mehrere Verbindungen gleichzeitig, mehr als im Vorrat.
        let mut calls = Vec::new();
        for i in 0..10 {
            calls.push(tokio::spawn(async move {
                let mut s = TcpStream::connect(("127.0.0.1", app_port)).await.unwrap();
                s.write_all(format!("anfrage {i}").as_bytes()).await.unwrap();
                let mut out = String::new();
                let _ = tokio::time::timeout(Duration::from_secs(10), s.read_to_string(&mut out)).await;
                out
            }));
        }
        for (i, call) in calls.into_iter().enumerate() {
            assert_eq!(call.await.unwrap(), format!("lokal:anfrage {i}"));
        }
        assert!(pool.served.load(Ordering::SeqCst) >= 10);

        // Ist die App weg, ist der Pod nicht mehr bereit.
        app.abort();
        let end = until(10000);
        while tokio::time::Instant::now() < end {
            answer = ready().await;
            if answer.starts_with("HTTP/1.1 503") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        assert!(answer.starts_with("HTTP/1.1 503") && answer.contains("Die App antwortet nicht"), "{answer}");
        task.abort();
        let _ = relay.kill().await;
    }

    /// Ein Weiterleiter, der die erste Verbindung von ocdeck gleich für eine Anfrage braucht.
    #[tokio::test]
    async fn a_connection_in_use_counts_as_connected_and_ends_with_the_pool() {
        let relay = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let app = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let app_port = app.local_addr().unwrap().port();
        let pool = Arc::new(Pool::default());
        let task = spawn_pool(relay.local_addr().unwrap().port(), BTreeMap::new(), pool.clone());
        let (mut busy, _) = relay.accept().await.unwrap();
        busy.write_u8(CONNECT).await.unwrap();
        busy.write_u16(app_port).await.unwrap();
        let (_app_side, _) = app.accept().await.unwrap();
        assert_eq!(busy.read_u8().await.unwrap(), YES);
        // Die übrigen Verbindungen stehen erst nach `QUICK_CLOSE`; die eine in Gebrauch schon jetzt.
        assert!(pool.connected());
        assert_eq!(pool.served.load(Ordering::SeqCst), 1);

        task.abort();
        let end = tokio::time::timeout(Duration::from_secs(5), busy.read_u8()).await;
        assert!(matches!(end, Ok(Err(_))), "{end:?}");
    }
}
