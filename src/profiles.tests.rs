use super::*;
use crate::{disk::TempDir, ErrorKind};
use std::fs;

fn input(forwards: Vec<ForwardInput>) -> ProfileInput {
    ProfileInput {
        name: " SIT payments ".into(),
        context: "dev".into(),
        namespace: "payments-dev".into(),
        forwards,
        properties_file: String::new(),
    }
}

fn fw(target: &str, remote: u16, local: u16, property: &str) -> ForwardInput {
    ForwardInput { id: None, target: target.into(), remote_port: remote, local_port: local, property: property.into(), host: String::new() }
}

fn ext(host: &str, via: &str, remote: u16, local: u16) -> ForwardInput {
    ForwardInput { host: host.into(), ..fw(via, remote, local, "db.url=jdbc:oracle:thin:@localhost:{port}/X") }
}

#[test]
fn properties_use_the_local_port() {
    let p = build(
        "p".into(),
        input(vec![
            fw("svc/postgres", 5432, 15432, "spring.datasource.url=jdbc:postgresql://localhost:{port}/payments"),
            fw("svc/payment-api", 8080, 8081, ""),
            fw("svc/ledger-service", 8080, 8082, "ledger.base-url=http://localhost:{port}"),
        ]),
    )
    .unwrap();
    assert_eq!(p.name, "SIT payments");
    assert_eq!(p.properties(), "spring.datasource.url=jdbc:postgresql://localhost:15432/payments\nledger.base-url=http://localhost:8082");
}

#[test]
fn invalid_profiles_are_rejected_with_a_reason() {
    assert!(build("p".into(), ProfileInput { name: "  ".into(), ..input(vec![]) }).is_err());
    assert!(build("p".into(), ProfileInput { namespace: "Bad_NS".into(), ..input(vec![]) }).is_err());
    assert!(build("p".into(), input(vec![fw("postgres", 5432, 5432, "")])).is_err());
    assert!(build("p".into(), input(vec![fw("svc/a", 80, 0, "")])).is_err());
    let dup = build("p".into(), input(vec![fw("svc/a", 80, 8080, ""), fw("svc/b", 80, 8080, "")]));
    assert!(dup.unwrap_err().message.contains("8080"));
    assert!(build("p".into(), input(vec![fw("svc/a", 80, 8080, "pw={secret:broken}")])).is_err());
    assert!(build("p".into(), ProfileInput { properties_file: "relative.properties".into(), ..input(vec![]) }).is_err());
    let with_file = build("p".into(), ProfileInput { properties_file: " ~/x/app.properties ".into(), ..input(vec![]) });
    assert_eq!(with_file.unwrap().properties_file, "~/x/app.properties");
}

#[test]
fn a_forward_can_point_at_an_address_outside_and_names_the_pod_it_goes_through() {
    let p = build("p".into(), input(vec![ext(" 10.20.30.40 ", "deploy/payment-api", 1521, 11521)])).unwrap();
    assert_eq!(p.forwards[0].host, "10.20.30.40");
    assert_eq!(p.forwards[0].label(), "10.20.30.40:1521");
    assert_eq!(p.properties(), "db.url=jdbc:oracle:thin:@localhost:11521/X");
    assert!(build("p".into(), input(vec![ext("db.partner.example", "pod/toolbox-1", 5432, 15432)])).is_ok());
    // It doesn't work without a pod, and the address must contain nothing a shell could read differently.
    assert!(build("p".into(), input(vec![ext("10.20.30.40", "", 1521, 11521)])).unwrap_err().message.contains("which pod"));
    for bad in ["10.0.0.1;id", "a b", "$(id)", "-x", "x-", "a..b", "host:1521", "[::1]", "a/b", "a'b"] {
        assert!(build("p".into(), input(vec![ext(bad, "deploy/x", 80, 8080)])).is_err(), "{bad}");
    }
    // Ordinary forwards keep their file format, with no empty field.
    let plain = build("p".into(), input(vec![fw("svc/a", 80, 8080, "")])).unwrap();
    assert_eq!(plain.forwards[0].label(), "svc/a");
    assert!(!serde_json::to_string(&plain).unwrap().contains("host"));
}

#[test]
fn profiles_survive_a_restart_and_keep_forward_ids() {
    let dir = TempDir::new("profiles-roundtrip");
    let store = Store::load(&dir).unwrap();
    assert!(store.list().is_empty());
    let created = store.create(input(vec![fw("svc/postgres", 5432, 5432, "")])).unwrap();
    let forward_id = created.forwards[0].id.clone();

    let mut edited = input(vec![fw("svc/postgres", 5432, 15432, ""), fw("svc/payment-api", 8080, 8081, "")]);
    edited.forwards[0].id = Some(forward_id.clone());
    let updated = store.update(&created.id, edited).unwrap();
    assert_eq!(updated.forwards[0].id, forward_id);
    assert_ne!(updated.forwards[1].id, forward_id);

    let reloaded = Store::load(&dir).unwrap();
    assert_eq!(reloaded.list(), vec![updated]);
    assert_eq!(reloaded.update("does-not-exist", input(vec![])).unwrap_err().kind, ErrorKind::Missing);
    reloaded.delete(&created.id).unwrap();
    assert_eq!(reloaded.delete(&created.id).unwrap_err().kind, ErrorKind::Missing);
    assert!(Store::load(&dir).unwrap().list().is_empty());
}

#[test]
fn a_rejected_change_leaves_the_stored_profile_untouched() {
    let dir = TempDir::new("profiles-reject");
    let store = Store::load(&dir).unwrap();
    let created = store.create(input(vec![fw("svc/postgres", 5432, 5432, "")])).unwrap();
    assert!(store.update(&created.id, input(vec![fw("broken", 1, 1, "")])).is_err());
    assert_eq!(Store::load(&dir).unwrap().list(), vec![created]);
}

#[test]
fn a_damaged_file_is_reported_instead_of_overwritten() {
    let dir = TempDir::new("profiles-damaged");
    fs::write(dir.join("profiles.json"), "{ broken").unwrap();
    assert!(Store::load(&dir).err().unwrap().message.contains("is damaged"));
    assert_eq!(fs::read_to_string(dir.join("profiles.json")).unwrap(), "{ broken");
}

#[test]
fn profiles_from_past_releases_still_load_and_save() {
    for (name, content) in [
        ("compat-profiles-v05", include_str!("../tests/fixtures/v0.5/profiles.json")),
        ("compat-profiles-v09", include_str!("../tests/fixtures/v0.9/profiles.json")),
    ] {
        let dir = TempDir::new(name);
        fs::write(dir.join("profiles.json"), content).unwrap();
        let store = Store::load(&dir).unwrap();
        let list = store.list();
        assert_eq!(list.len(), 2, "{name}");
        assert_eq!(list[0].properties_file, "~/dev/application-local.properties");
        assert!(list[0].forwards[0].host.is_empty());
        assert_eq!(list[1].forwards[0].host, "10.20.30.40");

        // Force a save round-trip and check that ordinary forwards omit empty `host`.
        let tmp = store.create(input(vec![])).unwrap();
        store.delete(&tmp.id).unwrap();
        let saved: serde_json::Value = serde_json::from_str(&fs::read_to_string(dir.join("profiles.json")).unwrap()).unwrap();
        assert!(saved["profiles"][0]["forwards"][0].get("host").is_none(), "{name}");
        assert_eq!(Store::load(&dir).unwrap().list(), list, "{name}");
    }
}
