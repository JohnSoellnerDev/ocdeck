//! Worauf sich eine Anfrage bezieht, geprüft, bevor etwas davon an `oc` geht.

use serde::Deserialize;

use crate::{
    actuator, files,
    kube::{self, PodContainer, WorkloadRef},
    Error,
};

/// Dient als Abfrage-Parameter und als JSON-Körper.
#[derive(Deserialize)]
pub(super) struct Scope {
    context: String,
    // Fehlt einer der Namen, ist er leer, und die Methoden unten lehnen ihn ab.
    #[serde(default)]
    namespace: String,
    #[serde(default)]
    name: String,
    pub(super) key: Option<String>,
    /// Mehrere Pod-Namen, durch Komma getrennt.
    pods: Option<String>,
    /// Leer: der Standard-Container des Pods.
    #[serde(default)]
    container: String,
    /// Ein Workload, wie `oc` ihn nennt, etwa `deployment/orders-api`.
    #[serde(default)]
    target: String,
    pub(super) replicas: Option<u32>,
    tail: Option<u32>,
    /// Logs des Laufs vor dem letzten Neustart.
    pub(super) previous: Option<bool>,
    /// Logs erst ab so vielen Sekunden in der Vergangenheit (statt `tail`).
    pub(super) since: Option<u32>,
    pub(super) token: Option<String>,
    /// Pfad im Container.
    path: Option<String>,
    /// Mehrere Pfade, je Zeile einer.
    pub(super) paths: Option<String>,
    /// Änderungszeit, die eine Datei beim Speichern noch haben muss.
    pub(super) expect: Option<u64>,
    /// Beim Schreiben: Es darf noch nichts unter dem Namen geben.
    pub(super) new: Option<bool>,
    /// Ein Ordner statt einer Datei.
    pub(super) dir: Option<bool>,
    /// Beim Löschen eines Ordners auch seinen Inhalt.
    pub(super) recursive: Option<bool>,
    /// Name eines Loggers, z. B. `com.example` oder `ROOT`.
    logger: Option<String>,
    /// Log-Level; fehlt er, wird der Logger zurückgesetzt.
    level: Option<String>,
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

    pub(super) fn tail(&self, default: u32) -> u32 {
        self.tail.unwrap_or(default).min(5000)
    }

    pub(super) fn workload(&self) -> Result<WorkloadRef, Error> {
        WorkloadRef::new(&self.context, &self.namespace, &self.target)
    }

    /// Der Pod `name`, als Ganzes.
    pub(super) fn pod(&self) -> Result<PodContainer, Error> {
        PodContainer::new(&self.context, &self.namespace, &self.name, None)
    }

    /// Der Container `container` im Pod `name`; ohne Angabe sein Standard-Container.
    pub(super) fn pod_container(&self) -> Result<PodContainer, Error> {
        let container = Some(self.container.as_str()).filter(|c| !c.is_empty());
        PodContainer::new(&self.context, &self.namespace, &self.name, container)
    }

    /// Die Pods aus `pods`.
    pub(super) fn pods(&self) -> Result<Vec<PodContainer>, Error> {
        let names = self.pods.as_deref().unwrap_or_default().split(',').filter(|p| !p.is_empty());
        let pods = names.map(|pod| PodContainer::new(&self.context, &self.namespace, pod, None)).collect::<Result<Vec<_>, _>>()?;
        if pods.is_empty() {
            return Err(Error::invalid("Ungültige Pod-Namen."));
        }
        Ok(pods)
    }

    pub(super) fn path(&self) -> Result<&str, Error> {
        self.path.as_deref().filter(|p| files::valid_path(p)).ok_or_else(|| Error::invalid("Ungültiger Pfad."))
    }

    /// Ein Pfad, an dem etwas geändert werden darf (nicht die Wurzel, ohne `..`).
    pub(super) fn changeable_path(&self) -> Result<&str, Error> {
        self.path.as_deref().filter(|p| files::changeable_path(p)).ok_or_else(|| Error::invalid("Ungültiger Pfad."))
    }

    pub(super) fn logger(&self) -> Result<&str, Error> {
        self.logger.as_deref().filter(|l| actuator::valid_logger(l)).ok_or_else(|| Error::invalid("Ungültiger Logger."))
    }

    pub(super) fn level(&self) -> Result<Option<&str>, Error> {
        match self.level.as_deref() {
            Some(l) if !actuator::valid_level(l) => Err(Error::invalid("Ungültiger Log-Level.")),
            level => Ok(level),
        }
    }
}
