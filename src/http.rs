//! Ein kleiner HTTP-Client für Dienste auf 127.0.0.1: das laufende ocdeck (siehe `runtime`) und,
//! über einen Forward, den Actuator in einem Pod (siehe `actuator`). Beide antworten in JSON.

use std::time::Duration;

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};

use crate::Error;

/// Größer ist keine Antwort, die ocdeck erwartet; am größten wird die Liste aller Logger eines Actuators.
const MAX_RESPONSE: usize = 16 * 1024 * 1024;

/// Schickt eine Anfrage an 127.0.0.1:`port` und liefert Status und Körper der Antwort. Alles zusammen
/// dauert höchstens `wait`: Lauscht auf dem Port ein Programm, das nicht antwortet, hinge der Aufrufer
/// sonst für immer. Ohne `wait` wartet die Anfrage, bis die Antwort da ist.
///
/// HTTP/1.0, damit der Server die Verbindung nach der Antwort schließt und nicht in Stücken (chunked)
/// antwortet; das hält diesen Client klein.
pub async fn request(port: u16, method: &str, path: &str, headers: &[(&str, &str)], json: Option<&str>, wait: Option<Duration>) -> Result<(u16, String), Error> {
    let exchange = async {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).await.map_err(|e| e.to_string())?;
        let mut request = format!("{method} {path} HTTP/1.0\r\nHost: localhost:{port}\r\nAccept: application/json\r\nConnection: close\r\n");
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
            return Err("Die Antwort ist zu groß.".to_string());
        }
        parse_response(&raw)
    };
    let answer = match wait {
        Some(wait) => tokio::time::timeout(wait, exchange).await.unwrap_or_else(|_| Err("Keine Antwort in der Zeit.".to_string())),
        None => exchange.await,
    };
    answer.map_err(Error::other)
}

fn parse_response(raw: &[u8]) -> Result<(u16, String), String> {
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n").ok_or("Keine vollständige HTTP-Antwort.")?;
    let head = String::from_utf8_lossy(&raw[..split]);
    let status = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|c| c.parse().ok())
        .ok_or("Keine HTTP-Antwort.")?;
    let chunked = head.lines().any(|l| {
        let l = l.to_ascii_lowercase();
        l.starts_with("transfer-encoding:") && l.contains("chunked")
    });
    let body = &raw[split + 4..];
    let body = if chunked { dechunk(body)? } else { body.to_vec() };
    Ok((status, String::from_utf8_lossy(&body).into_owned()))
}

/// Setzt einen in Stücken übertragenen Körper zusammen. Auf eine Anfrage nach HTTP/1.0 darf ein Server
/// so nicht antworten; ocdeck verlässt sich nicht darauf.
fn dechunk(mut rest: &[u8]) -> Result<Vec<u8>, String> {
    let broken = || "Die Antwort ist unvollständig.".to_string();
    let mut out = Vec::new();
    loop {
        let end = rest.windows(2).position(|w| w == b"\r\n").ok_or_else(broken)?;
        let size_line = String::from_utf8_lossy(&rest[..end]);
        let size = usize::from_str_radix(size_line.split(';').next().unwrap_or_default().trim(), 16).map_err(|_| broken())?;
        rest = &rest[end + 2..];
        if size == 0 {
            return Ok(out);
        }
        if rest.len() < size + 2 {
            return Err(broken());
        }
        out.extend_from_slice(&rest[..size]);
        rest = &rest[size + 2..];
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
        assert!(parse_response(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nff\r\nkurz").is_err());
        assert!(parse_response(b"Unsinn").is_err());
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
        let (status, _) = request(port, "POST", "/actuator/loggers/com.example", &headers, Some(r#"{"configuredLevel":"DEBUG"}"#), WAIT).await.unwrap();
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
        // Nimmt die Verbindung an und antwortet nie.
        let silent = tokio::spawn(async move {
            let (_socket, _) = listener.accept().await.unwrap();
            std::future::pending::<()>().await;
        });
        let error = request(port, "GET", "/api/session", &[], None, Some(Duration::from_millis(200))).await.unwrap_err();
        assert_eq!(error.message, "Keine Antwort in der Zeit.");
        silent.abort();
    }
}
