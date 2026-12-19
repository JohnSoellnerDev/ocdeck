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
