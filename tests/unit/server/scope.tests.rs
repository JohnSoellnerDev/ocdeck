use serde_json::{json, Value};

use super::*;
use crate::{disk::TempDir, ErrorKind};

fn scope(fields: Value) -> Scope {
    let mut all = json!({"context": "dev", "namespace": "shop", "name": "orders-1"});
    for (key, value) in fields.as_object().unwrap() {
        all[key] = value.clone();
    }
    serde_json::from_value(all).unwrap()
}

fn invalid<T: std::fmt::Debug>(result: Result<T, Error>) -> bool {
    matches!(result, Err(Error { kind: ErrorKind::Invalid, .. }))
}

#[test]
fn names_pass_only_when_valid() {
    let s = scope(json!({"key": "password"}));
    assert_eq!((s.context().unwrap(), s.namespace().unwrap(), s.name().unwrap()), ("dev", "shop", "orders-1"));
    assert_eq!(s.secret_key().unwrap(), "password");
    let bad = scope(json!({"context": "-o yaml", "namespace": "Shop", "name": "a b"}));
    assert!(invalid(bad.context()) && invalid(bad.namespace()) && invalid(bad.name()) && invalid(bad.secret_key()));
}

#[test]
fn numbers_stay_within_their_limits() {
    assert_eq!(scope(json!({"replicas": 0})).replicas().unwrap(), 0);
    assert_eq!(scope(json!({"replicas": MAX_REPLICAS})).replicas().unwrap(), MAX_REPLICAS);
    assert!(invalid(scope(json!({"replicas": MAX_REPLICAS + 1})).replicas()));
    assert!(invalid(scope(json!({})).replicas()));

    assert_eq!(scope(json!({})).tail(300), 300);
    assert_eq!(scope(json!({"tail": 7})).tail(300), 7);
    assert_eq!(scope(json!({"tail": 999_999})).tail(300), MAX_TAIL);
    assert!(matches!(scope(json!({"tail": 7})).log_window(300), Window::Tail(7)));
    assert!(matches!(scope(json!({"since": 0, "tail": 7})).log_window(300), Window::Since(1)));
    assert!(matches!(scope(json!({"since": 999_999})).log_window(300), Window::Since(MAX_SINCE_SECS)));
}

#[test]
fn pods_and_containers_carry_the_checked_names() {
    let whole = scope(json!({"container": "app"})).pod().unwrap();
    assert_eq!((whole.context(), whole.namespace(), whole.pod(), whole.container()), ("dev", "shop", "orders-1", None));
    let app = scope(json!({"container": "app"})).pod_container().unwrap();
    assert_eq!((app.context(), app.namespace(), app.pod(), app.container()), ("dev", "shop", "orders-1", Some("app")));
    assert_eq!(scope(json!({})).pod_container().unwrap().container(), None);
    assert!(invalid(scope(json!({})).named_container()));
    assert_eq!(scope(json!({"container": "app"})).named_container().unwrap().container(), Some("app"));
    assert!(invalid(scope(json!({"container": "a;b"})).pod_container()));

    let w = scope(json!({"target": "deployment/orders"})).workload().unwrap();
    assert_eq!((w.context(), w.namespace(), w.name(), w.target()), ("dev", "shop", "orders", "deployment/orders".to_string()));
    assert!(scope(json!({"target": "secret/orders"})).workload().is_err());
}

#[test]
fn pod_lists_need_at_least_one_valid_name() {
    let pods = scope(json!({"pods": "a-1,,b-2"})).pods().unwrap();
    assert_eq!(
        pods.iter().map(|p| (p.context(), p.namespace(), p.pod())).collect::<Vec<_>>(),
        [("dev", "shop", "a-1"), ("dev", "shop", "b-2")]
    );
    assert!(invalid(scope(json!({"pods": ""})).pods()));
    assert!(invalid(scope(json!({"pods": ",,"})).pods()));
    assert!(invalid(scope(json!({"pods": "a-1,--all"})).pods()));
}

#[test]
fn paths_must_be_absolute_and_changes_need_a_file_below_the_root() {
    assert_eq!(scope(json!({"path": "/app/config"})).path().unwrap(), "/app/config");
    assert!(invalid(scope(json!({"path": "app"})).path()));
    assert!(invalid(scope(json!({"path": "/a\nb"})).path()));
    assert_eq!(scope(json!({"path": "/app/x.yaml"})).changeable_path().unwrap(), "/app/x.yaml");
    for path in ["/", "/app/../etc/passwd", "/app/", "app"] {
        assert!(invalid(scope(json!({"path": path})).changeable_path()), "{path}");
    }
}

#[test]
fn folder_lists_are_limited() {
    assert_eq!(scope(json!({"paths": ".\n/app\n\n/tmp"})).paths().unwrap(), [".", "/app", "/tmp"]);
    assert_eq!(scope(json!({})).paths().unwrap(), Vec::<&str>::new());
    assert!(invalid(scope(json!({"paths": "/app\nrelative"})).paths()));
    assert!(invalid(scope(json!({"paths": ".."})).paths()));
    let at_limit = vec!["/a"; MAX_PATHS].join("\n");
    assert_eq!(scope(json!({"paths": at_limit})).paths().unwrap().len(), MAX_PATHS);
    let over = vec!["/a"; MAX_PATHS + 1].join("\n");
    assert!(invalid(scope(json!({"paths": over})).paths()));
}

#[test]
fn loggers_and_levels_are_checked() {
    let s = scope(json!({"logger": "com.example", "level": "DEBUG"}));
    assert_eq!((s.logger().unwrap(), s.level().unwrap()), ("com.example", Some("DEBUG")));
    assert_eq!(scope(json!({"logger": "ROOT"})).level().unwrap(), None);
    assert!(invalid(scope(json!({"logger": "../health"})).logger()));
    assert!(invalid(scope(json!({"level": "LOUD"})).level()));
}

#[test]
fn changes_in_a_read_only_cluster_are_refused() {
    let dir = TempDir::new("scope");
    let settings = SettingsStore::load(&dir).unwrap();
    settings.update(|s| s.prefs.protected_contexts.push("prod".into())).unwrap();
    let protected = |e: Error| e.kind == ErrorKind::Protected;

    let dev = scope(json!({"target": "deployment/orders", "container": "app"}));
    assert_eq!(dev.workload_to_change(&settings).unwrap().context(), "dev");
    assert_eq!(dev.pod_to_change(&settings).unwrap().pod(), "orders-1");
    assert_eq!(dev.pod_container_to_change(&settings).unwrap().container(), Some("app"));

    let prod = scope(json!({"context": "prod", "target": "deployment/orders"}));
    assert!(prod.workload_to_change(&settings).is_err_and(protected));
    assert!(prod.pod_to_change(&settings).is_err_and(protected));
    assert!(prod.pod_container_to_change(&settings).is_err_and(protected));
}
