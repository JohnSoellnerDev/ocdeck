//! Einstellungen und der gemerkte Zustand zwischen zwei Starts.

use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
    sync::Mutex,
};

use serde::{Deserialize, Serialize};

use crate::{disk, kube::WorkloadRef, Error, ErrorKind};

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
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LocalSetup {
    pub context: String,
    pub namespace: String,
    /// z. B. `deployment/orders-api`.
    pub target: String,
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

impl LocalSetup {
    /// `None` nur, wenn jemand die Einstellungen von Hand verdorben hat.
    pub fn workload(&self) -> Option<WorkloadRef> {
        WorkloadRef::parse(&self.context, &self.namespace, &self.target)
    }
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

pub struct SettingsStore {
    path: PathBuf,
    data: Mutex<Settings>,
}

impl SettingsStore {
    pub fn load(dir: &Path) -> Result<Self, Error> {
        let path = dir.join("settings.json");
        let data = match fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text).map_err(|e| Error::io(format!("{} ist beschädigt: {e}", path.display())))?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => Settings::default(),
            Err(e) => return Err(Error::io(format!("{} lässt sich nicht lesen: {e}", path.display()))),
        };
        Ok(Self { path, data: Mutex::new(data) })
    }

    pub fn get(&self) -> Settings {
        self.data.lock().unwrap().clone()
    }

    pub fn is_protected(&self, context: &str) -> bool {
        self.data.lock().unwrap().protected_contexts.iter().any(|c| c == context)
    }

    pub fn ensure_writable(&self, context: &str) -> Result<(), Error> {
        if self.is_protected(context) {
            return Err(Error::new(ErrorKind::Protected, "Dieser Cluster ist schreibgeschützt."));
        }
        Ok(())
    }

    /// Ändert die Einstellungen und schreibt sie sofort auf die Platte.
    pub fn update(&self, change: impl FnOnce(&mut Settings)) -> Result<(), Error> {
        let mut data = self.data.lock().unwrap();
        let mut next = data.clone();
        change(&mut next);
        if next != *data {
            disk::write_json(&self.path, &next)
                .map_err(|e| Error::io(format!("Einstellungen konnten nicht gespeichert werden ({}): {e}", self.path.display())))?;
            *data = next;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_survive_a_restart_and_old_files_get_defaults() {
        let dir = std::env::temp_dir().join(format!("ocdeck-settings-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&dir).unwrap();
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
        fs::remove_dir_all(dir).unwrap();
    }
}
