use super::*;

#[test]
fn classifies_common_failures() {
    assert_eq!(classify("error: You must be logged in to the server (Unauthorized)"), ErrorKind::Unauthorized);
    assert_eq!(classify("Error from server (Forbidden): pods is forbidden: User \"x\" cannot list resource"), ErrorKind::Forbidden);
    assert_eq!(classify("error: the server doesn't have a resource type \"projects\""), ErrorKind::UnknownResource);
    assert_eq!(classify("Unable to connect to the server: dial tcp: lookup api.dev.example: no such host"), ErrorKind::Unreachable);
    assert_eq!(classify("Error from server (NotFound): services \"x\" not found"), ErrorKind::NotFound);
    assert_eq!(classify("something else"), ErrorKind::Other);
}

#[test]
fn a_container_without_a_shell_is_recognized() {
    let containerd = r#"error: Internal error occurred: error executing command in container: failed to exec in container: failed to start exec "7a": OCI runtime exec failed: exec failed: unable to start container process: exec: "sh": executable file not found in $PATH: unknown"#;
    let cri_o = "time=\"2026-11-20T09:14:02Z\" level=error msg=\"exec failed: unable to start container process: exec /bin/sh: no such file or directory\"\ncommand terminated with exit code 255";
    let crun = "executable file `sh` not found in $PATH: No such file or directory\ncommand terminated with exit code 255";
    assert!(missing_shell(containerd) && missing_shell(cri_o) && missing_shell(crun));
    // A script that itself can't find something does have a shell.
    assert!(!missing_shell(
        "mkdir: can't create directory '/opt/executor/neu': No such file or directory\ncommand terminated with exit code 1"
    ));
    assert!(!missing_shell("sh: 1: exec: tar: not found"));
}

#[test]
fn noisy_error_output_is_reduced_to_the_message() {
    let forward = r#"E1113 09:12:34.806244  264755 portforward.go:522] "Unhandled Error" err="an error occurred forwarding 18200 -> 8080: connect: connection refused""#;
    assert_eq!(tidy_line(forward), "an error occurred forwarding 18200 -> 8080: connect: connection refused");
    assert_eq!(tidy_line("error: lost connection to pod"), "error: lost connection to pod");
    assert_eq!(tidy_line("Error from server (NotFound): pods \"x\" not found"), "Error from server (NotFound): pods \"x\" not found");

    let login = "E1113 09:17:54.753752  281055 memcache.go:265] \"Unhandled Error\" err=\"couldn't get current server API group list\"\nerror: You must be logged in to the server (Unauthorized)\n";
    assert_eq!(tidy_stderr(login), "error: You must be logged in to the server (Unauthorized)");
    assert_eq!(
        tidy_stderr("Unable to connect to the server: dial tcp: i/o timeout\n"),
        "Unable to connect to the server: dial tcp: i/o timeout"
    );
    assert_eq!(tidy_stderr(""), "");
}

#[test]
fn a_repeated_command_reuses_its_log_entry() {
    let (tx, _) = broadcast::channel(16);
    let oc = Oc::new("oc".into(), tx);
    let pods = Oc::args(None, &["get", "pods"]);
    let mut first = oc.log_start(&pods);
    // While the command runs, a second start is an entry of its own.
    let second = oc.log_start(&pods);
    assert_ne!(second.id, first.id);
    first.finish(Some(0), None);
    oc.log_start(&Oc::args(None, &["get", "services"])).finish(Some(0), None);
    let again = oc.log_start(&pods);
    assert_eq!(again.id, first.id);
    let history = oc.history();
    assert_eq!(history.len(), 3);
    assert_eq!((history[0].id, history[0].runs, history[0].duration_ms), (first.id, 2, None));
}

#[test]
fn a_command_whose_task_was_dropped_counts_as_ended() {
    let (tx, _) = broadcast::channel(16);
    let oc = Oc::new("oc".into(), tx);
    drop(oc.log_start(&Oc::args(None, &["get", "pod", "x", "--watch"])));
    let history = oc.history();
    assert!(history[0].duration_ms.is_some() && history[0].exit_code.is_none() && history[0].error.is_none());
    // A recorded end stays when the entry is dropped afterwards.
    let mut failed = oc.log_start(&Oc::args(None, &["get", "services"]));
    failed.finish(Some(1), Some("forbidden".into()));
    drop(failed);
    let history = oc.history();
    assert_eq!((history[0].exit_code, history[0].error.as_deref()), (Some(1), Some("forbidden")));
}

#[test]
fn commands_that_ran_side_by_side_end_up_in_one_entry() {
    let (tx, _) = broadcast::channel(16);
    let oc = Oc::new("oc".into(), tx);
    let pods = Oc::args(None, &["get", "pods"]);
    let (mut a, mut b) = (oc.log_start(&pods), oc.log_start(&pods));
    a.finish(Some(0), None);
    b.finish(Some(0), None);
    let history = oc.history();
    assert_eq!(history.len(), 1);
    assert_eq!((history[0].id, history[0].runs), (b.id, 2));
    // A twin that is still running stays untouched.
    let (c, mut d) = (oc.log_start(&pods), oc.log_start(&pods));
    assert_eq!(c.id, b.id);
    d.finish(Some(0), None);
    assert_eq!(oc.history().len(), 2);
}

#[tokio::test]
async fn the_fake_answers_and_logs_like_a_real_oc() {
    let (tx, mut rx) = broadcast::channel(16);
    let oc = Oc::fake(tx, |args| match args.last().map(String::as_str) {
        Some("ok") => FakeReply::ok("yes\n"),
        _ => FakeReply::err(1, "Error from server (Forbidden): pods is forbidden"),
    });
    assert_eq!(oc.run(&Oc::args(Some("dev"), &["get", "ok"])).await.unwrap(), "yes\n");
    let started = rx.recv().await.unwrap();
    assert!(matches!(&started, Event::Command(r) if r.command == "oc --context=dev get ok" && r.duration_ms.is_none()));
    let ended = rx.recv().await.unwrap();
    assert!(matches!(&ended, Event::Command(r) if r.exit_code == Some(0) && r.duration_ms.is_some() && r.error.is_none()));

    // An exit code other than 0 goes through `explain` and `classify`, as with a real `oc`.
    let e = oc.run(&Oc::args(None, &["get", "no"])).await.unwrap_err();
    assert_eq!(e.kind, ErrorKind::Forbidden);
    assert_eq!(e.message, "Error from server (Forbidden): pods is forbidden");
    // Without error output, the error names the exit code.
    let quiet = Oc::fake(broadcast::channel(4).0, |_| FakeReply::err(3, ""));
    let e = quiet.run(&Oc::args(None, &["x"])).await.unwrap_err();
    assert!(e.message.starts_with("oc ended with") && e.message.contains('3'), "{}", e.message);
    assert_eq!(quiet.history()[0].exit_code, Some(3));

    let history = oc.history();
    assert_eq!(history.len(), 2);
    assert_eq!((history[0].command.as_str(), history[0].exit_code), ("oc get no", Some(1)));
    assert_eq!(history[0].error.as_deref(), Some("Error from server (Forbidden): pods is forbidden"));
    assert_eq!((history[1].exit_code, history[1].error.as_deref()), (Some(0), None));
}

#[test]
fn the_fake_never_starts_a_process() {
    let oc = Oc::fake(broadcast::channel(4).0, |_| FakeReply::ok(""));
    let e = oc.start(&Oc::args(None, &["port-forward", "pod/x", ":8080"]), |_| {}).err().unwrap();
    assert_eq!(e.kind, ErrorKind::NotInstalled);
    let history = oc.history();
    assert_eq!(
        (history[0].command.as_str(), history[0].error.as_deref()),
        ("oc port-forward pod/x :8080", Some("fake oc starts no processes"))
    );
}

#[test]
fn displays_commands_like_a_shell_line() {
    let (tx, _) = broadcast::channel(4);
    let oc = Oc::new("oc".into(), tx);
    let args = Oc::in_namespace("dev/api:6443/me", "payments-dev", &["get", "pods"], &["-o", "json"]);
    assert_eq!(oc.display(&args), "oc --context=dev/api:6443/me get pods --namespace=payments-dev -o json");
    let odd = Oc::args(None, &["patch", "x", "-p", r#"{"a":"b c"}"#]);
    assert_eq!(oc.display(&odd), r#"oc patch x -p '{"a":"b c"}'"#);
}
