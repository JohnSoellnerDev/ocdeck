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
