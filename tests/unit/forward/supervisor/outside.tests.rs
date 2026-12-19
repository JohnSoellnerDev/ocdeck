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
