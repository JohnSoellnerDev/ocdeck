//! Einstellungen und der gemerkte Zustand zwischen zwei Starts.

use std::{collections::BTreeMap, path::Path};

use serde::{Deserialize, Serialize};

use crate::{disk::JsonFile, kube::WorkloadRef, Error, ErrorKind};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Favorite {
    pub context: String,
    pub namespace: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Cluster, in denen ocdeck nichts verändern darf: Jeder ändernde Aufruf scheitert dort (siehe
    /// `SettingsStore::ensure_writable`), lesen bleibt erlaubt.
    pub protected_contexts: Vec<String>,
    /// Gemerkte Namespaces; in ihnen wird auch auf abstürzende Pods geachtet.
    pub favorites: Vec<Favorite>,
    pub notifications: bool,
    /// Beim Start die Forwards wieder einschalten, die zuletzt liefen.
    pub restore: bool,
    /// Eingeschaltete Forwards als (Profil, Forward).
    pub running: Vec<(String, String)>,
    /// Port der IDE je Workload (Kontext|Namespace|Ziel), damit eine Debug-Konfiguration in der
    /// IDE immer zum selben Dienst gehört.
    pub debug_ports: BTreeMap<String, u16>,
    /// Lokale Starts nach Kennung (z. B. `orders-api`), wie `ocdeck local` sie aufruft.
    pub local: BTreeMap<String, LocalSetup>,
    /// Lokaler Port je Dienst (Kontext|Namespace|Service:Port), damit Adressen gleich bleiben.
    pub local_ports: BTreeMap<String, u16>,
}

/// Ein Dienst, der auf diesem Rechner mit der Konfiguration aus dem Cluster startet.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LocalSetup {
    /// In der Datei als `context`, `namespace` und `target`.
    #[serde(flatten)]
    pub workload: WorkloadRef,
    /// Ordner des IntelliJ-Projekts; leer, wenn nur die Env-Datei gebraucht wird.
    #[serde(default)]
    pub project: String,
    #[serde(default)]
    pub main_class: String,
    #[serde(default)]
    pub module: String,
    /// Verkehr aus dem Cluster zur App auf dem Rechner umleiten.
    #[serde(default)]
    pub intercept: bool,
    /// Ports der App im Pod, die auf dem Rechner anders liegen.
    #[serde(default)]
    pub ports: BTreeMap<u16, u16>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            protected_contexts: Vec::new(),
            favorites: Vec::new(),
            notifications: true,
            restore: true,
            running: Vec::new(),
            debug_ports: BTreeMap::new(),
            local: BTreeMap::new(),
            local_ports: BTreeMap::new(),
        }
    }
}

pub struct SettingsStore(JsonFile<Settings>);

impl SettingsStore {
    pub fn load(dir: &Path) -> Result<Self, Error> {
        JsonFile::load(dir.join("settings.json")).map(Self)
    }

    pub fn get(&self) -> Settings {
        self.0.read(Settings::clone)
    }

    pub fn is_protected(&self, context: &str) -> bool {
        self.0.read(|s| s.protected_contexts.iter().any(|c| c == context))
    }

    pub fn ensure_writable(&self, context: &str) -> Result<(), Error> {
        if self.is_protected(context) {
            return Err(Error::new(ErrorKind::Protected, "Dieser Cluster ist schreibgeschützt."));
        }
        Ok(())
    }

    /// Ändert die Einstellungen und schreibt sie sofort auf die Platte.
    pub fn update(&self, change: impl FnOnce(&mut Settings)) -> Result<(), Error> {
        self.0.change(|s| {
            change(s);
            Ok(())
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
        assert!(store.get().notifications && store.get().restore);
        store
            .update(|s| {
                s.protected_contexts.push("prod".into());
                s.running.push(("p".into(), "f".into()));
                s.notifications = false;
            })
            .unwrap();
        let again = SettingsStore::load(&dir).unwrap();
        assert!(again.is_protected("prod") && !again.is_protected("dev"));
        assert_eq!(again.get().running, vec![("p".to_string(), "f".to_string())]);
        assert!(!again.get().notifications);

        // Eine Datei aus einer älteren Version, der Felder fehlen.
        fs::write(dir.join("settings.json"), r#"{"favorites":[{"context":"dev","namespace":"a"}]}"#).unwrap();
        let old = SettingsStore::load(&dir).unwrap().get();
        assert!(old.notifications && old.restore && old.favorites.len() == 1);
    }

    #[test]
    fn local_starts_keep_their_file_format() {
        let dir = TempDir::new("settings-local");
        let full = serde_json::json!({"context": "dev", "namespace": "shop", "target": "deployment/orders-api",
            "project": "/home/du/orders", "main_class": "shop.Orders", "module": "orders", "intercept": true, "ports": {"8080": 18080}});
        let file = serde_json::json!({"local": {"orders-api": full, "billing": {"context": "dev", "namespace": "shop", "target": "deploy/billing"}}});
        fs::write(dir.join("settings.json"), file.to_string()).unwrap();

        let store = SettingsStore::load(&dir).unwrap();
        let local = store.get().local;
        assert_eq!(local["orders-api"].workload, WorkloadRef::parse("dev", "shop", "deployment/orders-api").unwrap());
        assert_eq!(local["orders-api"].ports, BTreeMap::from([(8080, 18080)]));
        assert_eq!(serde_json::to_value(&local["orders-api"]).unwrap(), full);
        assert_eq!((local["billing"].workload.target(), local["billing"].project.as_str()), ("deployment/billing".to_string(), ""));

        store.update(|s| s.notifications = false).unwrap();
        let written: serde_json::Value = serde_json::from_str(&fs::read_to_string(dir.join("settings.json")).unwrap()).unwrap();
        assert_eq!(written["local"]["orders-api"], full);
    }
}
