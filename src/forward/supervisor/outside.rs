//! Forwards to external addresses that can only be reached from the cluster.
//!
//! The way leads through a pod. If the pod has `socat`, ocdeck starts a listener there and forwards
//! to it with `oc port-forward`. That is two processes for any number of connections. Without
//! `socat`, ocdeck listens on the local port itself and starts one `oc exec` per connection, which
//! connects to the address with `bash` or `nc` in the pod.
//!
//! The address goes into the commands for the pod without quotes. That is why `via_pod` checks it
//! before every attempt (`profiles::valid_host`). A profile file changed by hand gets past the
//! check on save.

use std::{sync::Arc, time::Duration};

use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    net::{TcpListener, TcpStream},
    process::{Child, ChildStderr, ChildStdin, ChildStdout},
    sync::mpsc,
    task::JoinSet,
};

use super::{is_hopeless, Ended, Supervisor};
use crate::{
    kube::PodContainer,
    oc::{classify, explain, explain_or, missing_shell, with_stdin, LogEntry, Oc, Stderr},
    profiles::valid_host,
    Error, ErrorKind,
};

/// Find the tool in the pod and contact the address once. The connection attempt itself has a shorter limit.
const PROBE_TIMEOUT: Duration = Duration::from_secs(12);
/// How long the connection attempt in the pod may take.
const CONNECT_SECS: u32 = 5;
/// How long `socat` in the pod may take until it listens.
const LISTENER_START: Duration = Duration::from_secs(8);
/// Line the listener in the pod prints when it is ready.
const READY: &str = "ocdeck-listening";
/// After the client closed, the other end gets this much time for the rest of its answer.
const LINGER: Duration = Duration::from_secs(2);

impl Supervisor {
    /// Forward to an external address. Checks what the pod reaches it with and picks the way based on that.
    pub(super) async fn via_pod(&mut self, host: &str) -> Ended {
        if !valid_host(host) {
            return Ended::Hopeless(format!("“{host}” is not a valid address"));
        }
        let Some(in_pod) = self.pod.clone() else {
            return Ended::Hopeless(format!("No pod found for {} that the connection can go through", self.spec.target));
        };
        let tool = match self.probe(&in_pod, host).await {
            Ok(tool) => tool,
            Err(ended) => return ended,
        };
        match tool {
            Tool::Socat => {
                let started = self.halt.interruptible(start_listener(&self.shared.oc, &in_pod, host, self.spec.remote_port)).await;
                let mut listener = match started {
                    Ok(Ok(listener)) => listener,
                    Ok(Err(e)) => return e.into(),
                    Err(ended) => return ended,
                };
                let ended = self.port_forward(&in_pod.target(), listener.port, Some(&mut listener)).await;
                listener.stop().await;
                ended
            }
            Tool::Pipe(pipe) => self.stream(&in_pod, pipe, host).await,
        }
    }

    /// Asks the pod what it reaches the address with, and whether the address answers from there.
    async fn probe(&mut self, pod: &PodContainer, host: &str) -> Result<Tool, Ended> {
        let (name, address) = (pod.pod(), format!("{host}:{}", self.spec.remote_port));
        let args = pod.exec(&[], &["sh", "-c", &probe_script(host, self.spec.remote_port)]);
        let mut no_shell = false;
        let ran = self.shared.oc.run_raw(PROBE_TIMEOUT, &args, |stderr, status| {
            no_shell = missing_shell(stderr);
            explain(stderr, status)
        });
        let output = match self.halt.interruptible(ran).await? {
            Ok(output) => String::from_utf8_lossy(&output).into_owned(),
            Err(e) if no_shell && !is_hopeless(e.kind) => {
                return Err(Ended::Hopeless(format!("{name} has no shell, so {address} can't be reached through this pod")));
            }
            Err(e) => return Err(e.into()),
        };
        let Some(probe) = parse_probe(&output) else {
            return Err(Ended::Hopeless(format!("{name} has none of socat, bash and nc, so {address} can't be reached through this pod")));
        };
        match probe.reachable {
            Ok(()) => Ok(probe.tool),
            Err(why) => Err(Ended::Broken(format!("{address} can't be reached from {name} ({why})"))),
        }
    }

    /// Without socat, ocdeck listens itself and hands each connection into the pod through its own `oc exec`.
    async fn stream(&mut self, pod: &PodContainer, pipe: Pipe, host: &str) -> Ended {
        let (local, remote) = (self.spec.local_port, self.spec.remote_port);
        let mut listeners = match TcpListener::bind(("127.0.0.1", local)).await {
            Ok(l) => vec![l],
            Err(e) => return Ended::Broken(format!("Can't open port {local}: {e}")),
        };
        // Like `oc port-forward`, also listen on ::1 where it exists.
        if let Ok(l) = TcpListener::bind(("::1", local)).await {
            listeners.push(l);
        }
        let args = pod.exec(&["-i"], &stream_command(pipe, host, remote));
        let (problems_tx, mut problems) = mpsc::unbounded_channel();
        let serving = serve(listeners, self.shared.oc.clone(), args, problems_tx);
        tokio::pin!(serving);
        self.active(None);
        loop {
            tokio::select! {
                ended = self.halt.interrupted() => return ended,
                message = &mut serving => return Ended::Broken(message),
                Some(problem) = problems.recv() => {
                    // If the pod is gone without the watcher reporting it, pick a pod again.
                    if is_hopeless(problem.kind) || problem.kind == ErrorKind::NotFound {
                        return problem.into();
                    }
                    self.active(Some(format!("{host}:{remote}: {}", problem.message)));
                }
            }
        }
    }
}

/// `socat` in the pod, started through `oc exec`. It only listens on the pod's 127.0.0.1.
pub(super) struct PodListener {
    child: Child,
    /// While the input is open, the listener in the pod runs.
    stdin: Option<ChildStdin>,
    /// Stays open so `oc` doesn't fail on a closed output.
    _out: Lines<BufReader<ChildStdout>>,
    err: Lines<BufReader<ChildStderr>>,
    port: u16,
    /// `host:port` that socat passes on to.
    address: String,
    /// The entry in the command log. It ends with the listener.
    _entry: LogEntry,
}

impl PodListener {
    /// Closes the input, so the listener in the pod ends itself, and cleans up `oc exec`.
    async fn stop(mut self) {
        drop(self.stdin.take());
        if tokio::time::timeout(Duration::from_millis(1500), self.child.wait()).await.is_err() {
            let _ = self.child.kill().await;
        }
    }
}

/// Next problem the listener reports, that is a connection to the address that failed.
/// `None` once it ended. Without a listener nothing ever comes.
pub(super) async fn listener_problem(listener: &mut Option<&mut PodListener>) -> Option<String> {
    let Some(l) = listener else { return std::future::pending().await };
    loop {
        let line = l.err.next_line().await.ok().flatten()?;
        if !line.trim().is_empty() {
            return Some(format!("{}: {}", l.address, reason(&line)));
        }
    }
}

/// Starts `socat` in the pod, passing on to `host:port`, and waits until it listens. If the random
/// port is taken there, the next one is tried.
async fn start_listener(oc: &Oc, pod: &PodContainer, host: &str, port: u16) -> Result<PodListener, Error> {
    for _ in 0..3 {
        let listen = random_port();
        let script = listener_script(listen, host, port);
        let (mut child, mut entry) = oc.start(&pod.exec(&["-i"], &["sh", "-c", &script]), with_stdin)?;
        let stdin = child.stdin.take();
        let mut out = BufReader::new(child.stdout.take().expect("stdout is piped")).lines();
        let stderr = child.stderr.take().expect("stderr is piped");
        let ready = tokio::time::timeout(LISTENER_START, async {
            while let Ok(Some(line)) = out.next_line().await {
                if line.trim() == READY {
                    return true;
                }
            }
            false
        })
        .await
        .unwrap_or(false);
        if ready {
            let (err, address) = (BufReader::new(stderr).lines(), format!("{host}:{port}"));
            return Ok(PodListener { child, stdin, _out: out, err, port: listen, address, _entry: entry });
        }
        // Not started. The reason is in the error output.
        drop(stdin);
        let _ = child.kill().await;
        let text = Stderr::drain(stderr).text().await;
        let cause = explain_or(&text, Error::other("no response"));
        let message = format!("socat would not start in the pod: {cause}");
        entry.finish(None, Some(message.clone()));
        if !text.contains("Address already in use") {
            return Err(Error::new(cause.kind, message));
        }
    }
    Err(Error::other("No port was free for socat in the pod"))
}

/// What the pod builds the connection to the outside with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tool {
    /// One listener in the pod for all connections (`listener_script`).
    Socat,
    /// One `oc exec` per connection (`stream_command`).
    Pipe(Pipe),
}

/// What passes a single connection through in the pod.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pipe {
    Bash,
    Nc,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Probe {
    tool: Tool,
    /// `Err` names the reason why the address can't be reached from the pod.
    reachable: Result<(), String>,
}

/// Finds out which tool the pod has and tries a connection with it right away.
/// `parse_probe` reads the output. `nc` is not tried, because its variants share no option
/// for that.
fn probe_script(host: &str, port: u16) -> String {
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

/// `None` means the pod has none of the tools.
pub(crate) fn parse_probe(output: &str) -> Option<Probe> {
    let mut tool = None;
    let mut ok = false;
    let mut noise = Vec::new();
    for line in output.lines().map(str::trim).filter(|l| !l.is_empty()) {
        match line {
            "tool=socat" => tool = Some(Tool::Socat),
            "tool=bash" => tool = Some(Tool::Pipe(Pipe::Bash)),
            "tool=nc" => tool = Some(Tool::Pipe(Pipe::Nc)),
            "tool=none" => return None,
            "reach=ok" => ok = true,
            other => noise.push(other),
        }
    }
    let tool = tool?;
    let reachable = if ok || tool == Tool::Pipe(Pipe::Nc) { Ok(()) } else { Err(reason(&noise.join("\n"))) };
    Some(Probe { tool, reachable })
}

/// Turns the error output of socat, bash or nc into a short reason.
fn reason(text: &str) -> String {
    let t = text.to_lowercase();
    let known = if t.contains("refused") {
        "connection refused"
    } else if ["not resolve", "not known", "name resolution", "bad address", "nodename nor servname"].iter().any(|p| t.contains(p)) {
        "name can't be resolved"
    } else if t.contains("no route") || t.contains("unreachable") {
        "no route to host"
    } else if t.trim().is_empty() || t.contains("timed out") || t.contains("timeout") {
        "no answer"
    } else {
        ""
    };
    if !known.is_empty() {
        return known.to_string();
    }
    // Unknown message. Take the last line, without socat's prefix ("2026/11/17 07:56:45 socat[50] E ").
    let last = text.lines().map(str::trim).rfind(|l| !l.is_empty()).unwrap_or_default();
    match last.split_once("] ") {
        Some((head, rest)) if head.contains("socat[") => rest.trim_start_matches(['E', 'W', ' ']).to_string(),
        _ => last.to_string(),
    }
}

/// Port for the listener in the pod. Random, so a listener left behind doesn't block the next start.
fn random_port() -> u16 {
    20000 + (uuid::Uuid::new_v4().as_u128() % 40000) as u16
}

/// Listener in the pod, only on its 127.0.0.1. It ends as soon as the input of `oc exec` closes,
/// so also when ocdeck or `oc` are killed. For that the input sits on its own descriptor, because
/// background processes of a shell otherwise read from /dev/null.
fn listener_script(listen: u16, host: &str, port: u16) -> String {
    format!(
        "socat TCP-LISTEN:{listen},bind=127.0.0.1,reuseaddr,fork TCP:{host}:{port} & p=$!; \
         exec 4<&0; (cat <&4 >/dev/null; kill $p 2>/dev/null) & \
         sleep 0.3 2>/dev/null || sleep 1; kill -0 $p 2>/dev/null && echo {READY}; wait $p"
    )
}

/// Command in the pod that connects the input and output of `oc exec` with the address.
fn stream_command(pipe: Pipe, host: &str, port: u16) -> Vec<String> {
    match pipe {
        Pipe::Nc => vec!["nc".into(), host.into(), port.to_string()],
        // `dd` instead of `cat`, because busybox's `cat` holds back the end of the data while the connection is open.
        Pipe::Bash => vec![
            "bash".into(),
            "-c".into(),
            format!(
                "exec 3<>/dev/tcp/{host}/{port} || exit 97; exec 4<&0; \
                 dd bs=65536 <&4 >&3 2>/dev/null & w=$!; dd bs=65536 <&3 2>/dev/null; kill $w 2>/dev/null; exit 0"
            ),
        ],
    }
}

/// Accepts connections on the local ports and hands each into the pod through its own `oc exec`.
/// What goes wrong while passing a connection on comes through `problems`. Runs until accepting
/// fails. Dropping the task also ends all connections.
async fn serve(listeners: Vec<TcpListener>, oc: Arc<Oc>, args: Vec<String>, problems: mpsc::UnboundedSender<Error>) -> String {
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
                Some(Err(e)) => return format!("The local port no longer accepts connections: {e}"),
                None => return "The local port was closed".to_string(),
            },
            // Clean up finished connections so the list doesn't grow.
            Some(_) = tasks.join_next() => {}
        }
    }
}

/// One connection. Local data goes into the input of `oc exec`, its output comes back.
async fn pump(oc: Arc<Oc>, args: Vec<String>, socket: TcpStream, problems: mpsc::UnboundedSender<Error>) {
    let (mut child, mut entry) = match oc.start(&args, with_stdin) {
        Ok(started) => started,
        Err(e) => {
            let _ = problems.send(e);
            return;
        }
    };
    let _ = socket.set_nodelay(true);
    let mut to_pod = child.stdin.take().expect("stdin is piped");
    let mut from_pod = child.stdout.take().expect("stdout is piped");
    let mut stderr = Stderr::drain(child.stderr.take().expect("stderr is piped"));
    let (mut from_client, mut to_client) = socket.into_split();

    let up = async move {
        let _ = tokio::io::copy(&mut from_client, &mut to_pod).await;
        // Dropping it closes the input. That tells the pod nothing more comes from the client.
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
    // If the pod ended the connection, the end of `oc` with its exit code follows right after. Wait that long.
    let ended_alone = ended_by_pod && tokio::time::timeout(Duration::from_secs(2), child.wait()).await.is_ok();
    if !ended_alone {
        let _ = child.start_kill();
    }
    let code = child.wait().await.ok().and_then(|s| s.code());
    let text = stderr.text().await;
    // `oc` adds a line of its own for every error in the pod. The real cause comes before it.
    let cause: Vec<&str> =
        text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with("command terminated with exit code")).collect();
    let failed = ended_alone && code.is_some_and(|c| c != 0);
    let error = failed.then(|| if cause.is_empty() { "The connection failed".to_string() } else { reason(&cause.join("\n")) });
    entry.finish(code, error.clone());
    if let Some(message) = error {
        let _ = problems.send(Error::new(classify(&text), message));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use tokio::io::AsyncReadExt;

    #[test]
    fn the_probe_tells_tool_and_reachability() {
        assert_eq!(parse_probe("tool=socat\nreach=ok\n"), Some(Probe { tool: Tool::Socat, reachable: Ok(()) }));
        let refused = "tool=bash\nbash: connect: Connection refused\nbash: line 1: /dev/tcp/10.0.0.9/1521: Connection refused\n";
        assert_eq!(parse_probe(refused), Some(Probe { tool: Tool::Pipe(Pipe::Bash), reachable: Err("connection refused".into()) }));
        // Cancelled by `timeout`. No message, so no answer.
        assert_eq!(parse_probe("tool=bash\n").unwrap().reachable, Err("no answer".into()));
        // nc is not tried and so counts as usable.
        assert_eq!(parse_probe("tool=nc\n"), Some(Probe { tool: Tool::Pipe(Pipe::Nc), reachable: Ok(()) }));
        assert_eq!(parse_probe("tool=none\n"), None);
        assert_eq!(parse_probe(""), None);
    }

    #[test]
    fn error_texts_become_a_short_reason() {
        let timed_out = "2026/11/17 07:56:45 socat[50] W connecting to AF=2 10.96.211.102:7999: Operation timed out\n\
                         2026/11/17 07:56:45 socat[50] E TCP:10.96.211.102:7999: Operation in progress";
        assert_eq!(reason(timed_out), "no answer");
        assert_eq!(
            reason("2026/11/17 07:56:45 socat[56] E _xioopen_ipapp_prepare(node=\"x.invalid\"): Name does not resolve"),
            "name can't be resolved"
        );
        assert_eq!(reason("nc: can't connect to remote host (10.0.0.9): Connection refused"), "connection refused");
        assert_eq!(reason("nc: bad address 'x.invalid'"), "name can't be resolved");
        assert_eq!(reason("bash: connect: No route to host"), "no route to host");
        assert_eq!(reason("2026/11/17 07:56:45 socat[9] E something new"), "something new");
        assert_eq!(reason("entirely unknown"), "entirely unknown");
    }

    #[test]
    fn commands_for_the_pod_carry_address_and_port() {
        let listener = listener_script(34567, "10.20.30.40", 1521);
        assert!(listener.contains("TCP-LISTEN:34567,bind=127.0.0.1,reuseaddr,fork TCP:10.20.30.40:1521"));
        assert!(listener.contains(READY));
        assert_eq!(stream_command(Pipe::Nc, "db.partner.example", 5432), vec!["nc", "db.partner.example", "5432"]);
        assert!(stream_command(Pipe::Bash, "10.20.30.40", 1521)[2].starts_with("exec 3<>/dev/tcp/10.20.30.40/1521 "));
        assert!(probe_script("10.20.30.40", 1521).contains("TCP:10.20.30.40:1521,connect-timeout=5"));
        for _ in 0..200 {
            assert!((20000..60000).contains(&random_port()));
        }
    }

    // The two tests below need `cat` and `sh`. Windows doesn't reliably have them.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_connection_is_handed_to_the_command_and_back() {
        // `cat` runs here instead of `oc exec`. What goes in comes back unchanged.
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
        assert!(seen.try_recv().is_err(), "a clean connection reports no problem");
        server.abort();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_command_that_fails_is_reported_with_its_reason() {
        // `sh -c` stands for an `oc exec` whose command in the pod doesn't reach the address.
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
        assert_eq!(problem.message, "connection refused");
        server.abort();
    }
}
