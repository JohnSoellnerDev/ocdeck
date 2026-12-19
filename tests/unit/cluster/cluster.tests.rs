use super::*;
use serde_json::json;

#[test]
fn contexts_carry_server_and_mark_the_current_one() {
    let cfg = json!({
        "current-context": "payments-dev/api-dev:6443/me",
        "clusters": [{"name": "api-dev:6443", "cluster": {"server": "https://api.dev.example.internal:6443"}}],
        "contexts": [
            {"name": "old", "context": {"cluster": "gone", "user": "x"}},
            {"name": "payments-dev/api-dev:6443/me",
             "context": {"cluster": "api-dev:6443", "user": "me/api-dev:6443", "namespace": "payments-dev"}}
        ]
    });
    let ctx = parse_contexts(&cfg);
    assert_eq!(ctx.len(), 2);
    assert!(ctx[0].current);
    assert_eq!(ctx[0].server, "https://api.dev.example.internal:6443");
    assert_eq!(ctx[0].namespace.as_deref(), Some("payments-dev"));
    assert_eq!(ctx[1].server, "");
}

#[test]
fn an_empty_kubeconfig_has_no_contexts() {
    let cfg = json!({"clusters": null, "contexts": null, "current-context": ""});
    assert!(parse_contexts(&cfg).is_empty());
}

#[test]
fn namespaces_come_as_sorted_names() {
    let projects = json!({"items": [{"kind": "Project", "metadata": {"name": "payments-test"}}, {"kind": "Project", "metadata": {"name": "orders-dev"}}]});
    assert_eq!(parse_namespaces(&projects), ["orders-dev", "payments-test"]);
}

#[test]
fn workloads_report_replicas_and_images() {
    let json = json!({"items": [{"metadata": {"name": "payment-api"}, "spec": {"replicas": 2,
        "template": {"spec": {"containers": [{"image": "registry.example/payment-api:1.42.0"}]}}},
        "status": {"readyReplicas": 1}}]});
    let w = parse_workloads(&json, WorkloadKind::Deployment).remove(0);
    assert_eq!((w.kind, w.replicas, w.ready), (WorkloadKind::Deployment, 2, 1));
    assert_eq!(serde_json::to_value(&w).unwrap()["kind"], "deploy");
    assert_eq!(w.target, "deployment/payment-api");
    assert_eq!(w.images, vec!["registry.example/payment-api:1.42.0"]);
}
