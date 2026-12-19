//! Live logs. One `oc logs --follow` per pod, merged into one stream.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use serde::Serialize;
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    sync::mpsc,
};

use crate::{
    kube::PodContainer,
    oc::{tidy_stderr, Oc},
    Error,
};

/// More log streams at once are not worth it and only cost processes.
pub const MAX_PODS: usize = 12;
/// While a pod's container is still starting, check this often until it runs …
const START_POLL: Duration = Duration::from_secs(2);
/// … for at most this long.
const START_WAIT: Duration = Duration::from_secs(600);
/// How the message instead of the logs starts when the cluster already cleaned up a run.
const GONE: &str = "unable to retrieve container logs";

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct LogLine {
    pub pod: String,
    pub container: String,
    /// The cluster's timestamp (RFC 3339), if there is one.
    pub time: Option<String>,
    pub text: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LogMessage {
    Line(LogLine),
    /// A pod's stream ended (pod gone or error).
    End {
        pod: String,
        error: Option<String>,
    },
}

/// Splits a line of `oc logs --prefix --timestamps`:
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

/// How far back a log stream reaches.
#[derive(Clone, Copy, Debug)]
pub enum Window {
    /// The last N lines per pod.
    Tail(u32),
    /// Everything from the last N seconds, to pick up again without a gap.
    Since(u32),
}

/// `oc logs` over all containers of the pod. So `pod` names no container, because `oc` doesn't
/// take `--container` together with `--all-containers`.
fn log_args(pod: &PodContainer, window: Window, extra: &[&str]) -> Vec<String> {
    debug_assert!(pod.container().is_none());
    let window = match window {
        Window::Tail(n) => format!("--tail={n}"),
        Window::Since(secs) => format!("--since={secs}s"),
    };
    pod.logs(&[&["--timestamps", "--prefix", "--all-containers", &window], extra].concat())
}

/// Starts following. The stream ends as soon as the receiver is dropped, and the `oc` processes
/// are ended then. If a container is still starting, following waits for it, so a new pod shows
/// from its first line.
pub fn follow(oc: Arc<Oc>, pods: Vec<PodContainer>, window: Window) -> mpsc::Receiver<LogMessage> {
    let (tx, rx) = mpsc::channel(1024);
    for target in pods.into_iter().take(MAX_PODS) {
        let (oc, tx) = (oc.clone(), tx.clone());
        let args = log_args(&target, window, &["--follow"]);
        let pod = target.pod().to_string();
        tokio::spawn(async move {
            let waiting_since = Instant::now();
            loop {
                let (error, got_lines) = follow_once(&oc, &args, &pod, &tx).await;
                let starting = !got_lines && error.as_deref().is_some_and(is_still_starting);
                if starting && waiting_since.elapsed() < START_WAIT {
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

/// One `oc logs --follow`, until it ends or nobody listens any more. Returns the error and whether
/// lines came.
async fn follow_once(oc: &Oc, args: &[String], pod: &str, tx: &mpsc::Sender<LogMessage>) -> (Option<String>, bool) {
    let (mut child, mut entry) = match oc.start(args, |_| {}) {
        Ok(started) => started,
        Err(e) => return (Some(e.message), false),
    };
    let mut out = BufReader::new(child.stdout.take().expect("stdout is piped")).lines();
    let mut err = BufReader::new(child.stderr.take().expect("stderr is piped")).lines();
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
    // stderr can still have lines when stdout is already closed.
    while err_open {
        match tokio::time::timeout(Duration::from_millis(300), err.next_line()).await {
            Ok(Ok(Some(l))) if !l.trim().is_empty() => error = Some(tidy_stderr(&l)),
            Ok(Ok(Some(_))) => {}
            _ => err_open = false,
        }
    }
    entry.finish(None, error.clone());
    (error, got_lines)
}

/// Does `oc logs` report that the container isn't running yet, like “is waiting to start: ContainerCreating”?
fn is_still_starting(error: &str) -> bool {
    error.contains("is waiting to start") || error.contains("ContainerCreating") || error.contains("PodInitializing")
}

/// Logs of a pod's previous container, that is the run before the last restart.
pub async fn previous(oc: &Oc, pod: &PodContainer, tail: u32) -> Result<Vec<LogLine>, Error> {
    let read = |text: String| text.lines().filter(|l| !l.is_empty()).map(|l| parse_line(l, pod.pod())).collect::<Vec<_>>();
    let lines = read(oc.run(&log_args(pod, Window::Tail(tail), &["--previous"])).await?);
    if !previous_is_gone(&lines) {
        return Ok(lines);
    }
    // If the container waits for its restart, its last run is the current one. `--previous` then
    // means the run before that, which the cluster often cleaned up already.
    Ok(read(oc.run(&log_args(pod, Window::Tail(tail), &[])).await?))
}

/// The last lines of a container, without timestamps. `previous` means the run before the last restart.
pub async fn tail(oc: &Oc, target: &PodContainer, previous: bool, lines: u32) -> Result<Vec<String>, Error> {
    let lines = format!("--tail={lines}");
    let mut flags = vec![lines.as_str()];
    if previous {
        flags.push("--previous");
    }
    let text = oc.run(&target.logs(&flags)).await?;
    Ok(text.lines().filter(|l| !l.starts_with(GONE)).map(str::to_string).collect())
}

/// Did only the message that the previous container is gone come instead of logs?
fn previous_is_gone(lines: &[LogLine]) -> bool {
    !lines.is_empty() && lines.iter().all(|l| l.text.starts_with(GONE))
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
        let l = parse_line(
            "[pod/ledger-service-7db947f5b4-qqx4t/app] 2026-11-13T11:40:57.392192312Z 2026/11/13 [INFO] server is listening",
            "x",
        );
        assert_eq!(l.pod, "ledger-service-7db947f5b4-qqx4t");
        assert_eq!(l.container, "app");
        assert_eq!(l.time.as_deref(), Some("2026-11-13T11:40:57.392192312Z"));
        assert_eq!(l.text, "2026/11/13 [INFO] server is listening");
    }

    #[test]
    fn a_previous_run_that_is_gone_is_recognised() {
        let gone = parse_line("unable to retrieve container logs for containerd://88ff08310a9d", "worker-1");
        assert!(previous_is_gone(std::slice::from_ref(&gone)));
        let real = parse_line("[pod/worker-1/worker] 2026-12-01T21:39:33.1Z SMTP_HOST is not set", "worker-1");
        assert!(!previous_is_gone(&[gone, real]));
        assert!(!previous_is_gone(&[]));
    }

    #[test]
    fn odd_lines_are_kept_as_text() {
        let plain = parse_line("nothing else", "pod-1");
        assert_eq!((plain.pod.as_str(), plain.container.as_str(), plain.time, plain.text.as_str()), ("pod-1", "", None, "nothing else"));
        let empty = parse_line("[pod/a/b] 2026-11-13T11:40:57.392192312Z", "x");
        assert_eq!((empty.time.as_deref(), empty.text.as_str()), (Some("2026-11-13T11:40:57.392192312Z"), ""));
        let no_time = parse_line("[pod/a/b] only text here", "x");
        assert_eq!((no_time.time, no_time.text.as_str()), (None, "only text here"));
    }
}

#[cfg(test)]
mod proptests {
    use proptest::prelude::*;

    use super::*;

    proptest! {
        #[test]
        fn any_line_can_be_read(raw in any::<String>()) {
            let _ = parse_line(&raw, "pod");
        }

        /// A line of `oc logs --prefix --timestamps` splits into pod, container, time and text.
        #[test]
        fn prefixed_lines_split_into_their_parts(pod in "[a-z0-9-]{1,20}", container in "[a-z0-9-]{1,20}", text in "[^\n]{0,40}") {
            let time = "2026-11-13T11:40:57.392192312Z";
            let line = parse_line(&format!("[pod/{pod}/{container}] {time} {text}"), "other");
            prop_assert_eq!((line.pod, line.container, line.time.as_deref(), line.text), (pod, container, Some(time), text));
        }
    }
}
