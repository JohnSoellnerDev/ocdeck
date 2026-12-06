//! Worauf sich eine Anfrage bezieht, geprüft, bevor etwas davon an `oc` geht.

use serde::Deserialize;

use crate::{
    actuator, files,
    kube::{self, PodContainer, WorkloadRef},
    logs::Window,
    settings::SettingsStore,
    Error,
};

/// Mehr Pods startet ocdeck nicht auf einen Klick; die Oberfläche hat dieselbe Grenze (`MAX_REPLICAS`).
const MAX_REPLICAS: u32 = 50;
/// Damit eine Anfrage nicht beliebig viel Log auf einmal holt.
const MAX_TAIL: u32 = 5000;
/// `since` dient zum Anknüpfen nach einer kurzen Unterbrechung; weiter zurück liest ein Log-Strom nicht.
const MAX_SINCE_SECS: u32 = 3600;
/// So viele Ordner listet eine Anfrage höchstens; alle gehen in eine Befehlszeile von `oc exec`.
const MAX_PATHS: usize = 64;

/// Dient als Abfrage-Parameter und als JSON-Körper. Fehlt ein Name oder Pfad, ist er leer, und die
/// Methoden unten lehnen ihn ab.
#[derive(Deserialize)]
pub(super) struct Scope {
    context: String,
    #[serde(default)]
    namespace: String,
    #[serde(default)]
    name: String,
    /// Ein Schlüssel im Secret `name`.
    #[serde(default)]
    key: String,
    /// Mehrere Pod-Namen, durch Komma getrennt.
    #[serde(default)]
    pods: String,
    /// Leer: der Standard-Container des Pods.
    #[serde(default)]
    container: String,
    /// Ein Workload, wie `oc` ihn nennt, etwa `deployment/orders-api`.
    #[serde(default)]
    target: String,
    replicas: Option<u32>,
    tail: Option<u32>,
    /// Logs erst ab so vielen Sekunden in der Vergangenheit (statt `tail`).
    since: Option<u32>,
    /// Pfad im Container.
    #[serde(default)]
    path: String,
    /// Mehrere Pfade, je Zeile einer.
    #[serde(default)]
    paths: String,
    /// Name eines Loggers, z. B. `com.example` oder `ROOT`.
    #[serde(default)]
    logger: String,
    /// Log-Level; fehlt er, wird der Logger zurückgesetzt.
    level: Option<String>,
    /// Logs des Laufs vor dem letzten Neustart.
    #[serde(default)]
    pub(super) previous: bool,
    pub(super) token: Option<String>,
    /// Änderungszeit, die eine Datei beim Speichern noch haben muss.
    pub(super) expect: Option<u64>,
    /// Beim Schreiben: Es darf noch nichts unter dem Namen geben.
    #[serde(default)]
    pub(super) new: bool,
    /// Ein Ordner statt einer Datei.
    #[serde(default)]
    pub(super) dir: bool,
    /// Beim Löschen eines Ordners auch seinen Inhalt.
    #[serde(default)]
    pub(super) recursive: bool,
}

impl Scope {
    pub(super) fn context(&self) -> Result<&str, Error> {
        kube::check_context(&self.context)
    }

    pub(super) fn namespace(&self) -> Result<&str, Error> {
        kube::check_namespace(&self.namespace)
    }

    pub(super) fn name(&self) -> Result<&str, Error> {
        kube::check_name(&self.name)
    }

    pub(super) fn secret_key(&self) -> Result<&str, Error> {
        kube::checked(&self.key, |k| !k.is_empty(), "Schlüssel fehlt.")
    }

    pub(super) fn replicas(&self) -> Result<u32, Error> {
        self.replicas.filter(|r| *r <= MAX_REPLICAS).ok_or_else(|| Error::invalid(format!("Anzahl zwischen 0 und {MAX_REPLICAS} angeben.")))
    }

    pub(super) fn tail(&self, default: u32) -> u32 {
        self.tail.unwrap_or(default).min(MAX_TAIL)
    }

    /// Wie weit ein Log-Strom zurückreicht: `since`, sonst `tail` Zeilen.
    pub(super) fn log_window(&self, default_tail: u32) -> Window {
        match self.since {
            Some(secs) => Window::Since(secs.clamp(1, MAX_SINCE_SECS)),
            None => Window::Tail(self.tail(default_tail)),
        }
    }

    pub(super) fn workload(&self) -> Result<WorkloadRef, Error> {
        WorkloadRef::new(&self.context, &self.namespace, &self.target)
    }

    /// Der Workload für eine Anfrage, die ihn ändert: Im schreibgeschützten Cluster ist das ein Fehler.
    pub(super) fn workload_to_change(&self, settings: &SettingsStore) -> Result<WorkloadRef, Error> {
        let w = self.workload()?;
        settings.ensure_writable(w.context())?;
        Ok(w)
    }

    /// Der Pod `name`, als Ganzes.
    pub(super) fn pod(&self) -> Result<PodContainer, Error> {
        PodContainer::new(&self.context, &self.namespace, &self.name, None)
    }

    /// Wie `pod`, für eine Anfrage, die ihn ändert.
    pub(super) fn pod_to_change(&self, settings: &SettingsStore) -> Result<PodContainer, Error> {
        let pod = self.pod()?;
        settings.ensure_writable(pod.context())?;
        Ok(pod)
    }

    /// Der Container `container` im Pod `name`; ohne Angabe sein Standard-Container.
    pub(super) fn pod_container(&self) -> Result<PodContainer, Error> {
        let container = Some(self.container.as_str()).filter(|c| !c.is_empty());
        PodContainer::new(&self.context, &self.namespace, &self.name, container)
    }

    /// Wie `pod_container`, aber der Container muss genannt sein.
    pub(super) fn named_container(&self) -> Result<PodContainer, Error> {
        let target = self.pod_container()?;
        if target.container().is_none() {
            return Err(Error::invalid("Container fehlt."));
        }
        Ok(target)
    }

    /// Wie `pod_container`, für eine Anfrage, die im Container etwas ändert.
    pub(super) fn pod_container_to_change(&self, settings: &SettingsStore) -> Result<PodContainer, Error> {
        let target = self.pod_container()?;
        settings.ensure_writable(target.context())?;
        Ok(target)
    }

    /// Die Pods aus `pods`.
    pub(super) fn pods(&self) -> Result<Vec<PodContainer>, Error> {
        let names = self.pods.split(',').filter(|p| !p.is_empty());
        let pods = names.map(|pod| PodContainer::new(&self.context, &self.namespace, pod, None)).collect::<Result<Vec<_>, _>>()?;
        if pods.is_empty() {
            return Err(Error::invalid("Ungültige Pod-Namen."));
        }
        Ok(pods)
    }

    pub(super) fn path(&self) -> Result<&str, Error> {
        kube::checked(&self.path, files::valid_path, "Ungültiger Pfad.")
    }

    /// Ein Pfad, an dem etwas geändert werden darf (nicht die Wurzel, ohne `..`).
    pub(super) fn changeable_path(&self) -> Result<&str, Error> {
        kube::checked(&self.path, files::changeable_path, "Ungültiger Pfad.")
    }

    /// Die Ordner aus `paths`; `.` steht für das Arbeitsverzeichnis des Containers.
    pub(super) fn paths(&self) -> Result<Vec<&str>, Error> {
        let paths: Vec<&str> = self.paths.split('\n').filter(|p| !p.is_empty()).collect();
        if paths.len() > MAX_PATHS || !paths.iter().all(|p| *p == "." || files::valid_path(p)) {
            return Err(Error::invalid("Ungültiger Pfad."));
        }
        Ok(paths)
    }

    pub(super) fn logger(&self) -> Result<&str, Error> {
        kube::checked(&self.logger, actuator::valid_logger, "Ungültiger Logger.")
    }

    pub(super) fn level(&self) -> Result<Option<&str>, Error> {
        match self.level.as_deref() {
            Some(l) if !actuator::valid_level(l) => Err(Error::invalid("Ungültiger Log-Level.")),
            level => Ok(level),
        }
    }
}
