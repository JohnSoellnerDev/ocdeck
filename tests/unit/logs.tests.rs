use super::*;

#[test]
fn a_container_that_is_still_starting_is_recognized() {
    assert!(is_still_starting(r#"container "app" in pod "orders-api-1" is waiting to start: ContainerCreating"#));
    assert!(is_still_starting("container \"app\" in pod \"x\" is waiting to start: PodInitializing"));
    assert!(!is_still_starting(r#"pods "x" not found"#));
}

#[test]
fn prefixed_lines_are_split_into_their_parts() {
    let l =
        parse_line("[pod/ledger-service-7db947f5b4-qqx4t/app] 2026-11-13T11:40:57.392192312Z 2026/11/13 [INFO] server is listening", "x");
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
