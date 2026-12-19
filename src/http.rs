//! A small HTTP client for services on 127.0.0.1. These are the running ocdeck (see `runtime`) and,
//! through a forward, the Actuator in a pod (see `actuator`). Both answer in JSON.

use std::time::Duration;

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};

use crate::Error;

/// No response ocdeck expects is larger. The largest is the list of all loggers of an Actuator.
const MAX_RESPONSE: usize = 16 * 1024 * 1024;

/// Sends a request to 127.0.0.1:`port` and returns status and body of the response. All of it
/// takes at most `wait`. If a program listens on the port and doesn't answer, the caller would
/// otherwise hang forever. Without `wait` the request waits until the response is there.
///
/// Uses HTTP/1.0, so the server closes the connection after the response and doesn't answer in
/// pieces (chunked). That keeps this client small.
pub async fn request(
    port: u16,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    json: Option<&str>,
    wait: Option<Duration>,
) -> Result<(u16, String), Error> {
    let exchange = async {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).await.map_err(|e| e.to_string())?;
        let mut request =
            format!("{method} {path} HTTP/1.0\r\nHost: localhost:{port}\r\nAccept: application/json\r\nConnection: close\r\n");
        for (name, value) in headers {
            request.push_str(&format!("{name}: {value}\r\n"));
        }
        if json.is_some() {
            request.push_str("Content-Type: application/json\r\n");
        }
        let body = json.unwrap_or_default();
        request.push_str(&format!("Content-Length: {}\r\n\r\n{body}", body.len()));
        stream.write_all(request.as_bytes()).await.map_err(|e| e.to_string())?;
        let mut raw = Vec::new();
        (&mut stream).take(MAX_RESPONSE as u64 + 1).read_to_end(&mut raw).await.map_err(|e| e.to_string())?;
        if raw.len() > MAX_RESPONSE {
            return Err("The response is too large.".to_string());
        }
        parse_response(&raw)
    };
    let answer = match wait {
        Some(wait) => tokio::time::timeout(wait, exchange).await.unwrap_or_else(|_| Err("No answer in time.".to_string())),
        None => exchange.await,
    };
    answer.map_err(Error::other)
}

pub(crate) fn parse_response(raw: &[u8]) -> Result<(u16, String), String> {
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n").ok_or("Not a complete HTTP response.")?;
    let head = String::from_utf8_lossy(&raw[..split]);
    let status =
        head.lines().next().and_then(|l| l.split_whitespace().nth(1)).and_then(|c| c.parse().ok()).ok_or("Not an HTTP response.")?;
    let chunked = head.lines().any(|l| {
        let l = l.to_ascii_lowercase();
        l.starts_with("transfer-encoding:") && l.contains("chunked")
    });
    let body = &raw[split + 4..];
    let body = if chunked { dechunk(body)? } else { body.to_vec() };
    Ok((status, String::from_utf8_lossy(&body).into_owned()))
}

/// Puts together a body sent in pieces. A server must not answer an HTTP/1.0 request like that,
/// but ocdeck doesn't rely on it.
fn dechunk(mut rest: &[u8]) -> Result<Vec<u8>, String> {
    let broken = || "The response is incomplete.".to_string();
    let mut out = Vec::new();
    loop {
        let end = rest.windows(2).position(|w| w == b"\r\n").ok_or_else(broken)?;
        let size_line = String::from_utf8_lossy(&rest[..end]);
        let size = usize::from_str_radix(size_line.split(';').next().unwrap_or_default().trim(), 16).map_err(|_| broken())?;
        rest = &rest[end + 2..];
        if size == 0 {
            return Ok(out);
        }
        // The size comes from the other side and can be anything. Only a size that fits in `rest`
        // gets as far as the addition.
        out.extend_from_slice(rest.get(..size).ok_or_else(broken)?);
        rest = rest.get(size + 2..).ok_or_else(broken)?;
    }
}

#[cfg(test)]
mod tests {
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
}

#[cfg(test)]
mod proptests {
    use proptest::prelude::*;

    use super::*;

    fn chunked(body: &[u8]) -> Vec<u8> {
        let mut raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n".to_vec();
        raw.extend_from_slice(body);
        raw
    }

    /// A chunk size in hex, also at the edges of what fits in a number, and hex that doesn't fit.
    fn chunk_size() -> impl Strategy<Value = String> {
        prop_oneof![
            (0..64usize).prop_map(|n| format!("{n:x}")),
            ((usize::MAX - 4)..=usize::MAX).prop_map(|n| format!("{n:x}")),
            any::<usize>().prop_map(|n| format!("{n:x}")),
            "[0-9a-fA-F]{1,20}",
        ]
    }

    proptest! {
        /// Anything that listens on the port can answer. Reading the answer never panics.
        #[test]
        fn any_answer_can_be_read(raw in any::<Vec<u8>>(), size in chunk_size(), rest in any::<Vec<u8>>()) {
            let _ = parse_response(&raw);
            let _ = parse_response(&chunked(&[size.as_bytes(), b"\r\n", &rest].concat()));
        }

        /// A body sent in pieces reads back as the whole body.
        #[test]
        fn pieces_join_to_the_body(pieces in prop::collection::vec("[ -~]{1,30}", 0..5)) {
            let mut body = Vec::new();
            for piece in &pieces {
                body.extend_from_slice(format!("{:x}\r\n{piece}\r\n", piece.len()).as_bytes());
            }
            body.extend_from_slice(b"0\r\n\r\n");
            prop_assert_eq!(parse_response(&chunked(&body)), Ok((200, pieces.concat())));
        }
    }
}
