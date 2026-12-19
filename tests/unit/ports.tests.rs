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
