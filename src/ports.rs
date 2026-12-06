//! Lokale Ports: einen freien finden und sagen, wer einen belegten hält.

use std::{net::TcpListener, process::Stdio, time::Duration};

use tokio::process::Command;

use crate::Error;

/// Ein lokaler Port, den gerade niemand hält, für einen Forward, den nur ocdeck selbst anspricht
/// (zum Debug-Agenten, zum Weiterleiter beim Umleiten).
pub fn free() -> Result<u16, Error> {
    TcpListener::bind(("127.0.0.1", 0)).and_then(|l| l.local_addr()).map(|a| a.port()).map_err(|e| Error::io(format!("Kein freier lokaler Port: {e}")))
}

/// Prüft, ob der lokale Port frei ist. Liefert sonst eine Beschreibung, wer ihn hält.
pub async fn in_use(port: u16) -> Option<String> {
    match TcpListener::bind(("127.0.0.1", port)) {
        Ok(_) => None,
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => Some(match owner(port).await {
            Some(owner) => format!("Port {port} ist belegt von {owner}"),
            None => format!("Port {port} ist belegt"),
        }),
        Err(e) => Some(format!("Port {port} lässt sich nicht öffnen: {e}")),
    }
}

/// Fragt `lsof`, welcher Prozess auf dem Port lauscht. Geht auf macOS und Linux.
#[cfg(not(windows))]
async fn owner(port: u16) -> Option<String> {
    let output = quick_output(Command::new("lsof").args(["-nP", &format!("-iTCP:{port}"), "-sTCP:LISTEN", "-Fpc"])).await?;
    parse_lsof(&output)
}

/// Windows: `netstat` nennt die Prozessnummer, `tasklist` den Namen dazu.
#[cfg(windows)]
async fn owner(port: u16) -> Option<String> {
    let pid = parse_netstat(&quick_output(Command::new("netstat").args(["-a", "-n", "-o"])).await?, port)?;
    let names = quick_output(Command::new("tasklist").args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])).await;
    Some(match names.as_deref().and_then(parse_tasklist) {
        Some(name) => format!("{name} (PID {pid})"),
        None => format!("PID {pid}"),
    })
}

/// Standardausgabe eines kurzen Hilfsprogramms; `None`, wenn es fehlt oder nicht binnen 2 Sekunden fertig ist.
async fn quick_output(cmd: &mut Command) -> Option<String> {
    cmd.stdin(Stdio::null()).stderr(Stdio::null()).kill_on_drop(true);
    #[cfg(windows)]
    crate::oc::hide_window(cmd);
    let output = tokio::time::timeout(Duration::from_secs(2), cmd.output()).await.ok()?.ok()?;
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Sucht in der Ausgabe von `netstat -ano` den Prozess, der auf dem Port lauscht.
/// Der Zustand („LISTENING“, auf Deutsch „ABHÖREN“) hängt von der Sprache ab; ein lauschender
/// Socket hat aber immer die Gegenstelle 0.0.0.0:0 bzw. [::]:0.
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

/// Der Programmname aus `tasklist /FO CSV /NH`: das erste Feld der ersten Zeile.
#[cfg(any(windows, test))]
fn parse_tasklist(text: &str) -> Option<String> {
    let name = text.lines().next()?.strip_prefix('"')?.split('"').next()?;
    (!name.is_empty()).then(|| name.to_string())
}

#[cfg(not(windows))]
fn parse_lsof(text: &str) -> Option<String> {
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
        // Nur eine ausgehende Verbindung von diesem Port aus, kein Lauscher.
        assert_eq!(parse_netstat(netstat, 54321), None);
        assert_eq!(parse_netstat(netstat, 35), None);
        assert_eq!(parse_tasklist("\"postgres.exe\",\"4312\",\"Console\",\"1\",\"12.345 K\"\r\n").as_deref(), Some("postgres.exe"));
        assert_eq!(parse_tasklist("INFORMATION: Es werden keine Aufgaben mit den angegebenen Kriterien ausgeführt.\r\n"), None);
    }

    #[tokio::test]
    async fn a_port_held_by_someone_else_is_reported() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let detail = in_use(port).await.expect("Port ist belegt");
        assert!(detail.contains(&port.to_string()), "{detail}");
        drop(listener);
        // Ein freier Port gilt als frei. Andere Tests öffnen nebenher Ports und können den eben
        // freigegebenen erwischen; deshalb ein paar Versuche mit neuen Ports.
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
