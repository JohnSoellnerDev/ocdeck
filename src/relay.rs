//! Forwards auf Adressen außerhalb, die nur vom Cluster aus erreichbar sind.
//!
//! Der Weg führt über einen Pod. Hat der Pod `socat`, startet ocdeck dort einen Lauscher und
//! leitet mit `oc port-forward` auf ihn weiter: zwei Prozesse für beliebig viele Verbindungen.
//! Fehlt `socat`, lauscht ocdeck selbst auf dem lokalen Port und startet je Verbindung ein
//! `oc exec`, das im Pod mit `bash` oder `nc` zur Adresse verbindet.
//!
//! Adresse und Port sind beim Speichern geprüft (`profiles::valid_host`); nur deshalb dürfen
//! sie hier ohne Anführungszeichen in die Befehle für den Pod.

use std::{process::Stdio, sync::Arc, time::Duration, time::Instant};

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::mpsc,
    task::JoinSet,
};

use crate::oc::{classify, Oc, OcErrorKind};

/// Womit der Pod die Verbindung nach außen aufbaut.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Socat,
    Bash,
    Nc,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Probe {
    pub tool: Tool,
    /// `Err` nennt den Grund, warum die Adresse vom Pod aus nicht erreichbar ist.
    pub reachable: Result<(), String>,
}

/// So lange darf der Verbindungsversuch im Pod dauern.
const CONNECT_SECS: u32 = 5;
/// Zeile, mit der der Lauscher im Pod meldet, dass er bereit ist.
pub const READY: &str = "ocdeck-relay-ready";
/// Hat der Client geschlossen, bekommt die Gegenseite noch so lange Zeit für den Rest ihrer Antwort.
const LINGER: Duration = Duration::from_secs(2);

/// Findet heraus, welches Werkzeug der Pod hat, und versucht damit gleich eine Verbindung.
/// Die Ausgabe wertet `parse_probe` aus. `nc` wird nicht probiert: Seine Varianten verstehen
/// keine gemeinsame Option dafür.
pub fn probe_script(host: &str, port: u16) -> String {
    format!(
        "if command -v socat >/dev/null 2>&1; then echo tool=socat; \
         socat /dev/null TCP:{host}:{port},connect-timeout={t} 2>&1 && echo reach=ok; \
         elif command -v bash >/dev/null 2>&1 && command -v dd >/dev/null 2>&1; then echo tool=bash; \
         w=; command -v timeout >/dev/null 2>&1 && w='timeout {t}'; \
         $w bash -c 'exec 3<>/dev/tcp/{host}/{port}' 2>&1 && echo reach=ok; \
         elif command -v nc >/dev/null 2>&1; then echo tool=nc; \
         else echo tool=none; fi; exit 0",
        t = CONNECT_SECS
    )
}

/// `None`: Im Pod gibt es keines der Werkzeuge.
pub fn parse_probe(output: &str) -> Option<Probe> {
    let mut tool = None;
    let mut ok = false;
    let mut noise = Vec::new();
    for line in output.lines().map(str::trim).filter(|l| !l.is_empty()) {
        match line {
            "tool=socat" => tool = Some(Tool::Socat),
            "tool=bash" => tool = Some(Tool::Bash),
            "tool=nc" => tool = Some(Tool::Nc),
            "tool=none" => return None,
            "reach=ok" => ok = true,
            other => noise.push(other),
        }
    }
    let tool = tool?;
    let reachable = if ok || tool == Tool::Nc { Ok(()) } else { Err(reason(&noise.join("\n"))) };
    Some(Probe { tool, reachable })
}

/// Macht aus der Fehlerausgabe von socat, bash oder nc einen kurzen Grund.
pub fn reason(text: &str) -> String {
    let t = text.to_lowercase();
    let known = if t.contains("refused") {
        "Verbindung abgelehnt"
    } else if ["not resolve", "not known", "name resolution", "bad address", "nodename nor servname"].iter().any(|p| t.contains(p)) {
        "Name nicht auflösbar"
    } else if t.contains("no route") || t.contains("unreachable") {
        "kein Weg dorthin"
    } else if t.trim().is_empty() || t.contains("timed out") || t.contains("timeout") {
        "keine Antwort"
    } else {
        ""
    };
    if !known.is_empty() {
        return known.to_string();
    }
    // Unbekannte Meldung: die letzte Zeile, ohne den Vorspann von socat ("2026/11/17 07:56:45 socat[50] E ").
    let last = text.lines().map(str::trim).filter(|l| !l.is_empty()).next_back().unwrap_or_default();
    match last.split_once("] ") {
        Some((head, rest)) if head.contains("socat[") => rest.trim_start_matches(['E', 'W', ' ']).to_string(),
        _ => last.to_string(),
    }
}

/// Port für den Lauscher im Pod. Zufällig, damit ein liegengebliebener Lauscher den nächsten Start nicht blockiert.
pub fn random_port() -> u16 {
    20000 + (uuid::Uuid::new_v4().as_u128() % 40000) as u16
}

/// Lauscher im Pod, nur auf dessen 127.0.0.1. Er endet, sobald die Eingabe von `oc exec` schließt,
/// also auch dann, wenn ocdeck oder `oc` hart beendet werden. Die Eingabe liegt dafür auf einem
/// eigenen Deskriptor: Hintergrundprozesse einer Shell lesen sonst aus /dev/null.
pub fn listener_script(listen: u16, host: &str, port: u16) -> String {
    format!(
        "socat TCP-LISTEN:{listen},bind=127.0.0.1,reuseaddr,fork TCP:{host}:{port} & p=$!; \
         exec 4<&0; (cat <&4 >/dev/null; kill $p 2>/dev/null) & \
         sleep 0.3 2>/dev/null || sleep 1; kill -0 $p 2>/dev/null && echo {READY}; wait $p"
    )
}

/// Befehl im Pod, der Ein- und Ausgabe von `oc exec` mit der Adresse verbindet.
pub fn stream_command(tool: Tool, host: &str, port: u16) -> Vec<String> {
    match tool {
        Tool::Socat => vec!["socat".into(), "-".into(), format!("TCP:{host}:{port}")],
        Tool::Nc => vec!["nc".into(), host.into(), port.to_string()],
        // `dd` statt `cat`: Das `cat` von busybox hält das Ende der Daten zurück, solange die Verbindung offen ist.
        Tool::Bash => vec![
            "bash".into(),
            "-c".into(),
            format!(
                "exec 3<>/dev/tcp/{host}/{port} || exit 97; exec 4<&0; \
                 dd bs=65536 <&4 >&3 2>/dev/null & w=$!; dd bs=65536 <&3 2>/dev/null; kill $w 2>/dev/null; exit 0"
            ),
        ],
    }
}

/// Was beim Weiterreichen einer Verbindung schiefging.
#[derive(Debug)]
pub struct Problem {
    pub kind: OcErrorKind,
    pub message: String,
}

/// Nimmt Verbindungen auf den lokalen Ports an und reicht jede über ein eigenes `oc exec` in den Pod.
/// Läuft, bis das Annehmen scheitert; wer die Aufgabe fallen lässt, beendet auch alle Verbindungen.
pub async fn serve(listeners: Vec<TcpListener>, oc: Arc<Oc>, args: Vec<String>, problems: mpsc::UnboundedSender<Problem>) -> String {
    let (accepted_tx, mut accepted) = mpsc::unbounded_channel::<std::io::Result<TcpStream>>();
    let mut tasks = JoinSet::new();
    for listener in listeners {
        let tx = accepted_tx.clone();
        tasks.spawn(async move {
            loop {
                let next = listener.accept().await.map(|(socket, _)| socket);
                let failed = next.is_err();
                if tx.send(next).is_err() || failed {
                    return;
                }
            }
        });
    }
    drop(accepted_tx);
    loop {
        tokio::select! {
            next = accepted.recv() => match next {
                Some(Ok(socket)) => {
                    tasks.spawn(pump(oc.clone(), args.clone(), socket, problems.clone()));
                }
                Some(Err(e)) => return format!("Der lokale Port nimmt keine Verbindungen mehr an: {e}"),
                None => return "Der lokale Port wurde geschlossen".to_string(),
            },
            // Fertige Verbindungen abräumen, damit die Liste nicht wächst.
            Some(_) = tasks.join_next() => {}
        }
    }
}

/// Eine Verbindung: lokale Daten in die Eingabe von `oc exec`, dessen Ausgabe zurück.
async fn pump(oc: Arc<Oc>, args: Vec<String>, socket: TcpStream, problems: mpsc::UnboundedSender<Problem>) {
    let log_id = oc.log_start(&args);
    let started = Instant::now();
    let mut cmd = oc.command(&args);
    cmd.stdin(Stdio::piped());
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            let message = format!("`{}` ließ sich nicht starten: {e}", oc.bin());
            oc.log_finish(log_id, None, started.elapsed(), Some(message.clone()));
            let _ = problems.send(Problem { kind: OcErrorKind::NotInstalled, message });
            return;
        }
    };
    let _ = socket.set_nodelay(true);
    let mut to_pod = child.stdin.take().expect("stdin ist umgeleitet");
    let mut from_pod = child.stdout.take().expect("stdout ist umgeleitet");
    let mut stderr = child.stderr.take().expect("stderr ist umgeleitet");
    let (mut from_client, mut to_client) = socket.into_split();

    let up = async move {
        let _ = tokio::io::copy(&mut from_client, &mut to_pod).await;
        // Fallenlassen schließt die Eingabe: Der Pod erfährt so, dass vom Client nichts mehr kommt.
    };
    let down = async move {
        let _ = tokio::io::copy(&mut from_pod, &mut to_client).await;
        let _ = to_client.shutdown().await;
    };
    tokio::pin!(down);
    let ended_by_pod = tokio::select! {
        _ = &mut down => true,
        _ = up => tokio::time::timeout(LINGER, &mut down).await.is_ok(),
    };
    // Hat der Pod die Verbindung beendet, folgt das Ende von `oc` samt Fehlercode gleich nach; so lange warten.
    let ended_alone = ended_by_pod && tokio::time::timeout(Duration::from_secs(2), child.wait()).await.is_ok();
    if !ended_alone {
        let _ = child.start_kill();
    }
    let code = child.wait().await.ok().and_then(|s| s.code());
    let mut text = String::new();
    let _ = tokio::time::timeout(Duration::from_millis(500), (&mut stderr).take(4096).read_to_string(&mut text)).await;
    // `oc` hängt bei jedem Fehler im Pod eine eigene Zeile an; die eigentliche Ursache steht davor.
    let cause: Vec<&str> =
        text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with("command terminated with exit code")).collect();
    let failed = ended_alone && code.is_some_and(|c| c != 0);
    let error = failed.then(|| if cause.is_empty() { "Verbindung kam nicht zustande".to_string() } else { reason(&cause.join("\n")) });
    oc.log_finish(log_id, code, started.elapsed(), error.clone());
    if let Some(message) = error {
        let _ = problems.send(Problem { kind: classify(&text), message });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_probe_tells_tool_and_reachability() {
        assert_eq!(parse_probe("tool=socat\nreach=ok\n"), Some(Probe { tool: Tool::Socat, reachable: Ok(()) }));
        let refused = "tool=bash\nbash: connect: Connection refused\nbash: line 1: /dev/tcp/10.0.0.9/1521: Connection refused\n";
        assert_eq!(parse_probe(refused), Some(Probe { tool: Tool::Bash, reachable: Err("Verbindung abgelehnt".into()) }));
        // Von `timeout` abgebrochen: keine Meldung, also keine Antwort.
        assert_eq!(parse_probe("tool=bash\n").unwrap().reachable, Err("keine Antwort".into()));
        // nc wird nicht probiert und gilt deshalb als brauchbar.
        assert_eq!(parse_probe("tool=nc\n"), Some(Probe { tool: Tool::Nc, reachable: Ok(()) }));
        assert_eq!(parse_probe("tool=none\n"), None);
        assert_eq!(parse_probe(""), None);
    }

    #[test]
    fn error_texts_become_a_short_reason() {
        let timed_out = "2026/11/17 07:56:45 socat[50] W connecting to AF=2 10.96.211.102:7999: Operation timed out\n\
                         2026/11/17 07:56:45 socat[50] E TCP:10.96.211.102:7999: Operation in progress";
        assert_eq!(reason(timed_out), "keine Antwort");
        assert_eq!(reason("2026/11/17 07:56:45 socat[56] E _xioopen_ipapp_prepare(node=\"x.invalid\"): Name does not resolve"), "Name nicht auflösbar");
        assert_eq!(reason("nc: can't connect to remote host (10.0.0.9): Connection refused"), "Verbindung abgelehnt");
        assert_eq!(reason("nc: bad address 'x.invalid'"), "Name nicht auflösbar");
        assert_eq!(reason("bash: connect: No route to host"), "kein Weg dorthin");
        assert_eq!(reason("2026/11/17 07:56:45 socat[9] E something new"), "something new");
        assert_eq!(reason("völlig unbekannt"), "völlig unbekannt");
    }

    #[test]
    fn commands_for_the_pod_carry_address_and_port() {
        let listener = listener_script(34567, "10.20.30.40", 1521);
        assert!(listener.contains("TCP-LISTEN:34567,bind=127.0.0.1,reuseaddr,fork TCP:10.20.30.40:1521"));
        assert!(listener.contains(READY));
        assert_eq!(stream_command(Tool::Nc, "db.partner.example", 5432), vec!["nc", "db.partner.example", "5432"]);
        assert!(stream_command(Tool::Bash, "10.20.30.40", 1521)[2].starts_with("exec 3<>/dev/tcp/10.20.30.40/1521 "));
        assert!(probe_script("10.20.30.40", 1521).contains("TCP:10.20.30.40:1521,connect-timeout=5"));
        for _ in 0..200 {
            assert!((20000..60000).contains(&random_port()));
        }
    }

    // Die beiden folgenden Tests brauchen `cat` und `sh`; die gibt es auf Windows nicht verlässlich.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_connection_is_handed_to_the_command_and_back() {
        // Statt `oc exec` läuft hier `cat`: Was hineingeht, kommt unverändert zurück.
        let (events, _) = tokio::sync::broadcast::channel(16);
        let oc = Arc::new(Oc::new("cat".into(), events));
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (problems, mut seen) = mpsc::unbounded_channel();
        let server = tokio::spawn(serve(vec![listener], oc.clone(), Vec::new(), problems));

        let payload: Vec<u8> = (0..300_000u32).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect();
        let mut client = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        client.write_all(&payload).await.unwrap();
        client.shutdown().await.unwrap();
        let mut back = Vec::new();
        client.read_to_end(&mut back).await.unwrap();
        assert_eq!(back.len(), payload.len());
        assert!(back == payload);
        assert!(seen.try_recv().is_err(), "eine saubere Verbindung meldet kein Problem");
        server.abort();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_command_that_fails_is_reported_with_its_reason() {
        // `sh -c` steht für ein `oc exec`, dessen Befehl im Pod die Adresse nicht erreicht.
        let (events, _) = tokio::sync::broadcast::channel(16);
        let oc = Arc::new(Oc::new("sh".into(), events));
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (problems, mut seen) = mpsc::unbounded_channel();
        let script = "echo \"nc: can't connect to remote host (10.0.0.9): Connection refused\" >&2; \
                      echo 'command terminated with exit code 1' >&2; exit 1";
        let server = tokio::spawn(serve(vec![listener], oc.clone(), vec!["-c".into(), script.into()], problems));

        let mut client = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let mut back = Vec::new();
        client.read_to_end(&mut back).await.unwrap();
        assert!(back.is_empty());
        let problem = tokio::time::timeout(Duration::from_secs(5), seen.recv()).await.unwrap().unwrap();
        assert_eq!(problem.message, "Verbindung abgelehnt");
        server.abort();
    }
}
