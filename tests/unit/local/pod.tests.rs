use std::collections::{BTreeSet, HashMap};

use serde_json::json;

use super::*;
use crate::local::tests::{b64, fixture, plan_of, with_env};

#[test]
fn expansion_follows_kubernetes() {
    let defined = BTreeMap::from([
        ("A".to_string(), Var::new("A", "1", Origin::Workload)),
        ("S".to_string(), Var::new("S", "secret", Origin::Secret { name: "s".into() })),
    ]);
    assert_eq!(expand("$(A)-$(B)-$$(A)-$$-$x-$(", &defined), ("1-$(B)-$(A)-$-$x-$(".to_string(), false));
    // What puts in a secret variable is secret itself. `$$(S)` puts in nothing.
    assert_eq!(expand("pw=$(S)", &defined), ("pw=secret".to_string(), true));
    assert_eq!(expand("$$(S)", &defined), ("$(S)".to_string(), false));
}

#[test]
fn quantities_read_like_kubernetes() {
    assert_eq!(quantity("1500m"), Some(1.5));
    assert_eq!(quantity("2Gi"), Some(2147483648.0));
}

#[test]
fn configmaps_and_secrets_the_plan_lacks_are_missing() {
    let p = plan_of(&fixture().workload, &HashMap::new());
    let names = |list: &[&str]| list.iter().map(|n| n.to_string()).collect::<BTreeSet<_>>();
    assert_eq!(p.missing.configmaps, names(&["checkout-config", "checkout-files", "missing-optional"]));
    assert_eq!(p.missing.secrets, names(&["certs", "checkout-secrets", "db"]));
}

#[test]
fn a_projected_volume_notes_a_source_it_lacks() {
    let mut workload = with_env(json!([]));
    let spec = &mut workload["spec"]["template"]["spec"];
    spec["containers"][0]["volumeMounts"] = json!([{"name": "all", "mountPath": "/all"}]);
    spec["volumes"] = json!([{"name": "all", "projected": {"sources": [
        {"configMap": {"name": "extra"}},
        {"configMap": {"name": "maybe", "optional": true}},
        {"secret": {"name": "present"}},
        {"serviceAccountToken": {"path": "token"}}
    ]}}]);
    let secrets = HashMap::from([("present".to_string(), json!({"data": {"x": b64("1")}}))]);
    let p = plan_of(&workload, &secrets);
    assert_eq!(p.files.iter().map(|f| f.pod_path.as_str()).collect::<Vec<_>>(), vec!["/all/x"]);
    // An optional source may be missing.
    let notes: Vec<&str> = p.notes.iter().filter(|n| n.about == "/all").map(|n| n.text.as_str()).collect();
    assert_eq!(notes, vec!["ConfigMap extra is missing or can't be read"]);
    assert!(p.missing.configmaps.contains("extra") && p.missing.secrets.is_empty());
}
