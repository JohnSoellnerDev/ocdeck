use super::*;

#[test]
fn paths_are_absolute_and_free_of_control_characters() {
    assert!(valid_path("/"));
    assert!(valid_path("/app/config/application.yaml"));
    assert!(valid_path("/data/with spaces/é.txt"));
    assert!(!valid_path("app"));
    assert!(!valid_path("/a\nb"));
    assert!(!valid_path(""));

    assert!(changeable_path("/app/data/new.txt"));
    assert!(!changeable_path("/"));
    assert!(!changeable_path("/app/"));
    assert!(!changeable_path("/app/../etc"));
    assert!(!changeable_path("/app//x"));
    assert!(!changeable_path("/app/."));
}

#[test]
fn exec_passes_paths_as_arguments() {
    let target = PodContainer::new("dev", "ns", "api-1", Some("app")).unwrap();
    let args = target.exec(&["--stdin"], &sh("cat > \"$1\"", &["/tmp/$(rm -rf /)"]));
    assert_eq!(
        args,
        [
            "--context=dev",
            "exec",
            "--stdin",
            "--namespace=ns",
            "pod/api-1",
            "--container=app",
            "--",
            "sh",
            "-c",
            "cat > \"$1\"",
            "sh",
            "/tmp/$(rm -rf /)"
        ]
    );
}

#[test]
fn listings_are_parsed_sorted_and_links_resolved() {
    let out = "D /app/config\n\
        S a1ff 23 1796158523 root UNKNOWN 0 1000 application.yaml\n\
        S 45ed 4096 1796158523 root UNKNOWN 0 1000 ..2026_12_01\n\
        S a1ff 32 1796158523 root UNKNOWN 0 1000 ..data\n\
        S 81a4 52 1796158536 UNKNOWN UNKNOWN 1000680000 1000 Notes with spaces.md\n\
        S 2190 0 1796158536 root root 0 0 tty\n\
        S a1ff 7 1796158536 root root 0 0 broken\n\
        L f application.yaml\n\
        L d ..data\n\
        L x broken\n\
        D /root\n\
        X denied\n";
    let listings = parse_listing(out);
    assert_eq!(listings.len(), 2);
    let names: Vec<&str> = listings[0].entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, ["..2026_12_01", "..data", "application.yaml", "broken", "Notes with spaces.md", "tty"]);
    let entry = |name: &str| listings[0].entries.iter().find(|e| e.name == name).unwrap();
    assert_eq!((entry("..data").kind, entry("..data").link), (Kind::Dir, true));
    assert_eq!((entry("application.yaml").kind, entry("application.yaml").link), (Kind::File, true));
    assert_eq!(entry("broken").kind, Kind::Broken);
    assert_eq!(entry("tty").kind, Kind::Other);
    let notes = entry("Notes with spaces.md");
    assert_eq!((notes.size, notes.modified, notes.mode.as_deref()), (Some(52), Some(1796158536), Some("rw-r--r--")));
    assert_eq!((notes.user.as_deref(), notes.group.as_deref()), (Some("1000680000"), Some("1000")));
    assert_eq!((entry("tty").user.as_deref(), entry("tty").group.as_deref()), (Some("root"), Some("root")));
    assert_eq!(entry("..2026_12_01").mode.as_deref(), Some("rwxr-sr-x"));
    assert!(listings[1].entries.is_empty());
    assert!(listings[1].error.as_deref().unwrap().contains("may not read"));
}

#[test]
fn listings_work_without_stat() {
    let listings = parse_listing("D /\nF d bin\nF f init\nF l lib\nL d lib\n");
    let kinds: Vec<(&str, Kind, bool)> = listings[0].entries.iter().map(|e| (e.name.as_str(), e.kind, e.link)).collect();
    assert_eq!(kinds, [("bin", Kind::Dir, false), ("lib", Kind::Dir, true), ("init", Kind::File, false)]);
    assert_eq!(listings[0].entries[0].size, None);
}

#[cfg(unix)]
#[test]
#[expect(clippy::disallowed_methods, reason = "the test runs the list script in a real shell")]
fn the_list_script_finds_the_working_directory_after_other_folders_and_keeps_backslashes() {
    use crate::disk::TempDir;
    use std::{fs, path::Path, process::Command};

    let dir = TempDir::new("files-list");
    fs::create_dir(dir.join("sub")).unwrap();
    std::os::unix::fs::symlink("sub", dir.join(r"a\cb")).unwrap();
    // Without `stat` in the PATH, the script reports the entries as `F` lines.
    let out = Command::new("/bin/sh")
        .args(&sh(LIST, &["/", "."])[1..])
        .current_dir(&*dir)
        .env("PATH", "/ocdeck-no-programs")
        .env_remove("PWD")
        .output()
        .unwrap();
    let listings = parse_listing(&String::from_utf8(out.stdout).unwrap());
    assert_eq!(Path::new(&listings[1].path), fs::canonicalize(&*dir).unwrap());
    let kinds: Vec<(&str, Kind, bool)> = listings[1].entries.iter().map(|e| (e.name.as_str(), e.kind, e.link)).collect();
    assert_eq!(kinds, [(r"a\cb", Kind::Dir, true), ("sub", Kind::Dir, false)]);
}

#[test]
fn content_is_text_binary_or_too_large() {
    let text = parse_content("/a", b"11 1796158495 1\nhello\nworld");
    assert_eq!(text.text.as_deref(), Some("hello\nworld"));
    assert_eq!((text.size, text.modified, text.writable, text.binary, text.too_large), (Some(11), Some(1796158495), true, false, false));

    let proc = parse_content("/proc/self/status", b"0 1796158495 0\nName:\thead\n");
    assert_eq!((proc.size, proc.writable), (Some(11), false));

    let binary = parse_content("/b", b"4 1 1\n\x00\x01\x02\x03");
    assert!(binary.binary && binary.text.is_none());

    let large = parse_content("/c", format!("{} 1 1\n", READ_LIMIT + 1).as_bytes());
    assert!(large.too_large && !large.binary && large.text.is_none());

    let mut long = b"0 1 0\n".to_vec();
    long.extend(std::iter::repeat_n(b'x', READ_LIMIT as usize + 1));
    assert!(parse_content("/proc/x", &long).too_large);

    let unknown = parse_content("/d", b"- - 1\nok");
    assert_eq!((unknown.size, unknown.modified, unknown.text.as_deref()), (None, None, Some("ok")));
}

#[test]
fn errors_say_what_went_wrong() {
    let msg = |stderr: &str| explain(stderr, ExitStatus::default());
    assert_eq!(msg("ocdeck:missing\ncommand terminated with exit code 3").kind, ErrorKind::NotFound);
    assert_eq!(msg("ocdeck:changed\n").kind, ErrorKind::Conflict);
    assert_eq!(msg("ocdeck:exists\n").kind, ErrorKind::Conflict);
    let ro = msg("sh: 1: cannot create /app/config/application.yaml: Read-only file system\ncommand terminated with exit code 2");
    assert!(ro.message.contains("read-only"));
    assert_eq!(msg("sh: can't create /app/x: Permission denied").kind, ErrorKind::Forbidden);
    let shell = msg(
        r#"error: Internal error occurred: error executing command in container: failed to exec in container: failed to start exec "7a": OCI runtime exec failed: exec failed: unable to start container process: exec: "sh": executable file not found in $PATH"#,
    );
    assert!(shell.message.contains("no shell"));
    assert!(msg(r#"error: unable to upgrade connection: container not found ("worker")"#).message.contains("not running right now"));
    assert_eq!(msg("error: You must be logged in to the server (Unauthorized)").kind, ErrorKind::Unauthorized);
}

#[test]
fn download_names_and_headers() {
    let target = PodContainer::new("c", "n", "p", None).unwrap();
    let file = Download { target: target.clone(), path: "/app/data/Report café.csv".into(), dir: false };
    assert_eq!(file.file_name(), "Report café.csv");
    assert_eq!(Download { target, path: "/app/config".into(), dir: true }.file_name(), "config.tar");
    assert_eq!(content_disposition("Report café.csv"), "attachment; filename=\"Report caf_.csv\"; filename*=UTF-8''Report%20caf%C3%A9.csv");
    assert_eq!(content_disposition("a\"b"), "attachment; filename=\"a_b\"; filename*=UTF-8''a%22b");
}

#[test]
fn tickets_are_single_use() {
    let tickets = Tickets::default();
    let target = PodContainer::new("c", "n", "p", None).unwrap();
    let ticket = tickets.issue(Download { target, path: "/x".into(), dir: false });
    assert_eq!(tickets.redeem(&ticket).map(|d| d.path), Some("/x".into()));
    assert!(tickets.redeem(&ticket).is_none());
    assert!(tickets.redeem("unknown").is_none());
}
