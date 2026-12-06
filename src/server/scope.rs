//! Worauf sich eine Anfrage bezieht, geprüft, bevor etwas davon an `oc` geht.

use serde::Deserialize;

use crate::{
    actuator, files,
    kube::{PodContainer, WorkloadKind, WorkloadRef},
    profiles::{valid_context, valid_namespace, valid_resource_name},
    Error,
};

/// Dient als Abfrage-Parameter und als JSON-Körper.
#[derive(Deserialize)]
pub(super) struct Scope {
    context: String,
    namespace: Option<String>,
    name: Option<String>,
    pub(super) key: Option<String>,
    /// Mehrere Pod-Namen, durch Komma getrennt.
    pods: Option<String>,
    container: Option<String>,
    kind: Option<String>,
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
        if valid_context(&self.context) {
            Ok(&self.context)
        } else {
            Err(Error::invalid("Ungültiger Kontext."))
        }
    }

    pub(super) fn namespace(&self) -> Result<&str, Error> {
        match self.namespace.as_deref() {
            Some(ns) if valid_namespace(ns) => Ok(ns),
            _ => Err(Error::invalid("Ungültiger Namespace.")),
        }
    }

    pub(super) fn name(&self) -> Result<&str, Error> {
        match self.name.as_deref() {
            Some(n) if valid_resource_name(n) => Ok(n),
            _ => Err(Error::invalid("Ungültiger Name.")),
        }
    }

    pub(super) fn tail(&self, default: u32) -> u32 {
        self.tail.unwrap_or(default).min(5000)
    }

    /// Der Workload aus `kind` und `name`; die Oberfläche schickt `kind` als Kürzel wie `deploy`.
    pub(super) fn workload(&self) -> Result<WorkloadRef, Error> {
        let (context, namespace) = (self.context()?, self.namespace()?);
        let kind = self.kind.as_deref().and_then(WorkloadKind::parse).ok_or_else(|| Error::invalid("Unbekannte Art von Workload."))?;
        Ok(WorkloadRef { context: context.into(), namespace: namespace.into(), kind, name: self.name()?.into() })
    }

    fn container(&self) -> Result<Option<&str>, Error> {
        match self.container.as_deref().filter(|c| !c.is_empty()) {
            Some(c) if !valid_resource_name(c) => Err(Error::invalid("Ungültiger Container.")),
            container => Ok(container),
        }
    }

    pub(super) fn pod_container(&self) -> Result<PodContainer, Error> {
        let (context, namespace, pod, container) = (self.context()?, self.namespace()?, self.name()?, self.container()?);
        Ok(PodContainer {
            context: context.to_string(),
            namespace: namespace.to_string(),
            pod: pod.to_string(),
            container: container.map(str::to_string),
        })
    }

    pub(super) fn pod_names(&self) -> Result<Vec<String>, Error> {
        let names: Vec<String> = self.pods.as_deref().unwrap_or_default().split(',').filter(|p| !p.is_empty()).map(str::to_string).collect();
        if names.is_empty() || !names.iter().all(|n| valid_resource_name(n)) {
            return Err(Error::invalid("Ungültige Pod-Namen."));
        }
        Ok(names)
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
