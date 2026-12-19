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
mod tests {
    use super::*;

    #[cfg(not(windows))]
    #[test]
    fn lsof_output_names_the_process() {
        assert_eq!(parse_lsof("p4312\ncpostgres\nf7\n").as_deref(), Some("postgres (PID 4312)"));
        assert_eq!(parse_lsof("p99\n").as_deref(), Some("PID 99"));
        assert_eq!(parse_lsof(""), None);
    }

    #[test]
    fn netstat_and_tasklist_output_names_the_process() {
        let netstat = "\r\nAktive Verbindungen\r\n\r\n  Proto  Lokale Adresse         Remoteadresse          Status           PID\r\n\
                       \x20 TCP    0.0.0.0:135            0.0.0.0:0              ABHÖREN         1104\r\n\
                       \x20 TCP    127.0.0.1:54321        127.0.0.1:5432         HERGESTELLT     9001\r\n\
                       \x20 TCP    127.0.0.1:5432         0.0.0.0:0              ABHÖREN         4312\r\n\
                       \x20 TCP    [::1]:8080             [::]:0                 LISTENING       77\r\n";
        assert_eq!(parse_netstat(netstat, 5432), Some(4312));
        assert_eq!(parse_netstat(netstat, 8080), Some(77));
        // Only an outgoing connection from this port, no listener.
        assert_eq!(parse_netstat(netstat, 54321), None);
        assert_eq!(parse_netstat(netstat, 35), None);
        assert_eq!(parse_tasklist("\"postgres.exe\",\"4312\",\"Console\",\"1\",\"12.345 K\"\r\n").as_deref(), Some("postgres.exe"));
        assert_eq!(parse_tasklist("INFORMATION: Es werden keine Aufgaben mit den angegebenen Kriterien ausgeführt.\r\n"), None);
    }

    #[tokio::test]
    async fn a_port_held_by_someone_else_is_reported() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let detail = in_use(port).await.expect("port is taken");
        assert!(detail.contains(&port.to_string()), "{detail}");
        drop(listener);
        // A free port counts as free. Other tests open ports at the same time and can grab the one
        // released a moment ago, so try a few new ports.
        let mut free = in_use(port).await.is_none();
        for _ in 0..5 {
            if free {
                break;
            }
            let other = TcpListener::bind(("127.0.0.1", 0)).unwrap().local_addr().unwrap().port();
            free = in_use(other).await.is_none();
        }
        assert!(free);
    }
}
