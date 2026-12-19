use super::*;
use crate::disk::TempDir;
use std::fs;

#[test]
fn settings_survive_a_restart_and_old_files_get_defaults() {
    let dir = TempDir::new("settings");
    let store = SettingsStore::load(&dir).unwrap();
    assert!(store.get().prefs.notifications && store.get().prefs.restore);
    store
        .update(|s| {
            s.prefs.protected_contexts.push("prod".into());
            s.running.push(("p".into(), "f".into()));
            s.prefs.notifications = false;
        })
        .unwrap();
    let again = SettingsStore::load(&dir).unwrap();
    assert!(again.is_protected("prod") && !again.is_protected("dev"));
    assert_eq!(again.get().running, vec![("p".to_string(), "f".to_string())]);
    assert!(!again.get().prefs.notifications);
    let written: serde_json::Value = serde_json::from_str(&fs::read_to_string(dir.join("settings.json")).unwrap()).unwrap();
    assert_eq!((written["protected_contexts"][0].as_str(), written["notifications"].as_bool()), (Some("prod"), Some(false)));

    // A file from an older version that lacks fields.
    fs::write(dir.join("settings.json"), r#"{"favorites":[{"context":"dev","namespace":"a"}]}"#).unwrap();
    let old = SettingsStore::load(&dir).unwrap().get();
    assert!(old.prefs.notifications && old.prefs.restore && old.prefs.favorites.len() == 1);
}

#[test]
fn a_change_from_the_ui_keeps_what_it_leaves_out_and_rejects_bad_names() {
    let dir = TempDir::new("settings-prefs");
    let store = SettingsStore::load(&dir).unwrap();
    let patch = |json: serde_json::Value| serde_json::from_value::<PrefsPatch>(json).unwrap();
    let prefs = store.apply(patch(serde_json::json!({"protected_contexts": ["prod"], "notifications": false}))).unwrap();
    assert_eq!((prefs.protected_contexts, prefs.notifications, prefs.restore), (vec!["prod".to_string()], false, true));
    assert!(store.apply(patch(serde_json::json!({"favorites": [{"context": "dev", "namespace": "Not a name"}]}))).is_err());
    assert!(store.apply(patch(serde_json::json!({"protected_contexts": ["--all"]}))).is_err());
    assert_eq!(store.get().prefs.protected_contexts, ["prod"]);
}

#[test]
fn local_starts_keep_their_file_format() {
    let dir = TempDir::new("settings-local");
    let full = serde_json::json!({"context": "dev", "namespace": "shop", "target": "deployment/orders-api",
        "project": "/home/you/orders", "main_class": "shop.Orders", "module": "orders", "intercept": true, "ports": {"8080": 18080}});
    let file =
        serde_json::json!({"local": {"orders-api": full, "billing": {"context": "dev", "namespace": "shop", "target": "deploy/billing"}}});
    fs::write(dir.join("settings.json"), file.to_string()).unwrap();

    let store = SettingsStore::load(&dir).unwrap();
    let local = store.get().local;
    assert_eq!(local["orders-api"].workload, WorkloadRef::new("dev", "shop", "deployment/orders-api").unwrap());
    assert_eq!(local["orders-api"].ports, BTreeMap::from([(8080, 18080)]));
    assert_eq!(serde_json::to_value(&local["orders-api"]).unwrap(), full);
    assert_eq!((local["billing"].workload.target(), local["billing"].project.as_str()), ("deployment/billing".to_string(), ""));

    store.update(|s| s.prefs.notifications = false).unwrap();
    let written: serde_json::Value = serde_json::from_str(&fs::read_to_string(dir.join("settings.json")).unwrap()).unwrap();
    assert_eq!(written["local"]["orders-api"], full);
}

#[test]
fn remembered_ports_of_services_are_found_under_their_target() {
    let dir = TempDir::new("settings-ports");
    let ports = serde_json::json!({"dev|shop|redis:6379": 20001, "a/api:6443/b|shop|redis:6379": 20002,
        "dev|shop|service/db:5432": 20003, "dev|shop|pod/kafka-0:9443": 20004});
    fs::write(dir.join("settings.json"), serde_json::json!({"local_ports": ports}).to_string()).unwrap();
    let store = SettingsStore::load(&dir).unwrap();
    let keys: Vec<String> = store.get().local_ports.into_keys().collect();
    assert_eq!(
        keys,
        ["a/api:6443/b|shop|service/redis:6379", "dev|shop|pod/kafka-0:9443", "dev|shop|service/db:5432", "dev|shop|service/redis:6379"]
    );

    store.update(|s| s.prefs.notifications = false).unwrap();
    let written: serde_json::Value = serde_json::from_str(&fs::read_to_string(dir.join("settings.json")).unwrap()).unwrap();
    assert_eq!(written["local_ports"]["dev|shop|service/redis:6379"], 20001);
}

#[test]
fn settings_from_past_releases_still_load_and_migrate() {
    let load = |name: &str, content: &str| {
        let dir = TempDir::new(name);
        fs::write(dir.join("settings.json"), content).unwrap();
        let store = SettingsStore::load(&dir).unwrap();
        (dir, store)
    };

    let (_, v05_min) = load("compat-settings-v05-min", include_str!("../tests/fixtures/v0.5/settings-minimal.json"));
    let s = v05_min.get();
    assert!(s.prefs.notifications && s.prefs.restore && s.prefs.favorites.len() == 1);
    assert!(s.debug_ports.is_empty() && s.local.is_empty() && s.local_ports.is_empty());

    let (_, v05) = load("compat-settings-v05", include_str!("../tests/fixtures/v0.5/settings.json"));
    let s = v05.get();
    assert_eq!(s.prefs.protected_contexts, ["prod"]);
    assert!(!s.prefs.notifications && s.prefs.restore);
    assert_eq!(s.running, vec![("a1b2c3d4e5f6".to_string(), "f1f2f3f4f5f6".to_string())]);

    let (_, v07) = load("compat-settings-v07", include_str!("../tests/fixtures/v0.7/settings.json"));
    assert_eq!(v07.get().debug_ports.get("dev|payments-dev|deployment/orders-api"), Some(&18000));

    let (dir, v09) = load("compat-settings-v09", include_str!("../tests/fixtures/v0.9/settings.json"));
    let s = v09.get();
    assert_eq!(s.local["orders-api"].ports, BTreeMap::from([(8080, 18080)]));
    assert!(s.local["orders-api"].intercept);
    assert_eq!(s.local["billing"].workload.target(), "deployment/billing");
    assert_eq!(s.local_ports.get("dev|shop|service/redis:6379"), Some(&20001));
    assert_eq!(s.local_ports.get("a/api:6443/b|shop|service/redis:6379"), Some(&20002));
    assert_eq!(s.local_ports.get("dev|shop|pod/kafka-0:9443"), Some(&20004));

    v09.update(|s| s.prefs.notifications = true).unwrap();
    let reloaded = SettingsStore::load(&dir).unwrap().get();
    assert!(reloaded.prefs.notifications);
    assert_eq!((reloaded.debug_ports, reloaded.local, reloaded.local_ports), (s.debug_ports, s.local, s.local_ports));
}
