//! Settings and the state remembered between two starts.

use std::{collections::BTreeMap, path::Path, sync::Arc};

use serde::{Deserialize, Deserializer, Serialize};

use crate::{
    disk::JsonFile,
    kube::{valid_context, valid_namespace, WorkloadRef},
    Error, ErrorKind,
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Favorite {
    pub context: String,
    pub namespace: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// At the top level of the file, next to the remembered state.
    #[serde(flatten)]
    pub prefs: Prefs,
    /// Forwards that are on, as (profile, forward).
    pub running: Vec<(String, String)>,
    /// IDE port per workload (context|namespace|target), so a debug configuration in the IDE always
    /// belongs to the same service.
    pub debug_ports: BTreeMap<String, u16>,
    /// Local runs by key (for example `orders-api`), as `ocdeck local` calls them.
    pub local: BTreeMap<String, LocalSetup>,
    /// Local port per forward of a local run (see `localrun::setup::link_key`), so addresses stay
    /// the same.
    #[serde(deserialize_with = "read_local_ports")]
    pub local_ports: BTreeMap<String, u16>,
}

/// Older files have a Service without `service/` before the name (`dev|shop|redis:6379`). With the
/// next write they are in the form of `link_key` too.
fn read_local_ports<'de, D: Deserializer<'de>>(d: D) -> Result<BTreeMap<String, u16>, D::Error> {
    let ports = BTreeMap::<String, u16>::deserialize(d)?;
    let with_kind = |key: String| match key.rsplit_once('|') {
        Some((scope, target)) if !target.contains('/') => format!("{scope}|service/{target}"),
        _ => key,
    };
    Ok(ports.into_iter().map(|(key, port)| (with_kind(key), port)).collect())
}

/// What the UI shows and the user sets there.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    /// Clusters in which ocdeck may change nothing. Every changing call fails there (see
    /// `SettingsStore::ensure_writable`). Reading stays allowed.
    pub protected_contexts: Vec<String>,
    /// Remembered namespaces. ocdeck also watches them for crashing pods.
    pub favorites: Vec<Favorite>,
    pub notifications: bool,
    /// On start, turn back on the forwards that ran last.
    pub restore: bool,
}

impl Default for Prefs {
    fn default() -> Self {
        Self { protected_contexts: Vec::new(), favorites: Vec::new(), notifications: true, restore: true }
    }
}

/// A change to `Prefs` from the UI. What is missing stays as it is.
#[derive(Deserialize)]
pub struct PrefsPatch {
    protected_contexts: Option<Vec<String>>,
    favorites: Option<Vec<Favorite>>,
    notifications: Option<bool>,
    restore: Option<bool>,
}

/// A service that starts on this machine with the config from the cluster.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LocalSetup {
    /// In the file as `context`, `namespace` and `target`.
    #[serde(flatten)]
    pub workload: WorkloadRef,
    /// Folder of the IntelliJ project. Empty if only the env file is needed.
    #[serde(default)]
    pub project: String,
    #[serde(default)]
    pub main_class: String,
    #[serde(default)]
    pub module: String,
    /// Redirect traffic from the cluster to the app on the machine.
    #[serde(default)]
    pub intercept: bool,
    /// Ports of the app in the pod that are different on the machine.
    #[serde(default)]
    pub ports: BTreeMap<u16, u16>,
}

#[derive(Clone)]
pub struct SettingsStore(Arc<JsonFile<Settings>>);

impl SettingsStore {
    pub fn load(dir: &Path) -> Result<Self, Error> {
        Ok(Self(Arc::new(JsonFile::load(dir.join("settings.json"))?)))
    }

    pub fn get(&self) -> Settings {
        self.0.read(Settings::clone)
    }

    pub fn is_protected(&self, context: &str) -> bool {
        self.0.read(|s| s.prefs.protected_contexts.iter().any(|c| c == context))
    }

    pub fn ensure_writable(&self, context: &str) -> Result<(), Error> {
        if self.is_protected(context) {
            return Err(Error::new(ErrorKind::Protected, "This cluster is read-only."));
        }
        Ok(())
    }

    /// Changes the settings and writes them to disk right away.
    pub fn update(&self, change: impl FnOnce(&mut Settings)) -> Result<(), Error> {
        self.0.change(|s| {
            change(s);
            Ok(())
        })
    }

    /// Applies a change from the UI if all names in it are valid.
    pub fn apply(&self, patch: PrefsPatch) -> Result<Prefs, Error> {
        let favorites_ok = patch.favorites.iter().flatten().all(|f| valid_context(&f.context) && valid_namespace(&f.namespace));
        if !favorites_ok || !patch.protected_contexts.iter().flatten().all(|c| valid_context(c)) {
            return Err(Error::invalid("Invalid settings."));
        }
        self.0.change(|s| {
            let p = &mut s.prefs;
            if let Some(v) = patch.protected_contexts {
                p.protected_contexts = v;
            }
            if let Some(v) = patch.favorites {
                p.favorites = v;
            }
            if let Some(v) = patch.notifications {
                p.notifications = v;
            }
            if let Some(v) = patch.restore {
                p.restore = v;
            }
            Ok(p.clone())
        })
    }
}

#[cfg(test)]
mod tests {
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
        let file = serde_json::json!({"local": {"orders-api": full, "billing": {"context": "dev", "namespace": "shop", "target": "deploy/billing"}}});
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
            [
                "a/api:6443/b|shop|service/redis:6379",
                "dev|shop|pod/kafka-0:9443",
                "dev|shop|service/db:5432",
                "dev|shop|service/redis:6379"
            ]
        );

        store.update(|s| s.prefs.notifications = false).unwrap();
        let written: serde_json::Value = serde_json::from_str(&fs::read_to_string(dir.join("settings.json")).unwrap()).unwrap();
        assert_eq!(written["local_ports"]["dev|shop|service/redis:6379"], 20001);
    }
}
