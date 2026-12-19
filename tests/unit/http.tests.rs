use super::*;
use tokio::net::TcpListener;

const WAIT: Option<Duration> = Some(Duration::from_secs(5));

#[test]
fn responses_are_read_with_and_without_chunks() {
    assert_eq!(parse_response(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n").unwrap(), (204, String::new()));
    let chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\n{\"a\"\r\n3\r\n:1}\r\n0\r\n\r\n";
    assert_eq!(parse_response(chunked).unwrap(), (200, "{\"a\":1}".to_string()));
    assert!(parse_response(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nff\r\nshort").is_err());
    assert!(parse_response(b"nonsense").is_err());
}

/// Found by the property test. A size that overflowed when 2 was added made the client panic.
#[test]
fn a_chunk_larger_than_any_memory_is_an_incomplete_response() {
    let raw = format!("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\nabc", usize::MAX);
    assert_eq!(parse_response(raw.as_bytes()), Err("The response is incomplete.".to_string()));
}

#[tokio::test]
async fn a_request_reaches_a_local_server() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut buf = vec![0u8; 4096];
        let n = socket.read(&mut buf).await.unwrap();
        let request = String::from_utf8_lossy(&buf[..n]).to_string();
        socket.write_all(b"HTTP/1.1 204 No Content\r\n\r\n").await.unwrap();
        request
    });
    let headers = [("x-ocdeck-token", "t")];
    let (status, _) =
        request(port, "POST", "/actuator/loggers/com.example", &headers, Some(r#"{"configuredLevel":"DEBUG"}"#), WAIT).await.unwrap();
    assert_eq!(status, 204);
    let request = server.await.unwrap();
    assert!(request.starts_with("POST /actuator/loggers/com.example HTTP/1.0\r\n"));
    assert!(request.contains("x-ocdeck-token: t\r\n") && request.contains("Content-Type: application/json\r\n"));
    assert!(request.ends_with("\r\n\r\n{\"configuredLevel\":\"DEBUG\"}"));
}

#[tokio::test]
async fn a_server_that_stays_silent_is_given_up_on() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    // Accepts the connection and never answers.
    let silent = tokio::spawn(async move {
        let (_socket, _) = listener.accept().await.unwrap();
        std::future::pending::<()>().await;
    });
    let error = request(port, "GET", "/api/session", &[], None, Some(Duration::from_millis(200))).await.unwrap_err();
    assert_eq!(error.message, "No answer in time.");
    silent.abort();
}
