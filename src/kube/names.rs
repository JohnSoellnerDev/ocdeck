//! Namen im Cluster: welche gültig sind, und die Typen, die nur aus gültigen Namen entstehen.
//! `WorkloadRef` und `PodContainer` nennen einen Workload oder Container so, wie `oc` ihn versteht,
//! und bauen die Argumente, die ihn ändern, seine Logs lesen oder in ihm etwas ausführen. Was ocdeck
//! über einen Workload aus dem Cluster liest (ihn selbst, seine Pods, einen Container darin), steht
//! bei den übrigen Abrufen in `kube`.

use serde::{Deserialize, Serialize, Serializer};

use crate::{error::checked, oc::Oc, Error};

fn is_dns_name(s: &str, allow_dots: bool) -> bool {
    let edge = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit();
    !s.is_empty()
        && s.len() <= 253
        && s.starts_with(edge)
        && s.ends_with(edge)
        && s.chars().all(|c| edge(c) || c == '-' || (allow_dots && c == '.'))
}

/// Name eines Pods, Service, Secrets usw.
pub fn valid_resource_name(s: &str) -> bool {
    is_dns_name(s, true)
}

pub fn valid_namespace(s: &str) -> bool {
    s.len() <= 63 && is_dns_name(s, false)
}

/// Kontextnamen sind frei wählbar; wichtig ist nur, dass sie nie als Option von `oc` gelesen werden können.
pub fn valid_context(s: &str) -> bool {
    !s.is_empty() && s.len() <= 300 && !s.starts_with('-') && !s.chars().any(|c| c.is_control() || c.is_whitespace())
}

pub fn check_context(context: &str) -> Result<&str, Error> {
    checked(context, valid_context, "Ungültiger Kontext.")
}

pub fn check_namespace(namespace: &str) -> Result<&str, Error> {
    checked(namespace, valid_namespace, "Ungültiger Namespace.")
}

pub fn check_name(name: &str) -> Result<&str, Error> {
    checked(name, valid_resource_name, "Ungültiger Name.")
}

/// Die Arten von Workload, die ocdeck zeigt und ändert.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkloadKind {
    Deployment,
    StatefulSet,
    /// Gibt es nur auf OpenShift.
    DeploymentConfig,
}

impl WorkloadKind {
    const ALL: [Self; 3] = [Self::Deployment, Self::StatefulSet, Self::DeploymentConfig];

    /// Das Kürzel, unter dem die Oberfläche die Art kennt; `oc` versteht es auch.
    fn short(self) -> &'static str {
        match self {
            Self::Deployment => "deploy",
            Self::StatefulSet => "sts",
            Self::DeploymentConfig => "dc",
        }
    }

    /// Die Art in `deployment/NAME`.
    fn resource(self) -> &'static str {
        match self {
            Self::Deployment => "deployment",
            Self::StatefulSet => "statefulset",
            Self::DeploymentConfig => "deploymentconfig",
        }
    }

    /// Alle Workloads der Art, für `oc get`.
    pub fn plural(self) -> &'static str {
        match self {
            Self::Deployment => "deployments.apps",
            Self::StatefulSet => "statefulsets.apps",
            Self::DeploymentConfig => "deploymentconfigs.apps.openshift.io",
        }
    }

    /// Die Art zu einem Namen, wie `oc` ihn vor `/NAME` versteht, kurz oder lang.
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.short() == name || k.resource() == name)
    }

    /// So nennt `oc` den Workload `name` dieser Art, etwa `deployment/orders-api`.
    pub fn target(self, name: &str) -> String {
        format!("{}/{name}", self.resource())
    }
}

impl Serialize for WorkloadKind {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.short())
    }
}

/// Ziel eines Forwards, wie `oc port-forward` es nimmt.
#[derive(Debug, PartialEq)]
pub enum ForwardTarget<'a> {
    Service(&'a str),
    Pod(&'a str),
    Workload(WorkloadKind, &'a str),
}

impl<'a> ForwardTarget<'a> {
    /// Aus `svc/NAME`, `pod/NAME` oder einem Workload wie `deploy/NAME`; `None` für alles andere.
    pub fn parse(target: &'a str) -> Option<Self> {
        let (kind, name) = target.split_once('/').filter(|(_, name)| valid_resource_name(name))?;
        Some(match kind {
            "svc" | "service" => Self::Service(name),
            "pod" => Self::Pod(name),
            _ => Self::Workload(WorkloadKind::parse(kind)?, name),
        })
    }
}

/// Ein Workload in einem Namespace eines Clusters, mit geprüften Namen. In Anfragen, Antworten und
/// Dateien steht er so, wie `oc` ihn nennt: `{context, namespace, target}`, `target` etwa
/// `deployment/orders-api`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(into = "WorkloadTarget", try_from = "WorkloadTarget")]
pub struct WorkloadRef {
    context: String,
    namespace: String,
    kind: WorkloadKind,
    name: String,
}

impl WorkloadRef {
    /// Aus `deployment/NAME` oder `deploy/NAME`.
    pub fn new(context: &str, namespace: &str, target: &str) -> Result<Self, Error> {
        let (context, namespace) = (check_context(context)?, check_namespace(namespace)?);
        let Some(ForwardTarget::Workload(kind, name)) = ForwardTarget::parse(target) else {
            return Err(Error::invalid(format!("„{target}“ ist kein Workload.")));
        };
        Ok(Self { context: context.into(), namespace: namespace.into(), kind, name: name.into() })
    }

    pub fn context(&self) -> &str {
        &self.context
    }

    pub fn namespace(&self) -> &str {
        &self.namespace
    }

    pub fn kind(&self) -> WorkloadKind {
        self.kind
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// So nennt `oc` den Workload, etwa `deployment/orders-api`.
    pub fn target(&self) -> String {
        self.kind.target(&self.name)
    }

    /// Kennung über Cluster und Namespace hinweg, etwa für Zwischenspeicher und gemerkte Ports.
    pub fn key(&self) -> String {
        format!("{}|{}|{}", self.context, self.namespace, self.target())
    }

    /// Die Argumente für `oc VERB TARGET --namespace=… FLAGS`.
    pub fn args(&self, verb: &[&str], flags: &[&str]) -> Vec<String> {
        let target = self.target();
        Oc::in_namespace(&self.context, &self.namespace, &[verb, &[target.as_str()]].concat(), flags)
    }
}

#[derive(Serialize, Deserialize)]
struct WorkloadTarget {
    context: String,
    namespace: String,
    target: String,
}

impl From<WorkloadRef> for WorkloadTarget {
    fn from(w: WorkloadRef) -> Self {
        Self { target: w.target(), context: w.context, namespace: w.namespace }
    }
}

impl TryFrom<WorkloadTarget> for WorkloadRef {
    type Error = String;

    fn try_from(w: WorkloadTarget) -> Result<Self, String> {
        Self::new(&w.context, &w.namespace, &w.target).map_err(|e| e.message)
    }
}

/// Ein Container in einem Pod, mit geprüften Namen. Ohne Containernamen nimmt `oc` den
/// Standard-Container des Pods; so steht er auch für den ganzen Pod.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PodContainer {
    context: String,
    namespace: String,
    pod: String,
    container: Option<String>,
}

impl PodContainer {
    pub fn new(context: &str, namespace: &str, pod: &str, container: Option<&str>) -> Result<Self, Error> {
        let (context, namespace, pod) = (check_context(context)?, check_namespace(namespace)?, check_name(pod)?);
        let container = container.map(|c| checked(c, valid_resource_name, "Ungültiger Container.")).transpose()?;
        Ok(Self { context: context.into(), namespace: namespace.into(), pod: pod.into(), container: container.map(str::to_string) })
    }

    pub fn context(&self) -> &str {
        &self.context
    }

    pub fn namespace(&self) -> &str {
        &self.namespace
    }

    pub fn pod(&self) -> &str {
        &self.pod
    }

    pub fn container(&self) -> Option<&str> {
        self.container.as_deref()
    }

    /// So nennt `oc` den Pod: `pod/NAME`.
    pub fn target(&self) -> String {
        format!("pod/{}", self.pod)
    }

    /// Die Argumente für `oc exec FLAGS`, das `command` im Container ausführt.
    pub fn exec<S: AsRef<str>>(&self, flags: &[&str], command: &[S]) -> Vec<String> {
        let (pod, container) = (self.target(), self.container_flag());
        let target = [pod.as_str()].into_iter().chain(container.as_deref()).chain(["--"]);
        let tail: Vec<&str> = target.chain(command.iter().map(AsRef::as_ref)).collect();
        Oc::in_namespace(&self.context, &self.namespace, &[&["exec"], flags].concat(), &tail)
    }

    /// Die Argumente für `oc logs FLAGS` des Containers.
    pub fn logs(&self, flags: &[&str]) -> Vec<String> {
        let (pod, container) = (self.target(), self.container_flag());
        let tail: Vec<&str> = container.as_deref().into_iter().chain(flags.iter().copied()).chain([pod.as_str()]).collect();
        Oc::in_namespace(&self.context, &self.namespace, &["logs"], &tail)
    }

    /// `--container=NAME`, falls ein Container genannt ist.
    fn container_flag(&self) -> Option<String> {
        self.container.as_ref().map(|c| format!("--container={c}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn names_never_look_like_an_option() {
        assert_eq!(ForwardTarget::parse("svc/postgres"), Some(ForwardTarget::Service("postgres")));
        assert_eq!(ForwardTarget::parse("deploy/payment-api"), Some(ForwardTarget::Workload(WorkloadKind::Deployment, "payment-api")));
        assert_eq!(ForwardTarget::parse("statefulset/kafka"), Some(ForwardTarget::Workload(WorkloadKind::StatefulSet, "kafka")));
        assert_eq!(ForwardTarget::parse("pod/payment-api-7c9d8b6f4-x2kqp"), Some(ForwardTarget::Pod("payment-api-7c9d8b6f4-x2kqp")));
        for bad in ["postgres", "svc/", "--kubeconfig=/etc/passwd", "svc/-x", "svc/Postgres", "secret/postgres"] {
            assert_eq!(ForwardTarget::parse(bad), None, "{bad}");
        }
        assert!(valid_namespace("payments-dev"));
        assert!(!valid_namespace("-n"));
        assert!(!valid_namespace("a.b"));
        assert!(valid_context("payments-dev/api-dev-example:6443/kube:admin"));
        assert!(!valid_context("--context"));
        assert!(!valid_context("a b"));
    }

    #[test]
    fn a_workload_is_named_like_oc_names_it() {
        let w = WorkloadRef::new("dev", "shop", "statefulset/kafka").unwrap();
        assert_eq!((w.kind(), w.name()), (WorkloadKind::StatefulSet, "kafka"));
        assert_eq!((w.target(), w.key()), ("statefulset/kafka".to_string(), "dev|shop|statefulset/kafka".to_string()));
        assert_eq!(serde_json::to_value(&w).unwrap(), json!({"context": "dev", "namespace": "shop", "target": "statefulset/kafka"}));
        assert_eq!(serde_json::to_value(WorkloadKind::DeploymentConfig).unwrap(), json!("dc"));
        assert_eq!(WorkloadRef::new("dev", "shop", "deploy/kafka").unwrap().target(), "deployment/kafka");
        assert_eq!(
            w.args(&["rollout", "restart"], &[]),
            ["--context=dev", "rollout", "restart", "statefulset/kafka", "--namespace=shop"]
        );
    }

    #[test]
    fn workloads_and_pods_are_only_built_from_valid_names() {
        let problem = |r: Result<WorkloadRef, Error>| r.unwrap_err().message;
        assert_eq!(problem(WorkloadRef::new("-x", "shop", "deploy/kafka")), "Ungültiger Kontext.");
        assert_eq!(problem(WorkloadRef::new("dev", "Shop", "deploy/kafka")), "Ungültiger Namespace.");
        assert_eq!(problem(WorkloadRef::new("dev", "shop", "svc/kafka")), "„svc/kafka“ ist kein Workload.");
        assert_eq!(problem(WorkloadRef::new("dev", "shop", "deploy/--all")), "„deploy/--all“ ist kein Workload.");
        // So auch aus einer Datei oder einer Anfrage.
        let read = serde_json::from_value::<WorkloadRef>(json!({"context": "dev", "namespace": "shop", "target": "deploy/-x"}));
        assert!(read.unwrap_err().to_string().contains("ist kein Workload"));

        assert!(PodContainer::new("dev", "shop", "kafka-0", Some("broker")).is_ok());
        assert_eq!(PodContainer::new("dev", "shop", "--all", None).unwrap_err().message, "Ungültiger Name.");
        assert_eq!(PodContainer::new("dev", "shop", "kafka-0", Some("-c")).unwrap_err().message, "Ungültiger Container.");
    }

    #[test]
    fn exec_names_pod_and_container_before_the_command() {
        let target = PodContainer::new("dev", "payments-dev", "payment-api-1", Some("app")).unwrap();
        assert_eq!(
            target.exec(&["--stdin", "--tty"], &["sh"]),
            ["--context=dev", "exec", "--stdin", "--tty", "--namespace=payments-dev", "pod/payment-api-1", "--container=app", "--", "sh"]
        );
        assert_eq!(
            target.logs(&["--tail=20"]),
            ["--context=dev", "logs", "--namespace=payments-dev", "--container=app", "--tail=20", "pod/payment-api-1"]
        );
        let pod = PodContainer::new("dev", "payments-dev", "payment-api-1", None).unwrap();
        assert_eq!(pod.exec(&[], &["sh"]), ["--context=dev", "exec", "--namespace=payments-dev", "pod/payment-api-1", "--", "sh"]);
    }
}
