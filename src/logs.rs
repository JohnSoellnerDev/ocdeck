//! Live-Logs: je Pod ein `oc logs --follow`, zusammengeführt zu einem Strom.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use serde::Serialize;
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    sync::mpsc,
};

use crate::oc::{tidy_stderr, Oc, OcError};

/// Mehr gleichzeitige Log-Ströme lohnen nicht und kosten nur Prozesse.
pub const MAX_PODS: usize = 12;
/// Startet der Container eines Pods noch, wird so oft nachgesehen, bis er läuft …
const START_POLL: Duration = Duration::from_secs(2);
/// … höchstens so lange.
const START_WAIT: Duration = Duration::from_secs(600);

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct LogLine {
    pub pod: String,
    pub container: String,
    /// Zeitstempel des Clusters (RFC 3339), falls vorhanden.
    pub time: Option<String>,
    pub text: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LogMessage {
    Line(LogLine),
    /// Der Strom eines Pods ist zu Ende (Pod weg oder Fehler).
    End { pod: String, error: Option<String> },
}

/// Zerlegt eine Zeile von `oc logs --prefix --timestamps`:
/// `[pod/NAME/CONTAINER] 2026-11-13T11:40:57.392192312Z Text`.
pub fn parse_line(raw: &str, fallback_pod: &str) -> LogLine {
    let (pod, container, rest) = raw
        .strip_prefix("[pod/")
        .and_then(|r| r.split_once("] "))
        .and_then(|(head, rest)| head.split_once('/').map(|(pod, container)| (pod, container, rest)))
        .unwrap_or((fallback_pod, "", raw));
    let (time, text) = match rest.split_once(' ') {
        Some((first, text)) if looks_like_time(first) => (Some(first.to_string()), text),
        _ if looks_like_time(rest) => (Some(rest.to_string()), ""),
        _ => (None, rest),
    };
    LogLine { pod: pod.to_string(), container: container.to_string(), time, text: text.to_string() }
}

fn looks_like_time(s: &str) -> bool {
    s.len() >= 20 && s.as_bytes()[4] == b'-' && s.as_bytes()[10] == b'T' && s.starts_with(|c: char| c.is_ascii_digit())
}

/// Wie weit ein Log-Strom zurückreicht.
#[derive(Clone, Copy, Debug)]
pub enum Window {
    /// Die letzten N Zeilen je Pod.
    Tail(u32),
    /// Alles aus den letzten N Sekunden; zum nahtlosen Wiederanknüpfen.
    Since(u32),
}

fn log_args(context: &str, namespace: &str, pod: &str, window: Window, extra: &[&str]) -> Vec<String> {
    let ns = format!("--namespace={namespace}");
    let window = match window {
        Window::Tail(n) => format!("--tail={n}"),
        Window::Since(secs) => format!("--since={secs}s"),
    };
    let target = format!("pod/{pod}");
    let mut args = vec!["logs", &ns, "--timestamps", "--prefix", "--all-containers", &window];
    args.extend_from_slice(extra);
    args.push(&target);
    Oc::full_args(Some(context), &args)
}

/// Startet das Mitlesen. Der Strom endet, sobald der Empfänger fallen gelassen wird;
/// die `oc`-Prozesse werden dann beendet. Startet ein Container erst noch, wartet das Mitlesen auf
/// ihn: So erscheint ein neuer Pod von der ersten Zeile an.
pub fn follow(oc: Arc<Oc>, context: String, namespace: String, pods: Vec<String>, window: Window) -> mpsc::Receiver<LogMessage> {
    let (tx, rx) = mpsc::channel(1024);
    for pod in pods.into_iter().take(MAX_PODS) {
        let (oc, tx) = (oc.clone(), tx.clone());
        let args = log_args(&context, &namespace, &pod, window, &["--follow"]);
        tokio::spawn(async move {
            let waiting_since = Instant::now();
            loop {
                let (error, got_lines) = follow_once(&oc, &args, &pod, &tx).await;
                let starting = !got_lines && error.as_deref().is_some_and(is_still_starting);
                if starting && !tx.is_closed() && waiting_since.elapsed() < START_WAIT {
                    tokio::select! {
                        _ = tokio::time::sleep(START_POLL) => continue,
                        _ = tx.closed() => return,
                    }
                }
                let _ = tx.send(LogMessage::End { pod, error }).await;
                return;
            }
        });
    }
    rx
}

/// Ein `oc logs --follow`, bis es endet oder niemand mehr zuhört. Liefert den Fehler und ob
/// Zeilen kamen.
async fn follow_once(oc: &Oc, args: &[String], pod: &str, tx: &mpsc::Sender<LogMessage>) -> (Option<String>, bool) {
    let log_id = oc.log_start(args);
    let started = Instant::now();
    let mut child = match oc.command(args).spawn() {
        Ok(c) => c,
        Err(e) => {
            oc.log_finish(log_id, None, started.elapsed(), Some(e.to_string()));
            return (Some(e.to_string()), false);
        }
    };
    let mut out = BufReader::new(child.stdout.take().expect("stdout ist umgeleitet")).lines();
    let mut err = BufReader::new(child.stderr.take().expect("stderr ist umgeleitet")).lines();
    let (mut err_open, mut got_lines) = (true, false);
    let mut error: Option<String> = None;
    loop {
        tokio::select! {
            _ = tx.closed() => break,
            line = out.next_line() => match line {
                Ok(Some(l)) => {
                    got_lines = true;
                    if tx.send(LogMessage::Line(parse_line(&l, pod))).await.is_err() {
                        break;
                    }
                }
                _ => break,
            },
            line = err.next_line(), if err_open => match line {
                Ok(Some(l)) if !l.trim().is_empty() => error = Some(tidy_stderr(&l)),
                Ok(Some(_)) => {}
                _ => err_open = false,
            },
        }
    }
    let _ = child.kill().await;
    // stderr kann noch Zeilen haben, wenn stdout schon zu ist.
    while err_open {
        match tokio::time::timeout(Duration::from_millis(300), err.next_line()).await {
            Ok(Ok(Some(l))) if !l.trim().is_empty() => error = Some(tidy_stderr(&l)),
            Ok(Ok(Some(_))) => {}
            _ => err_open = false,
        }
    }
    oc.log_finish(log_id, None, started.elapsed(), error.clone());
    (error, got_lines)
}

/// Meldet `oc logs`, dass der Container noch nicht läuft, etwa „is waiting to start: ContainerCreating“?
fn is_still_starting(error: &str) -> bool {
    error.contains("is waiting to start") || error.contains("ContainerCreating") || error.contains("PodInitializing")
}

/// Logs des vorherigen Containers eines Pods, also des Laufs vor dem letzten Neustart.
pub async fn previous(oc: &Oc, context: &str, namespace: &str, pod: &str, tail: u32) -> Result<Vec<LogLine>, OcError> {
    let args = log_args(context, namespace, pod, Window::Tail(tail), &["--previous"]);
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    // `full_args` hat den Kontext schon eingesetzt.
    let text = oc.run(None, &refs).await?;
    let lines: Vec<LogLine> = text.lines().filter(|l| !l.is_empty()).map(|l| parse_line(l, pod)).collect();
    if !previous_is_gone(&lines) {
        return Ok(lines);
    }
    // Wartet der Container auf seinen Neustart, ist sein letzter Lauf der aktuelle; `--previous`
    // meint dann den Lauf davor, den der Cluster oft schon weggeräumt hat.
    let args = log_args(context, namespace, pod, Window::Tail(tail), &[]);
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let text = oc.run(None, &refs).await?;
    Ok(text.lines().filter(|l| !l.is_empty()).map(|l| parse_line(l, pod)).collect())
}

/// Die letzten Zeilen eines Containers, ohne Zeitstempel. `previous`: der Lauf vor dem letzten Neustart.
pub async fn tail(
    oc: &Oc,
    context: &str,
    namespace: &str,
    pod: &str,
    container: &str,
    previous: bool,
    lines: u32,
) -> Result<Vec<String>, OcError> {
    let (ns, container, lines, target) =
        (format!("--namespace={namespace}"), format!("--container={container}"), format!("--tail={lines}"), format!("pod/{pod}"));
    let mut args = vec!["logs", &ns, &container, &lines];
    if previous {
        args.push("--previous");
    }
    args.push(&target);
    let text = oc.run(Some(context), &args).await?;
    // Hat der Cluster den Lauf schon weggeräumt, kommt statt Zeilen nur diese Meldung.
    Ok(text.lines().filter(|l| !l.starts_with("unable to retrieve container logs")).map(str::to_string).collect())
}

/// Kam statt Logs nur die Meldung, dass es den vorherigen Container nicht mehr gibt?
fn previous_is_gone(lines: &[LogLine]) -> bool {
    !lines.is_empty() && lines.iter().all(|l| l.text.starts_with("unable to retrieve container logs"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_container_that_is_still_starting_is_recognized() {
        assert!(is_still_starting(r#"container "app" in pod "orders-api-1" is waiting to start: ContainerCreating"#));
        assert!(is_still_starting("container \"app\" in pod \"x\" is waiting to start: PodInitializing"));
        assert!(!is_still_starting(r#"pods "x" not found"#));
    }

    #[test]
    fn prefixed_lines_are_split_into_their_parts() {
        let l = parse_line("[pod/ledger-service-7db947f5b4-qqx4t/app] 2026-11-13T11:40:57.392192312Z 2026/11/13 [INFO] server is listening", "x");
        assert_eq!(l.pod, "ledger-service-7db947f5b4-qqx4t");
        assert_eq!(l.container, "app");
        assert_eq!(l.time.as_deref(), Some("2026-11-13T11:40:57.392192312Z"));
        assert_eq!(l.text, "2026/11/13 [INFO] server is listening");
    }

    #[test]
    fn a_previous_run_that_is_gone_is_recognised() {
        let gone = parse_line("unable to retrieve container logs for containerd://88ff08310a9d", "worker-1");
        assert!(previous_is_gone(&[gone.clone()]));
        let real = parse_line("[pod/worker-1/worker] 2026-12-01T21:39:33.1Z SMTP_HOST ist nicht gesetzt", "worker-1");
        assert!(!previous_is_gone(&[gone, real]));
        assert!(!previous_is_gone(&[]));
    }

    #[test]
    fn odd_lines_are_kept_as_text() {
        let plain = parse_line("ohne alles", "pod-1");
        assert_eq!((plain.pod.as_str(), plain.container.as_str(), plain.time, plain.text.as_str()), ("pod-1", "", None, "ohne alles"));
        let empty = parse_line("[pod/a/b] 2026-11-13T11:40:57.392192312Z", "x");
        assert_eq!((empty.time.as_deref(), empty.text.as_str()), (Some("2026-11-13T11:40:57.392192312Z"), ""));
        let no_time = parse_line("[pod/a/b] nur Text hier", "x");
        assert_eq!((no_time.time, no_time.text.as_str()), (None, "nur Text hier"));
    }
}
