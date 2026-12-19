//! What a request refers to, checked before any of it goes to `oc`.

use serde::Deserialize;

use crate::{
    actuator,
    error::checked,
    files,
    kube::{self, PodContainer, WorkloadRef},
    logs::Window,
    settings::SettingsStore,
    Error,
};

/// ocdeck starts no more pods than this on one click. The UI has the same limit (`MAX_REPLICAS`).
const MAX_REPLICAS: u32 = 50;
/// So that a request can't fetch an unlimited amount of log at once.
const MAX_TAIL: u32 = 5000;
/// `since` is for picking up after a short break. A log stream doesn't read further back than this.
const MAX_SINCE_SECS: u32 = 3600;
/// The most folders a request lists. All of them go into one `oc exec` command line.
const MAX_PATHS: usize = 64;

/// Serves as query parameters and as a JSON body. A missing name or path is empty, and the
/// methods below reject it.
#[derive(Deserialize)]
pub(super) struct Scope {
    context: String,
    #[serde(default)]
    namespace: String,
    #[serde(default)]
    name: String,
    /// A key in the Secret `name`.
    #[serde(default)]
    key: String,
    /// Several pod names, separated by commas.
    #[serde(default)]
    pods: String,
    /// Empty means the pod's default container.
    #[serde(default)]
    container: String,
    /// A workload as `oc` names it, like `deployment/orders-api`.
    #[serde(default)]
    target: String,
    replicas: Option<u32>,
    tail: Option<u32>,
    /// Logs only from this many seconds ago on (instead of `tail`).
    since: Option<u32>,
    /// Path in the container.
    #[serde(default)]
    path: String,
    /// Several paths, one per line.
    #[serde(default)]
    paths: String,
    /// Name of a logger, like `com.example` or `ROOT`.
    #[serde(default)]
    logger: String,
    /// Log level. Without it, the logger is reset.
    level: Option<String>,
    /// Logs of the run before the last restart.
    #[serde(default)]
    pub(super) previous: bool,
    pub(super) token: Option<String>,
    /// Modification time the file must still have when it is saved.
    pub(super) expect: Option<u64>,
    /// When writing, nothing may exist under the name yet.
    #[serde(default)]
    pub(super) new: bool,
    /// A folder instead of a file.
    #[serde(default)]
    pub(super) dir: bool,
    /// When deleting a folder, its contents too.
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
        checked(&self.key, |k| !k.is_empty(), "Key is missing.")
    }

    pub(super) fn replicas(&self) -> Result<u32, Error> {
        self.replicas.filter(|r| *r <= MAX_REPLICAS).ok_or_else(|| Error::invalid(format!("Give a number between 0 and {MAX_REPLICAS}.")))
    }

    pub(super) fn tail(&self, default: u32) -> u32 {
        self.tail.unwrap_or(default).min(MAX_TAIL)
    }

    /// How far back a log stream reaches. `since` if set, otherwise `tail` lines.
    pub(super) fn log_window(&self, default_tail: u32) -> Window {
        match self.since {
            Some(secs) => Window::Since(secs.clamp(1, MAX_SINCE_SECS)),
            None => Window::Tail(self.tail(default_tail)),
        }
    }

    pub(super) fn workload(&self) -> Result<WorkloadRef, Error> {
        WorkloadRef::new(&self.context, &self.namespace, &self.target)
    }

    /// The workload for a request that changes it. In a read-only cluster this is an error.
    pub(super) fn workload_to_change(&self, settings: &SettingsStore) -> Result<WorkloadRef, Error> {
        let w = self.workload()?;
        settings.ensure_writable(w.context())?;
        Ok(w)
    }

    /// The pod `name` as a whole.
    pub(super) fn pod(&self) -> Result<PodContainer, Error> {
        PodContainer::new(&self.context, &self.namespace, &self.name, None)
    }

    /// Like `pod`, for a request that changes it.
    pub(super) fn pod_to_change(&self, settings: &SettingsStore) -> Result<PodContainer, Error> {
        let pod = self.pod()?;
        settings.ensure_writable(pod.context())?;
        Ok(pod)
    }

    /// The container `container` in the pod `name`, or its default container if none is given.
    pub(super) fn pod_container(&self) -> Result<PodContainer, Error> {
        let container = Some(self.container.as_str()).filter(|c| !c.is_empty());
        PodContainer::new(&self.context, &self.namespace, &self.name, container)
    }

    /// Like `pod_container`, but the container must be named.
    pub(super) fn named_container(&self) -> Result<PodContainer, Error> {
        let target = self.pod_container()?;
        if target.container().is_none() {
            return Err(Error::invalid("Container is missing."));
        }
        Ok(target)
    }

    /// Like `pod_container`, for a request that changes something in the container.
    pub(super) fn pod_container_to_change(&self, settings: &SettingsStore) -> Result<PodContainer, Error> {
        let target = self.pod_container()?;
        settings.ensure_writable(target.context())?;
        Ok(target)
    }

    /// The pods from `pods`.
    pub(super) fn pods(&self) -> Result<Vec<PodContainer>, Error> {
        let names = self.pods.split(',').filter(|p| !p.is_empty());
        let pods = names.map(|pod| PodContainer::new(&self.context, &self.namespace, pod, None)).collect::<Result<Vec<_>, _>>()?;
        if pods.is_empty() {
            return Err(Error::invalid("Invalid pod names."));
        }
        Ok(pods)
    }

    pub(super) fn path(&self) -> Result<&str, Error> {
        checked(&self.path, files::valid_path, "Invalid path.")
    }

    /// A path where changes are allowed (not the root, without `..`).
    pub(super) fn changeable_path(&self) -> Result<&str, Error> {
        checked(&self.path, files::changeable_path, "Invalid path.")
    }

    /// The folders from `paths`. `.` stands for the container's working directory.
    pub(super) fn paths(&self) -> Result<Vec<&str>, Error> {
        let paths: Vec<&str> = self.paths.split('\n').filter(|p| !p.is_empty()).collect();
        if paths.len() > MAX_PATHS || !paths.iter().all(|p| *p == "." || files::valid_path(p)) {
            return Err(Error::invalid("Invalid path."));
        }
        Ok(paths)
    }

    pub(super) fn logger(&self) -> Result<&str, Error> {
        checked(&self.logger, actuator::valid_logger, "Invalid logger.")
    }

    pub(super) fn level(&self) -> Result<Option<&str>, Error> {
        match self.level.as_deref() {
            Some(l) if !actuator::valid_level(l) => Err(Error::invalid("Invalid log level.")),
            level => Ok(level),
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/server/scope.tests.rs"]
mod tests;
