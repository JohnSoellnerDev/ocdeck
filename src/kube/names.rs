//! Names in the cluster. Which ones are valid, and the types that can only be built from valid names.
//! `WorkloadRef` and `PodContainer` name a workload or container the way `oc` understands it, and
//! build the arguments that change it, read its logs or run something in it. What ocdeck reads about
//! a workload from the cluster (the workload itself, its pods, a container in it) is with the other
//! queries in `kube`.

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

/// Name of a pod, Service, Secret and so on.
pub fn valid_resource_name(s: &str) -> bool {
    is_dns_name(s, true)
}

pub fn valid_namespace(s: &str) -> bool {
    s.len() <= 63 && is_dns_name(s, false)
}

/// Context names can be anything. They only must never be readable as an option of `oc`.
pub fn valid_context(s: &str) -> bool {
    !s.is_empty() && s.len() <= 300 && !s.starts_with('-') && !s.chars().any(|c| c.is_control() || c.is_whitespace())
}

pub fn check_context(context: &str) -> Result<&str, Error> {
    checked(context, valid_context, "Invalid context.")
}

pub fn check_namespace(namespace: &str) -> Result<&str, Error> {
    checked(namespace, valid_namespace, "Invalid namespace.")
}

pub fn check_name(name: &str) -> Result<&str, Error> {
    checked(name, valid_resource_name, "Invalid name.")
}

/// The kinds of workload ocdeck shows and changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkloadKind {
    Deployment,
    StatefulSet,
    /// Only exists on OpenShift.
    DeploymentConfig,
}

impl WorkloadKind {
    pub(crate) const ALL: [Self; 3] = [Self::Deployment, Self::StatefulSet, Self::DeploymentConfig];

    /// The short name the UI knows the kind by. `oc` understands it too.
    fn short(self) -> &'static str {
        match self {
            Self::Deployment => "deploy",
            Self::StatefulSet => "sts",
            Self::DeploymentConfig => "dc",
        }
    }

    /// The kind in `deployment/NAME`.
    fn resource(self) -> &'static str {
        match self {
            Self::Deployment => "deployment",
            Self::StatefulSet => "statefulset",
            Self::DeploymentConfig => "deploymentconfig",
        }
    }

    /// All workloads of the kind, for `oc get`.
    pub fn plural(self) -> &'static str {
        match self {
            Self::Deployment => "deployments.apps",
            Self::StatefulSet => "statefulsets.apps",
            Self::DeploymentConfig => "deploymentconfigs.apps.openshift.io",
        }
    }

    /// The kind for a name as `oc` understands it before `/NAME`, short or long.
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.short() == name || k.resource() == name)
    }

    /// How `oc` names the workload `name` of this kind, for example `deployment/orders-api`.
    pub fn target(self, name: &str) -> String {
        format!("{}/{name}", self.resource())
    }
}

impl Serialize for WorkloadKind {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.short())
    }
}

/// Target of a forward, as `oc port-forward` takes it.
#[derive(Debug, PartialEq)]
pub enum ForwardTarget<'a> {
    Service(&'a str),
    Pod(&'a str),
    Workload(WorkloadKind, &'a str),
}

impl<'a> ForwardTarget<'a> {
    /// From `svc/NAME`, `pod/NAME` or a workload like `deploy/NAME`. `None` for anything else.
    pub fn parse(target: &'a str) -> Option<Self> {
        let (kind, name) = target.split_once('/').filter(|(_, name)| valid_resource_name(name))?;
        Some(match kind {
            "svc" | "service" => Self::Service(name),
            "pod" => Self::Pod(name),
            _ => Self::Workload(WorkloadKind::parse(kind)?, name),
        })
    }
}

/// A workload in a namespace of a cluster, with checked names. Requests, responses and files carry
/// it the way `oc` names it, as `{context, namespace, target}` with `target` like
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
    /// From `deployment/NAME` or `deploy/NAME`.
    pub fn new(context: &str, namespace: &str, target: &str) -> Result<Self, Error> {
        let (context, namespace) = (check_context(context)?, check_namespace(namespace)?);
        let Some(ForwardTarget::Workload(kind, name)) = ForwardTarget::parse(target) else {
            return Err(Error::invalid(format!("“{target}” is not a workload.")));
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

    /// How `oc` names the workload, for example `deployment/orders-api`.
    pub fn target(&self) -> String {
        self.kind.target(&self.name)
    }

    /// Key across cluster and namespace, for example for caches and remembered ports.
    pub fn key(&self) -> String {
        format!("{}|{}|{}", self.context, self.namespace, self.target())
    }

    /// The arguments for `oc VERB TARGET --namespace=… FLAGS`.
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

/// A container in a pod, with checked names. Without a container name `oc` takes the pod's default
/// container. That way it also stands for the whole pod.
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
        let container = container.map(|c| checked(c, valid_resource_name, "Invalid container.")).transpose()?;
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

    /// How `oc` names the pod, `pod/NAME`.
    pub fn target(&self) -> String {
        format!("pod/{}", self.pod)
    }

    /// The arguments for `oc exec FLAGS` that runs `command` in the container.
    pub fn exec<S: AsRef<str>>(&self, flags: &[&str], command: &[S]) -> Vec<String> {
        let (pod, container) = (self.target(), self.container_flag());
        let target = [pod.as_str()].into_iter().chain(container.as_deref()).chain(["--"]);
        let tail: Vec<&str> = target.chain(command.iter().map(AsRef::as_ref)).collect();
        Oc::in_namespace(&self.context, &self.namespace, &[&["exec"], flags].concat(), &tail)
    }

    /// The arguments for `oc logs FLAGS` of the container.
    pub fn logs(&self, flags: &[&str]) -> Vec<String> {
        let (pod, container) = (self.target(), self.container_flag());
        let tail: Vec<&str> = container.as_deref().into_iter().chain(flags.iter().copied()).chain([pod.as_str()]).collect();
        Oc::in_namespace(&self.context, &self.namespace, &["logs"], &tail)
    }

    /// `--container=NAME` if a container is named.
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
        assert_eq!(w.args(&["rollout", "restart"], &[]), ["--context=dev", "rollout", "restart", "statefulset/kafka", "--namespace=shop"]);
    }

    #[test]
    fn workloads_and_pods_are_only_built_from_valid_names() {
        let problem = |r: Result<WorkloadRef, Error>| r.unwrap_err().message;
        assert_eq!(problem(WorkloadRef::new("-x", "shop", "deploy/kafka")), "Invalid context.");
        assert_eq!(problem(WorkloadRef::new("dev", "Shop", "deploy/kafka")), "Invalid namespace.");
        assert_eq!(problem(WorkloadRef::new("dev", "shop", "svc/kafka")), "“svc/kafka” is not a workload.");
        assert_eq!(problem(WorkloadRef::new("dev", "shop", "deploy/--all")), "“deploy/--all” is not a workload.");
        // The same when read from a file or a request.
        let read = serde_json::from_value::<WorkloadRef>(json!({"context": "dev", "namespace": "shop", "target": "deploy/-x"}));
        assert!(read.unwrap_err().to_string().contains("is not a workload"));

        assert!(PodContainer::new("dev", "shop", "kafka-0", Some("broker")).is_ok());
        assert_eq!(PodContainer::new("dev", "shop", "--all", None).unwrap_err().message, "Invalid name.");
        assert_eq!(PodContainer::new("dev", "shop", "kafka-0", Some("-c")).unwrap_err().message, "Invalid container.");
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

#[cfg(test)]
mod proptests {
    use proptest::prelude::*;

    use super::*;
    use crate::strategies::{text, SHELL_SPECIAL};

    proptest! {
        /// An accepted name stays one plain word for `oc` and for a shell. It can't turn into an
        /// option, a second argument or a path.
        #[test]
        fn accepted_names_are_plain_words(s in text()) {
            for valid in [valid_resource_name, valid_namespace] {
                if valid(&s) {
                    prop_assert!(!s.is_empty() && !s.starts_with('-') && s != "." && s != "..", "{s:?}");
                    prop_assert!(!s.contains(|c: char| SHELL_SPECIAL.contains(c) || c == '/' || c.is_control()), "{s:?}");
                    prop_assert!(s.is_ascii() && s == s.to_ascii_lowercase(), "{s:?}");
                }
            }
            if valid_namespace(&s) {
                prop_assert!(s.len() <= 63 && !s.contains('.'), "{s:?}");
            }
        }

        /// Context names can hold almost anything, but never become an option or two words.
        #[test]
        fn accepted_contexts_are_one_argument(s in text()) {
            if valid_context(&s) {
                prop_assert!(!s.is_empty() && !s.starts_with('-'), "{s:?}");
                prop_assert!(!s.contains(|c: char| c.is_whitespace() || c.is_control()), "{s:?}");
            }
        }

        /// Every name the cluster hands out is accepted.
        #[test]
        fn names_from_the_cluster_are_accepted(
            label in "[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?",
            dotted in "[a-z0-9]([a-z0-9.-]{0,200}[a-z0-9])?",
        ) {
            prop_assert!(valid_namespace(&label) && valid_resource_name(&label) && valid_context(&label), "{label}");
            prop_assert!(valid_resource_name(&dotted), "{dotted}");
        }

        /// A forward target carries a name only if it is valid, whatever the text was.
        #[test]
        fn forward_targets_carry_valid_names(
            kind in "(svc|service|pod|deploy|deployment|sts|statefulset|dc|deploymentconfig|secret|x)",
            name in text(),
        ) {
            let target = format!("{kind}/{name}");
            match ForwardTarget::parse(&target) {
                Some(ForwardTarget::Service(n) | ForwardTarget::Pod(n) | ForwardTarget::Workload(_, n)) => {
                    prop_assert!(valid_resource_name(n) && n == name, "{target:?}");
                }
                None => prop_assert!(!valid_resource_name(&name) || kind == "secret" || kind == "x", "{target:?}"),
            }
        }
    }
}
