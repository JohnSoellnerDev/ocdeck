use serde_json::{json, Value};

use super::*;

/// Reads an answer from ocdeck. Written back, it must look exactly the same.
fn received<T: Serialize + DeserializeOwned>(sent: Value) -> T {
    let read: T = serde_json::from_value(sent.clone()).unwrap();
    assert_eq!(serde_json::to_value(&read).unwrap(), sent);
    read
}

#[test]
fn the_client_reads_the_answers_of_ocdeck_without_loss() {
    let local: ForwardStatus = received(json!({
        "profile_id": "local", "forward_id": "redirect", "state": "port_busy",
        "detail": "Port 8080 is in use.", "pod": null, "since_ms": 5, "restarts": 0,
    }));
    assert_eq!(local.key, Key::new(Owner::Local, "redirect"));
    let profile: ForwardStatus = received(json!({
        "profile_id": "0a1b2c3d4e5f", "forward_id": "f1", "state": "active",
        "detail": null, "pod": "api-7c9d-x2kqp", "since_ms": 7, "restarts": 2,
    }));
    assert_eq!(profile.key.owner, Owner::Profile("0a1b2c3d4e5f".into()));

    let started: Started = received(json!({
        "id": "0a1b2c3d4e5f", "name": "SIT", "context": "dev", "namespace": "payments-dev", "properties_file": "~/app.properties",
        "forwards": [{"id": "f1", "target": "deploy/x", "host": "10.0.0.1", "remote_port": 1521, "local_port": 11521, "property": ""}],
        "properties": "", "needs_cluster": false, "written": "/home/you/app.properties",
    }));
    assert_eq!((started.profile.profile.forwards[0].host.as_str(), started.warning), ("10.0.0.1", None));

    let link = json!({"namespace": "shop", "service": "kafka-headless", "port": 9092, "local_port": 19092, "pod": "kafka-0"});
    let run: Run = received(json!({
        "id": "orders-api", "context": "dev", "namespace": "shop", "target": "deployment/orders-api",
        "env_file": "/home/you/.config/ocdeck/local/orders-api.env",
        "links": [{"namespace": "shop", "service": "postgres", "port": 5432, "local_port": 15432, "forward_id": "l1"}],
        "hosts": [{"host": "kafka-0.kafka-headless.shop.svc", "port": 9092, "link": link}],
        "redirect": {
            "phase": "waiting", "ports": [[8080, 18080]], "stopped_only": false, "forward_id": "r1", "user": "anna",
            "since_ms": 1, "app_seen_ms": null, "served": 0, "gone_after_secs": 600, "returning_ms": null,
        },
    }));
    assert_eq!(run.workload.target(), "deployment/orders-api");

    let missing: Error = received(json!({"kind": "missing", "message": "Unknown profile."}));
    assert_eq!(missing.kind, crate::ErrorKind::Missing);
    let newer: Error = serde_json::from_value(json!({"kind": "added_later", "message": "x"})).unwrap();
    assert_eq!(newer.kind, crate::ErrorKind::Other);
}

#[test]
fn another_version_is_named_with_the_way_out() {
    let rt = |version: Option<&str>| Runtime { port: 1, token: "t".into(), pid: 1, version: version.map(str::to_string) };
    assert!(rt(Some(VERSION)).same_version().is_ok());
    let older = rt(None).same_version().unwrap_err().to_string();
    assert!(
        older.starts_with("There is an older version of ocdeck running in the background, and this program is")
            && older.contains("`ocdeck quit`"),
        "{older}"
    );
    let other = rt(Some("0.1.0")).same_version().unwrap_err().to_string();
    assert!(other.starts_with("There is ocdeck 0.1.0 running in the background,"), "{other}");
}

#[test]
fn runtime_from_past_release_without_version_still_loads() {
    let rt: Runtime = serde_json::from_str(include_str!("../tests/fixtures/v0.9/runtime.json")).unwrap();
    assert_eq!((rt.port, rt.pid, rt.version.as_deref()), (4780, 12345, None));
    assert!(rt.same_version().is_err());
}
