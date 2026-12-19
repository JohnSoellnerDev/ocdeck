use std::collections::{BTreeMap, HashMap};

use serde_json::{json, Value};

use super::*;
use crate::{
    disk::TempDir,
    local::tests::{b64, fixture, plan_of, run, skipped, value, FILES},
};

/// Copies under `dir` of the files `copied`, mounted in the folders `mounts`.
fn copies(dir: &str, mounts: &[&str], copied: &[&str]) -> Copies {
    let files: Vec<LocalFile> = copied.iter().map(|p| LocalFile { pod_path: p.to_string(), secret: false, content: Vec::new() }).collect();
    Copies::new(dir, mounts.iter().map(|m| Mount { path: m.to_string(), dir: true }).collect(), &files)
}

#[test]
fn files_from_the_pod_get_local_paths() {
    let p = run(&fixture(), &BTreeMap::new());
    let paths: Vec<&str> = p.files.iter().map(|f| f.pod_path.as_str()).collect();
    assert_eq!(paths, vec!["/config/application.yml", "/config/extra.properties", "/etc/certs/truststore.jks", "/app/extra.properties"]);
    assert!(p.files.iter().find(|f| f.pod_path.ends_with("truststore.jks")).unwrap().secret);
    assert_eq!(value(&p, "TRUSTSTORE"), format!("{FILES}/etc/certs/truststore.jks"));
    let yml = p.files.iter().find(|f| f.pod_path == "/config/application.yml").unwrap();
    assert!(String::from_utf8_lossy(&yml.content).contains(&format!("store: {FILES}/etc/certs/truststore.jks")));
    // Nothing points to /config. Spring should still load the application.yml from it.
    assert_eq!(value(&p, "SPRING_CONFIG_ADDITIONAL_LOCATION"), format!("optional:file:{FILES}/config/"));
}

#[test]
fn paths_are_replaced_only_as_whole_paths() {
    let mut c = copies("/l", &["/config"], &["/config/a.yml"]);
    assert_eq!(c.rewrite("file:/config/a.yml,/config").0, "file:/l/config/a.yml,/l/config");
    assert_eq!(c.rewrite("http://host/config/x /deployments/config /configs").0, "http://host/config/x /deployments/config /configs");
    assert!(c.referenced.contains("/config"));
}

#[test]
fn paths_to_files_ocdeck_does_not_have_are_left_out() {
    // A secret the user may not read, a file missing from the secret, a relative path.
    let workload = json!({
        "metadata": {"name": "shop"},
        "spec": {"template": {"spec": {
            "containers": [{
                "name": "app",
                "command": ["java", "-Duser.dir=/deployments", "-Dkeystore=/etc/tls/keystore.p12", "-Dtrust=/etc/certs/trust.jks", "-jar", "app.jar"],
                "args": ["--server.ssl.key-store=file:/etc/tls/keystore.p12", "--server.ssl.trust-store=file:/etc/certs/trust.jks"],
                "env": [
                    {"name": "SERVER_SSL_KEY_STORE", "value": "file:/etc/tls/keystore.p12"},
                    {"name": "TRUST_MISSING", "value": "/etc/certs/missing.jks"},
                    {"name": "TRUST", "value": "/etc/certs/trust.jks"},
                    {"name": "CERT_DIR", "value": "/etc/certs/"},
                    {"name": "SSL_RELATIVE", "value": "file:ssl/certificate.p12"},
                    {"name": "SPRING_APPLICATION_JSON", "value": "{\"a.store\":\"/etc/tls/keystore.p12\",\"b.store\":\"/etc/certs/trust.jks\",\"n\":3}"}
                ],
                "volumeMounts": [{"name": "tls", "mountPath": "/etc/tls"}, {"name": "certs", "mountPath": "/etc/certs"}]
            }],
            "volumes": [
                {"name": "tls", "secret": {"secretName": "tls-unreadable"}},
                {"name": "certs", "secret": {"secretName": "certs"}}
            ]
        }}}
    });
    let secrets = HashMap::from([("certs".to_string(), json!({"data": {"trust.jks": b64("TRUST")}}))]);
    let p = plan_of(&workload, &secrets);
    let names: Vec<&str> = p.vars.iter().map(|v| v.name.as_str()).collect();
    assert!(!names.contains(&"SERVER_SSL_KEY_STORE") && !names.contains(&"TRUST_MISSING"), "{names:?}");
    let missing = Some("file /etc/tls/keystore.p12 is missing on this machine");
    assert_eq!(skipped(&p, "SERVER_SSL_KEY_STORE"), missing, "{:?}", p.skipped);
    assert_eq!(skipped(&p, "-Dkeystore"), missing);
    assert_eq!(skipped(&p, "server.ssl.key-store"), missing);
    assert_eq!(skipped(&p, "a.store"), missing);
    assert!(
        p.notes.iter().any(|n| n.about == "/etc/tls" && n.text == "Secret tls-unreadable is missing or can't be read"),
        "{:?}",
        p.notes
    );
    assert_eq!(value(&p, "TRUST"), "/l/files/etc/certs/trust.jks");
    assert_eq!(value(&p, "CERT_DIR"), "/l/files/etc/certs/");
    assert_eq!(value(&p, "SSL_RELATIVE"), "file:ssl/certificate.p12", "relative paths stay as they are");
    assert_eq!(value(&p, "JAVA_TOOL_OPTIONS"), "-Dtrust=/l/files/etc/certs/trust.jks");
    assert_eq!(skipped(&p, "-Duser.dir"), Some("only applies in the pod"));
    let json: Value = serde_json::from_str(value(&p, "SPRING_APPLICATION_JSON")).unwrap();
    assert_eq!(
        json,
        json!({"b.store": "/l/files/etc/certs/trust.jks", "n": 3, "server.ssl.trust-store": "file:/l/files/etc/certs/trust.jks"})
    );
}

#[test]
fn classpath_resources_are_not_paths() {
    let mut c = copies("/l", &["/ssl"], &["/ssl/a", "/ssl/b", "/ssl/c"]);
    assert_eq!(c.rewrite("classpath:/ssl/certificate.p12").0, "classpath:/ssl/certificate.p12");
    assert_eq!(c.rewrite("classpath*:/ssl/a").0, "classpath*:/ssl/a");
    assert_eq!(c.rewrite("http://host:80/ssl/a").0, "http://host:80/ssl/a");
    assert!(c.referenced.is_empty());
    assert_eq!(c.rewrite("file:/ssl/a").0, "file:/l/ssl/a");
    assert_eq!(c.rewrite("optional:file:/ssl/").0, "optional:file:/l/ssl/");
    assert_eq!(c.rewrite("FILE:/ssl/a").0, "FILE:/l/ssl/a");
    assert_eq!(c.rewrite("file:///ssl/a").0, "file:///l/ssl/a");
    assert_eq!(c.rewrite("optional:configtree:/ssl/").0, "optional:configtree:/l/ssl/");
    assert_eq!(c.rewrite("-Dx=/ssl/a,/ssl/b \"/ssl/c\"").0, "-Dx=/l/ssl/a,/l/ssl/b \"/l/ssl/c\"");
}

#[test]
fn config_lines_pointing_to_missing_files_are_commented_out() {
    let yml = "server:\n  ssl:\n    key-store: file:/etc/tls/keystore.p12\n    key-store-type: PKCS12\n# file:/etc/tls/old\n";
    assert_eq!(
        comment_out(yml, &["/etc/tls/keystore.p12".to_string(), "/etc/tls/old".to_string()]),
        "server:\n  ssl:\n    # ocdeck: file missing on this machine: key-store: file:/etc/tls/keystore.p12\n    key-store-type: PKCS12\n# file:/etc/tls/old\n"
    );
    assert_eq!(comment_out("a=/x\r\nb=2", &["/x".to_string()]), "# ocdeck: file missing on this machine: a=/x\r\nb=2");
}

#[test]
fn replaced_paths_are_not_replaced_again() {
    let mut c = copies("/home/me/files", &["/config", "/home"], &["/config/a", "/home/x"]);
    assert_eq!(c.rewrite("/config/a /home/x").0, "/home/me/files/config/a /home/me/files/home/x");
}

#[test]
fn paths_that_could_leave_the_folder_are_skipped() {
    assert!(safe_path("/config/application.yml"));
    for bad in ["/config/../x", "/config/..\\..\\x.bat", "C:\\x", "/a//b", "relative", "/", "/a/./b", "/c:/x"] {
        assert!(!safe_path(bad), "{bad}");
    }
    let dir = TempDir::new("files");
    let files = vec![
        LocalFile { pod_path: "/ok/a.txt".into(), secret: false, content: b"a".to_vec() },
        LocalFile { pod_path: "/ok/..\\..\\b.txt".into(), secret: false, content: b"b".to_vec() },
    ];
    let paths = RunPaths::new(&dir, "app");
    paths.write_files(&files).unwrap();
    assert!(paths.files().join("ok/a.txt").is_file());
    assert_eq!(fs::read_dir(paths.files().join("ok")).unwrap().count(), 1);
}
