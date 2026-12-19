//! Local ports. Finds a free one and tells who holds one that is in use.

use std::{net::TcpListener, process::Stdio, time::Duration};

use tokio::process::Command;

use crate::Error;

/// A local port nobody holds right now, for a forward only ocdeck itself talks to (to the debug
/// agent, or to the relay during a redirect).
pub fn free() -> Result<u16, Error> {
    TcpListener::bind(("127.0.0.1", 0))
        .and_then(|l| l.local_addr())
        .map(|a| a.port())
        .map_err(|e| Error::io(format!("No free local port: {e}")))
}

/// Checks whether the local port is free. Otherwise returns a description of who holds it.
pub async fn in_use(port: u16) -> Option<String> {
    match TcpListener::bind(("127.0.0.1", port)) {
        Ok(_) => None,
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => Some(match owner(port).await {
            Some(owner) => format!("Port {port} is in use by {owner}"),
            None => format!("Port {port} is in use"),
        }),
        Err(e) => Some(format!("Can't open port {port}: {e}")),
    }
}

/// Asks `lsof` which process listens on the port. Works on macOS and Linux.
#[cfg(not(windows))]
#[expect(clippy::disallowed_methods, reason = "lsof only tells which local process holds the port")]
async fn owner(port: u16) -> Option<String> {
    let output = quick_output(Command::new("lsof").args(["-nP", &format!("-iTCP:{port}"), "-sTCP:LISTEN", "-Fpc"])).await?;
    parse_lsof(&output)
}

/// On Windows, `netstat` names the process ID and `tasklist` the name for it.
#[cfg(windows)]
#[expect(clippy::disallowed_methods, reason = "netstat and tasklist only tell which local process holds the port")]
async fn owner(port: u16) -> Option<String> {
    let pid = parse_netstat(&quick_output(Command::new("netstat").args(["-a", "-n", "-o"])).await?, port)?;
    let names = quick_output(Command::new("tasklist").args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])).await;
    Some(match names.as_deref().and_then(parse_tasklist) {
        Some(name) => format!("{name} (PID {pid})"),
        None => format!("PID {pid}"),
    })
}

/// Standard output of a short helper program. `None` if it is missing or not done within 2 seconds.
async fn quick_output(cmd: &mut Command) -> Option<String> {
    cmd.stdin(Stdio::null()).stderr(Stdio::null()).kill_on_drop(true);
    #[cfg(windows)]
    crate::oc::hide_window(cmd);
    let output = tokio::time::timeout(Duration::from_secs(2), cmd.output()).await.ok()?.ok()?;
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Finds the process that listens on the port in the output of `netstat -ano`.
/// The state (“LISTENING”, in German “ABHÖREN”) depends on the language. But a listening socket
/// always has the peer 0.0.0.0:0 or [::]:0.
#[cfg(any(windows, test))]
fn parse_netstat(text: &str, port: u16) -> Option<u32> {
    let suffix = format!(":{port}");
    text.lines().find_map(|line| {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let [proto, local, remote, .., pid] = fields.as_slice() else { return None };
        let listening = proto.eq_ignore_ascii_case("TCP") && local.ends_with(&suffix) && matches!(*remote, "0.0.0.0:0" | "[::]:0");
        listening.then(|| pid.parse().ok()).flatten()
    })
}

/// The program name from `tasklist /FO CSV /NH`, which is the first field of the first line.
#[cfg(any(windows, test))]
fn parse_tasklist(text: &str) -> Option<String> {
    let name = text.lines().next()?.strip_prefix('"')?.split('"').next()?;
    (!name.is_empty()).then(|| name.to_string())
}

#[cfg(not(windows))]
pub(crate) fn parse_lsof(text: &str) -> Option<String> {
    let pid = text.lines().find_map(|l| l.strip_prefix('p'))?;
    match text.lines().find_map(|l| l.strip_prefix('c')) {
        Some(name) => Some(format!("{name} (PID {pid})")),
        None => Some(format!("PID {pid}")),
    }
}

#[cfg(test)]
#[path = "../tests/unit/ports.tests.rs"]
mod tests;
