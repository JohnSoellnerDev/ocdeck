use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::{broadcast, Notify},
};

use super::*;
use crate::{
    debug, disk::TempDir, files::Download, forward::ForwardManager, kube::PodContainer, localrun, oc::Oc, profiles::Store,
    settings::SettingsStore,
};

const TOKEN: &str = "start-token";

struct Server {
    port: u16,
    app: AppState,
    _dir: TempDir,
}

/// The API on a free port, as `launch` starts it. `oc` is a program that doesn't exist, so
/// nothing in these tests reaches a cluster.
async fn serve() -> Server {
    let dir = TempDir::new("server");
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (events, _) = broadcast::channel(16);
    let oc = Arc::new(Oc::new("ocdeck-test-without-oc".into(), events.clone()));
    let app = Arc::new(App {
        forwards: ForwardManager::new(oc.clone(), events.clone()),
        debug: debug::Sessions::new(events.clone()),
        local: localrun::Runs::new(events.clone()),
        oc,
        store: Store::load(&dir).unwrap(),
        settings: SettingsStore::load(&dir).unwrap(),
        events,
        token: TOKEN.into(),
        port,
        config_dir: dir.to_path_buf(),
        openshift: Default::default(),
        quit: Notify::new(),
        downloads: Default::default(),
        actuators: Default::default(),
    });
    let routes = router(app.clone());
    tokio::spawn(async move { axum::serve(listener, routes).await });
    Server { port, app, _dir: dir }
}

/// Sends a request with the given request line and headers and returns the status and the
/// answer as text. A request that asks for a WebSocket keeps its connection open, so for it
/// only the head of the answer is read. Each request fails after ten seconds instead of hanging.
async fn send(port: u16, head: &str, body: &str) -> (u16, String) {
    let upgrade = head.contains("Connection: Upgrade");
    let exchange = async {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let connection = if upgrade { "" } else { "Connection: close\r\n" };
        let request = format!("{head}\r\n{connection}Content-Length: {}\r\n\r\n{body}", body.len());
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut answer = Vec::new();
        if upgrade {
            let mut buf = [0; 4096];
            while !answer.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = stream.read(&mut buf).await.unwrap();
                assert!(n > 0, "the connection closed before the answer");
                answer.extend_from_slice(&buf[..n]);
            }
        } else {
            stream.read_to_end(&mut answer).await.unwrap();
        }
        let answer = String::from_utf8_lossy(&answer).into_owned();
        let status = answer.split(' ').nth(1).and_then(|s| s.parse().ok()).unwrap_or_else(|| panic!("no status in {answer:?}"));
        (status, answer)
    };
    tokio::time::timeout(std::time::Duration::from_secs(10), exchange).await.unwrap_or_else(|_| panic!("no answer to {head:?}"))
}

fn api(port: u16, host: &str, token: Option<&str>) -> String {
    let token = token.map(|t| format!("\r\nx-ocdeck-token: {t}")).unwrap_or_default();
    format!("GET /api/session HTTP/1.1\r\nHost: {}{token}", host.replace("PORT", &port.to_string()))
}

#[tokio::test]
async fn the_api_answers_only_local_requests_with_the_start_token() {
    let s = serve().await;
    let (status, answer) = send(s.port, &api(s.port, "127.0.0.1:PORT", Some(TOKEN)), "").await;
    assert_eq!(status, 200, "{answer}");
    assert!(answer.contains(crate::runtime::VERSION), "{answer}");
    assert_eq!(send(s.port, &api(s.port, "localhost:PORT", Some(TOKEN)), "").await.0, 200);

    for (host, token) in [
        ("127.0.0.1:PORT", None),
        ("127.0.0.1:PORT", Some("start-token-not")),
        ("127.0.0.1:PORT", Some("")),
        // A web page that points its own name at 127.0.0.1 (DNS rebinding) sends its own name.
        ("attacker.example:PORT", Some(TOKEN)),
        ("127.0.0.1:1", Some(TOKEN)),
        ("localhost", Some(TOKEN)),
    ] {
        assert_eq!(send(s.port, &api(s.port, host, token), "").await.0, 401, "{host} {token:?}");
    }
    // The terminal and the download only skip the token header, not the address check.
    let shell = format!("GET /api/shell HTTP/1.1\r\nHost: attacker.example:{}", s.port);
    assert_eq!(send(s.port, &shell, "").await.0, 401);
    let link = format!("POST /api/files/link HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Type: application/json", s.port);
    assert_eq!(send(s.port, &link, "{}").await.0, 401);
}

fn shell(port: u16, query: &str, origin: Option<&str>) -> String {
    let origin = origin.map(|o| format!("\r\nOrigin: {}", o.replace("PORT", &port.to_string()))).unwrap_or_default();
    format!(
        "GET /api/shell?context=dev&namespace=shop&name=orders-1{query} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\
         Connection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\n\
         Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ=={origin}"
    )
}

#[tokio::test]
async fn the_terminal_opens_only_with_its_token_from_the_local_ui() {
    let s = serve().await;
    let token = format!("&token={TOKEN}");
    assert_eq!(send(s.port, &shell(s.port, &token, None), "").await.0, 101);
    assert_eq!(send(s.port, &shell(s.port, &token, Some("http://127.0.0.1:PORT")), "").await.0, 101);
    assert_eq!(send(s.port, &shell(s.port, &token, Some("http://localhost:PORT")), "").await.0, 101);

    for (query, origin) in [
        ("", None),
        ("&token=start-token-not", None),
        (token.as_str(), Some("http://attacker.example")),
        (token.as_str(), Some("https://127.0.0.1:PORT")),
        (token.as_str(), Some("http://127.0.0.1:1")),
    ] {
        assert_eq!(send(s.port, &shell(s.port, query, origin), "").await.0, 401, "{query} {origin:?}");
    }
    assert_eq!(send(s.port, &shell(s.port, &format!("{token}&container=a;b"), None), "").await.0, 400);

    s.app.settings.update(|st| st.prefs.protected_contexts.push("dev".into())).unwrap();
    assert_eq!(send(s.port, &shell(s.port, &token, None), "").await.0, 403);
}

#[tokio::test]
async fn a_download_ticket_works_once_and_without_the_token_header() {
    let s = serve().await;
    let get = |ticket: &str| format!("GET /api/files/download?ticket={ticket} HTTP/1.1\r\nHost: 127.0.0.1:{}", s.port);
    assert_eq!(send(s.port, &get("unknown"), "").await.0, 410);

    let target = PodContainer::new("dev", "shop", "orders-1", Some("app")).unwrap();
    let ticket = s.app.downloads.issue(Download { target, path: "/app/app.log".into(), dir: false });
    let (first, answer) = send(s.port, &get(&ticket), "").await;
    assert!(first != 410 && first != 401, "{answer}");
    assert_eq!(send(s.port, &get(&ticket), "").await.0, 410);
}

#[tokio::test]
async fn only_web_addresses_are_opened() {
    assert!(openable("http://localhost:8080/") && openable("https://example.org/a?b"));
    for url in ["", "file:///etc/passwd", "javascript:alert(1)", "ftp://example.org", "httpx://a", "/usr/bin/xterm"] {
        assert!(!openable(url), "{url}");
    }
    // An address that is refused before anything is started.
    let s = serve().await;
    let open =
        format!("POST /api/open HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nx-ocdeck-token: {TOKEN}\r\nContent-Type: application/json", s.port);
    assert_eq!(send(s.port, &open, r#"{"url":""}"#).await.0, 400);
}

#[tokio::test]
async fn the_ui_comes_with_its_security_headers() {
    let s = serve().await;
    for path in ["/", "/profiles/some-view"] {
        let (status, answer) = send(s.port, &format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{}", s.port), "").await;
        let lower = answer.to_ascii_lowercase();
        assert_eq!(status, 200, "{path}");
        assert!(lower.contains("content-type: text/html"), "{answer}");
        assert!(lower.contains("content-security-policy: default-src 'self'") && lower.contains("frame-ancestors 'none'"), "{answer}");
        assert!(lower.contains("<!doctype html"), "{path}");
    }
    let (status, answer) = send(s.port, &format!("GET /favicon.svg HTTP/1.1\r\nHost: 127.0.0.1:{}", s.port), "").await;
    assert_eq!(status, 200);
    assert!(answer.to_ascii_lowercase().contains("content-type: image/svg+xml"), "{answer}");
}
