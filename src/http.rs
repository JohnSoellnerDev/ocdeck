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
#[path = "../tests/unit/http.tests.rs"]
mod tests;

#[cfg(test)]
#[path = "../tests/property/http.proptests.rs"]
mod proptests;
