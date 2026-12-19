//! The relay's (`relay/OcdeckRelay.java`) other end on the machine. ocdeck keeps a few connections to
//! the relay's tunnel port open and hands every connection the relay asks for through them to the
//! app on the machine. The Javadoc of `OcdeckRelay` describes the protocol.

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

/// ocdeck keeps this many connections to the relay open.
const POOL: usize = 4;
/// If a tunnel connection closes faster than this, nobody in the pod is listening yet.
const QUICK_CLOSE: Duration = Duration::from_millis(1500);
/// How long the app on the machine may take to accept a connection. Stays under `PROBE_WAIT_MS` in
/// `OcdeckRelay`, which is how long the relay waits for the answer to a probe before it closes the
/// tunnel.
const CONNECT_LOCAL: Duration = Duration::from_secs(2);

/// What the relay sends on a waiting connection, as in `OcdeckRelay`.
const PING: u8 = 0;
const CONNECT: u8 = 1;
const PROBE: u8 = 2;
/// ocdeck's answer, as in `OcdeckRelay`. The app on the machine accepts or it doesn't.
const YES: u8 = 1;
const NO: u8 = 0;

/// The state of the tunnel.
#[derive(Default)]
pub struct Pool {
    /// Connections that are waiting for a task right now.
    idle: AtomicUsize,
    /// Connections that are established (open longer than `QUICK_CLOSE` or with a message), waiting
    /// or in use. Like `LIVE` in `OcdeckRelay`.
    alive: AtomicUsize,
    /// How many connections from the cluster went to the app so far.
    pub served: AtomicU64,
    /// When the local app last accepted a connection, for a request or a probe. It is used for the
    /// deadlines, and with the clock time for the UI (`now_ms`).
    app_seen: std::sync::Mutex<Option<(tokio::time::Instant, u64)>>,
    wake: Notify,
}

impl Pool {
    /// Is at least one connection to the relay established, waiting or in use?
    pub fn connected(&self) -> bool {
        self.alive.load(Ordering::SeqCst) > 0
    }

    /// The local app accepted a connection a moment ago.
    pub(crate) fn mark_app_seen(&self) {
        *self.app_seen.lock().unwrap() = Some((tokio::time::Instant::now(), crate::oc::now_ms()));
    }

    /// When the local app last accepted a connection, for the deadlines and as clock time.
    pub(crate) fn app_seen(&self) -> Option<(tokio::time::Instant, u64)> {
        *self.app_seen.lock().unwrap()
    }
}

/// How a connection to the relay counts in the `Pool` while it is open. It is in `idle` until it gets
/// a task, and in `alive` as soon as it is established.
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

    /// The connection no longer waits for a task. The pool opens a new one.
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

/// Keeps connections to the relay open. `tunnel` is the local port of the forward to the tunnel port
/// in the pod. `ports` maps ports of the app to other local ports. Aborting the task also ends its
/// connections.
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
            // Clear away finished connections so the list doesn't grow.
            while connections.try_join_next().is_some() {}
            if pool.connected() {
                failures = 0;
                // Until a connection gets its task or breaks off.
                let _ = tokio::time::timeout(Duration::from_secs(1), pool.wake.notified()).await;
            } else {
                // If the connections break off right away, nobody in the pod is listening yet (the relay
                // is still starting). Try more slowly, or ocdeck would flood `oc port-forward` with attempts.
                failures = (failures + 1).min(5);
                tokio::time::sleep(Duration::from_millis(400 * u64::from(failures))).await;
            }
        }
    })
}

/// One connection to the relay, until it has carried a connection to the app or breaks off.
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

    /// Relay and its other end together, with a real JVM if there is one.
    #[tokio::test]
    #[expect(clippy::disallowed_methods, reason = "the test runs the relay in a real JVM")]
    async fn a_connection_travels_through_the_relay_to_the_local_app() {
        if std::process::Command::new("java").arg("-version").output().is_err() {
            eprintln!("no java, skipped");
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
        // The local app is an echo with a prefix.
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", local_app)).await.unwrap();
        let app = tokio::spawn(async move {
            while let Ok((mut s, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut buf = [0u8; 64];
                    if let Ok(n) = s.read(&mut buf).await {
                        let _ = s.write_all(&[b"local:", &buf[..n]].concat()).await;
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
        // Without ocdeck the pod is not ready.
        let end = until(15000);
        let mut first = String::new();
        while tokio::time::Instant::now() < end {
            first = ready().await;
            if !first.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        assert!(first.starts_with("HTTP/1.1 503") && first.contains("ocdeck is not connected"), "{first}");

        // While ocdeck's only connection carries a request, ocdeck still counts as connected.
        let mut busy = TcpStream::connect(("127.0.0.1", tunnel)).await.unwrap();
        let client = TcpStream::connect(("127.0.0.1", app_port)).await.unwrap();
        assert_eq!(busy.read_u8().await.unwrap(), CONNECT);
        assert_eq!(busy.read_u16().await.unwrap(), app_port);
        busy.write_u8(YES).await.unwrap();
        let answer = ready().await;
        assert!(answer.starts_with("HTTP/1.1 503") && answer.contains("All connections from ocdeck are busy"), "{answer}");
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

        // Several connections at once, more than the pool holds.
        let mut calls = Vec::new();
        for i in 0..10 {
            calls.push(tokio::spawn(async move {
                let mut s = TcpStream::connect(("127.0.0.1", app_port)).await.unwrap();
                s.write_all(format!("request {i}").as_bytes()).await.unwrap();
                let mut out = String::new();
                let _ = tokio::time::timeout(Duration::from_secs(10), s.read_to_string(&mut out)).await;
                out
            }));
        }
        for (i, call) in calls.into_iter().enumerate() {
            assert_eq!(call.await.unwrap(), format!("local:request {i}"));
        }
        assert!(pool.served.load(Ordering::SeqCst) >= 10);

        // Once the app is gone, the pod is no longer ready.
        app.abort();
        let end = until(10000);
        while tokio::time::Instant::now() < end {
            answer = ready().await;
            if answer.starts_with("HTTP/1.1 503") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        assert!(answer.starts_with("HTTP/1.1 503") && answer.contains("The app doesn't answer"), "{answer}");
        task.abort();
        let _ = relay.kill().await;
    }

    /// A relay that needs ocdeck's first connection for a request right away.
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
        // The other connections only count as established after `QUICK_CLOSE`. The one in use does already.
        assert!(pool.connected());
        assert_eq!(pool.served.load(Ordering::SeqCst), 1);

        task.abort();
        let end = tokio::time::timeout(Duration::from_secs(5), busy.read_u8()).await;
        assert!(matches!(end, Ok(Err(_))), "{end:?}");
    }
}
