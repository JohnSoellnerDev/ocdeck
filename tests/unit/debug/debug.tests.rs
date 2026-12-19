use std::sync::{Arc, Mutex};

use super::*;
use crate::{events::Event, oc::FakeReply};

fn container(env: Value) -> Value {
    json!({"name": "app", "env": env})
}

#[test]
fn the_agent_is_added_and_removed_without_touching_other_options() {
    let none = tool_options(&container(json!([{"name": "OTHER", "value": "x"}])));
    assert_eq!(none, ToolOptions::Unset);
    assert_eq!(with_agent(&none).unwrap().as_deref(), Some(AGENT));

    let heap = tool_options(&container(json!([{"name": "JAVA_TOOL_OPTIONS", "value": "-Xmx512m "}])));
    let on = with_agent(&heap).unwrap().unwrap();
    assert_eq!(on, format!("-Xmx512m {AGENT}"));
    assert_eq!(without_agent(&ToolOptions::Value(on.clone())), Some(Some("-Xmx512m".into())));
    assert_eq!(with_agent(&ToolOptions::Value(on)).unwrap(), None);

    assert_eq!(without_agent(&ToolOptions::Value(AGENT.into())), Some(None));
    assert_eq!(without_agent(&ToolOptions::Value("-Xmx1g".into())), None);
    assert_eq!(without_agent(&ToolOptions::Unset), None);
    assert!(AGENT.ends_with(&format!("address=127.0.0.1:{REMOTE_PORT}")));
}

#[test]
fn the_agent_of_0_6_0_is_recognized_and_replaced() {
    let old = ToolOptions::Value(format!("-Xmx512m {OLD_AGENT}"));
    assert!(has_agent(&container(json!([{"name": "JAVA_TOOL_OPTIONS", "value": OLD_AGENT}]))));
    assert_eq!(with_agent(&old).unwrap(), Some(format!("-Xmx512m {AGENT}")));
    assert_eq!(without_agent(&old), Some(Some("-Xmx512m".into())));
}

fn workload(replicas: u64, container: Value, annotations: Value) -> Value {
    json!({"metadata": {"annotations": annotations}, "spec": {"replicas": replicas, "template": {"spec": {"containers": [container]}}}})
}

#[test]
fn starting_takes_out_the_probes_goes_to_one_pod_and_remembers_the_rest() {
    let liveness = json!({"httpGet": {"path": "/actuator/health", "port": 8081}, "periodSeconds": 10});
    let app = json!({"name": "app", "livenessProbe": liveness, "readinessProbe": {"tcpSocket": {"port": 8080}}});
    let w = workload(3, app.clone(), json!({}));
    let patch = start_patch(&w, &app, Some(AGENT));
    let c = &patch["spec"]["template"]["spec"]["containers"][0];
    assert_eq!(c["name"], "app");
    assert_eq!(c["env"], json!([{"name": VAR, "value": AGENT, "valueFrom": null}]));
    // null deletes in a strategic merge. The readiness probe stays.
    assert!(c["livenessProbe"].is_null() && c.get("livenessProbe").is_some() && c.get("readinessProbe").is_none());
    assert_eq!(patch["spec"]["replicas"], 1);
    let marked = workload(1, app.clone(), patch["metadata"]["annotations"].clone());
    let old = Before::of(&marked).unwrap();
    assert_eq!(old, Before { container: "app".into(), replicas: Some(3), probes: BTreeMap::from([("livenessProbe".into(), liveness)]) });

    // Turned on once more. The annotation with the first state stays.
    let again = start_patch(&marked, &app, None);
    assert!(again.get("metadata").is_none() && again["spec"].get("replicas").is_none());
    assert!(again["spec"]["template"]["spec"]["containers"][0].get("env").is_none());
}

#[test]
fn stopping_restores_what_was_there() {
    let liveness = json!({"tcpSocket": {"port": 8080}});
    let app = json!({"name": "app", "livenessProbe": liveness});
    let start = start_patch(&workload(2, app.clone(), json!({})), &app, Some(&format!("-Xmx1g {AGENT}")));
    let debugging = json!({"name": "app", "env": [{"name": VAR, "value": format!("-Xmx1g {AGENT}")}]});
    let w = workload(1, debugging, start["metadata"]["annotations"].clone());
    let patch = stop_patch(&w).unwrap();
    let c = &patch["spec"]["template"]["spec"]["containers"][0];
    assert_eq!(c["env"], json!([{"name": VAR, "value": "-Xmx1g", "valueFrom": null}]));
    assert_eq!(c["livenessProbe"], liveness);
    // There was no startup probe before. One set in the meantime is removed again.
    assert!(c["startupProbe"].is_null() && c.get("startupProbe").is_some());
    assert_eq!(patch["spec"]["replicas"], 2);
    assert!(patch["metadata"]["annotations"][Before::KEY].is_null());

    // If someone has set another probe in the meantime, the old one replaces it completely instead
    // of merging with it.
    let other = json!({"httpGet": {"path": "/health", "port": 8081}});
    let changed = workload(
        1,
        json!({"name": "app", "env": [{"name": VAR, "value": AGENT}], "livenessProbe": other}),
        start["metadata"]["annotations"].clone(),
    );
    let c = &stop_patch(&changed).unwrap()["spec"]["template"]["spec"]["containers"][0];
    assert_eq!(c["livenessProbe"], json!({"tcpSocket": {"port": 8080}, "$patch": "replace"}));

    // Only the agent was in the variable, so the variable goes completely.
    let alone = workload(1, json!({"name": "app", "env": [{"name": VAR, "value": AGENT}]}), start["metadata"]["annotations"].clone());
    assert_eq!(stop_patch(&alone).unwrap()["spec"]["template"]["spec"]["containers"][0]["env"], json!([{"name": VAR, "$patch": "delete"}]));
    // Turned on by 0.6.0, without an annotation. Only the agent comes out.
    let legacy = workload(1, json!({"name": "app", "env": [{"name": VAR, "value": OLD_AGENT}]}), json!({}));
    let p = stop_patch(&legacy).unwrap();
    assert!(p.get("metadata").is_none() && p["spec"].get("replicas").is_none());
    // Nothing from ocdeck there, so nothing to do.
    assert_eq!(stop_patch(&workload(1, json!({"name": "app"}), json!({}))), None);

    // The remembered container has a different name by now. The one with the agent counts.
    let marks = start["metadata"]["annotations"].clone();
    let renamed = workload(1, json!({"name": "api", "env": [{"name": VAR, "value": AGENT}]}), marks.clone());
    let p = stop_patch(&renamed).unwrap();
    assert_eq!(
        p["spec"]["template"]["spec"]["containers"][0],
        json!({"name": "api", "env": [{"name": VAR, "$patch": "delete"}], "livenessProbe": liveness, "startupProbe": null})
    );
    assert_eq!(p["spec"]["replicas"], 2);
    // That one is gone too. The pod count and the annotation still come back.
    let gone = workload(1, json!({"name": "api"}), marks);
    assert_eq!(stop_patch(&gone).unwrap(), json!({"metadata": {"annotations": {Before::KEY: null}}, "spec": {"replicas": 2}}));
}

#[test]
fn foreign_settings_are_left_alone() {
    let from_map =
        tool_options(&container(json!([{"name": "JAVA_TOOL_OPTIONS", "valueFrom": {"configMapKeyRef": {"name": "jvm", "key": "opts"}}}])));
    assert_eq!(from_map, ToolOptions::FromSource);
    assert!(with_agent(&from_map).is_err());
    let other_agent = ToolOptions::Value("-agentlib:jdwp=transport=dt_socket,server=y,address=*:8000".into());
    assert!(with_agent(&other_agent).is_err());
    assert!(!has_agent(&container(json!([{"name": "JAVA_TOOL_OPTIONS", "value": "-agentlib:jdwp=transport=dt_socket,address=*:5005"}]))));
}

/// An `oc` that returns the workload like `first` on the first read and like `then` after that,
/// has a ready pod without `JAVA_TOOL_OPTIONS` and records every call in `calls`.
fn cluster(first: Value, then: Value, calls: Arc<Mutex<Vec<Vec<String>>>>) -> Oc {
    let reads = Mutex::new(0);
    Oc::fake(tokio::sync::broadcast::channel(64).0, move |args| {
        calls.lock().unwrap().push(args.to_vec());
        let has = |a: &str| args.iter().any(|x| x == a);
        if has("deployment/orders-api") && has("get") {
            let mut n = reads.lock().unwrap();
            *n += 1;
            return FakeReply::json(if *n == 1 { &first } else { &then });
        }
        if has("pods") && has("get") {
            let pod = json!({"metadata": {"name": "orders-api-1"}, "status": {"phase": "Running", "conditions": [{"type": "Ready", "status": "True"}]}});
            return FakeReply::json(&json!({"items": [pod]}));
        }
        if has("exec") {
            return FakeReply::err(1, "command terminated with exit code 1");
        }
        if has("patch") {
            return FakeReply::ok("deployment.apps/orders-api patched");
        }
        FakeReply::err(1, format!("unexpected: {args:?}"))
    })
}

fn deployed(replicas: u64, annotations: Value) -> Value {
    json!({"metadata": {"name": "orders-api", "annotations": annotations}, "spec": {"replicas": replicas,
        "selector": {"matchLabels": {"app": "orders-api"}},
        "template": {"spec": {"containers": [{"name": "app", "livenessProbe": {"tcpSocket": {"port": 8080}}}]}}}})
}

fn patches(calls: &Mutex<Vec<Vec<String>>>) -> Vec<Value> {
    let calls = calls.lock().unwrap();
    calls.iter().filter(|a| a.iter().any(|x| x == "patch")).map(|a| serde_json::from_str(a.last().unwrap()).unwrap()).collect()
}

#[tokio::test]
async fn enabling_builds_the_patch_from_the_workload_read_after_the_slow_checks() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let oc = cluster(deployed(2, json!({})), deployed(5, json!({})), calls.clone());
    let w = WorkloadRef::new("dev", "shop", "deployment/orders-api").unwrap();
    enable(&oc, &w).await.unwrap();
    assert!(calls.lock().unwrap().iter().any(|a| a.iter().any(|x| x == "printenv")), "asks the pod for JAVA_TOOL_OPTIONS");
    let patches = patches(&calls);
    assert_eq!(patches.len(), 1);
    let marked = json!({"metadata": {"annotations": patches[0]["metadata"]["annotations"].clone()}});
    assert_eq!(Before::of(&marked).unwrap().replicas, Some(5), "not the state from the first read (2)");
    assert_eq!(patches[0]["spec"]["replicas"], 1);
}

#[tokio::test]
async fn a_redirect_that_starts_during_the_checks_stops_the_debugger() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let redirected = deployed(1, json!({rework::REDIRECT: r#"{"user":"ben","since":1}"#}));
    let oc = cluster(deployed(2, json!({})), redirected, calls.clone());
    let w = WorkloadRef::new("dev", "shop", "deployment/orders-api").unwrap();
    let e = enable(&oc, &w).await.unwrap_err();
    assert!(e.message.contains("is running on a machine right now"), "{}", e.message);
    assert!(patches(&calls).is_empty());
}

/// Everything for `start` and `stop`. Sessions, forwards and settings in `dir`, and their
/// `Event`s in `seen`.
struct Deck {
    oc: Arc<Oc>,
    sessions: Sessions,
    forwards: ForwardManager,
    settings: SettingsStore,
    seen: tokio::sync::broadcast::Receiver<Event>,
    _dir: crate::disk::TempDir,
}

impl Deck {
    fn new(dir: crate::disk::TempDir, handler: impl Fn(&[String]) -> FakeReply + Send + Sync + 'static) -> Self {
        let (events, seen) = tokio::sync::broadcast::channel(256);
        let oc = Arc::new(Oc::fake(events.clone(), handler));
        let forwards = ForwardManager::new(oc.clone(), events.clone());
        let settings = SettingsStore::load(&dir).unwrap();
        Self { oc, sessions: Sessions::new(events), forwards, settings, seen, _dir: dir }
    }

    async fn start(&self, w: &WorkloadRef) -> Result<Session, Error> {
        start(&self.oc, &self.sessions, &self.forwards, &self.settings, w).await
    }

    /// How often `Event::Debug` came since last time.
    fn announced(&mut self) -> usize {
        std::iter::from_fn(|| self.seen.try_recv().ok()).filter(|e| matches!(e, Event::Debug)).count()
    }
}

fn orders() -> WorkloadRef {
    WorkloadRef::new("dev", "shop", "deployment/orders-api").unwrap()
}

#[tokio::test]
async fn without_a_free_ide_port_the_workload_stays_untouched() {
    let deck = Deck::new(crate::disk::TempDir::new("debug-full"), |args| FakeReply::err(1, format!("unexpected: {args:?}")));
    // Other workloads have already remembered all 100 ports from 5005 on.
    deck.settings.update(|s| s.debug_ports.extend((0..100).map(|i| (format!("w{i}"), 5005 + i)))).unwrap();
    let e = deck.start(&orders()).await.unwrap_err();
    assert_eq!(e.message, "Too many debug sessions.");
    assert!(deck.oc.history().is_empty(), "no call to oc");
    assert!(deck.sessions.list().is_empty());
}

#[tokio::test]
async fn when_the_settings_cannot_be_written_the_workload_stays_untouched() {
    let dir = crate::disk::TempDir::new("debug-readonly");
    // A folder is where the settings want to write the file next to them.
    std::fs::create_dir(dir.join("settings.json.ocdeck-tmp")).unwrap();
    let deck = Deck::new(dir, |args| FakeReply::err(1, format!("unexpected: {args:?}")));
    assert!(deck.start(&orders()).await.is_err());
    assert!(deck.oc.history().is_empty(), "no call to oc");
    assert!(deck.sessions.list().is_empty());
}

#[tokio::test]
async fn when_enabling_fails_no_session_opens_and_no_port_is_remembered() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let redirected = deployed(1, json!({rework::REDIRECT: r#"{"user":"ben","since":1}"#}));
    let oc_calls = calls.clone();
    let mut deck = Deck::new(crate::disk::TempDir::new("debug-redirected"), move |args| {
        oc_calls.lock().unwrap().push(args.to_vec());
        if args.iter().any(|a| a == "get") {
            return FakeReply::json(&redirected);
        }
        FakeReply::err(1, format!("unexpected: {args:?}"))
    });
    let w = orders();
    let e = deck.start(&w).await.unwrap_err();
    assert!(e.message.contains("is running on a machine right now"), "{}", e.message);
    assert!(patches(&calls).is_empty());
    assert!(deck.sessions.list().is_empty());
    assert_eq!(deck.announced(), 0);
    assert_eq!(deck.settings.get().debug_ports.get(&w.key()), None);

    // A port ocdeck remembered before stays.
    deck.settings.update(|s| _ = s.debug_ports.insert(w.key(), 5010)).unwrap();
    assert!(deck.start(&w).await.is_err());
    assert_eq!(deck.settings.get().debug_ports.get(&w.key()), Some(&5010));
}

#[tokio::test]
async fn a_failed_start_gives_the_previous_ide_port_back() {
    let redirected = deployed(1, json!({rework::REDIRECT: r#"{"user":"ben","since":1}"#}));
    let deck = Deck::new(crate::disk::TempDir::new("debug-previous-port"), move |args| {
        if args.iter().any(|a| a == "get") {
            return FakeReply::json(&redirected);
        }
        FakeReply::err(1, format!("unexpected: {args:?}"))
    });
    let (w, other) = (orders(), WorkloadRef::new("dev", "shop", "deployment/billing").unwrap());
    // The session of another workload has the remembered port 5010 right now.
    deck.settings.update(|s| s.debug_ports.extend([(w.key(), 5010), (other.key(), 5010)])).unwrap();
    assert_eq!(deck.sessions.connect(&deck.forwards, &deck.settings, &other).unwrap().port, 5010);

    assert!(deck.start(&w).await.is_err());
    assert_eq!(deck.settings.get().debug_ports.get(&w.key()), Some(&5010));
    assert_eq!(deck.sessions.list().len(), 1);
}

#[tokio::test]
async fn a_rollback_leaves_the_port_of_a_session_opened_meanwhile() {
    let deck = Deck::new(crate::disk::TempDir::new("debug-rollback"), |args| FakeReply::err(1, format!("unexpected: {args:?}")));
    let w = orders();
    // This start remembers the port. A concurrent one opens the session before this one fails.
    let prepared = deck.sessions.prepare(&deck.settings, &w).unwrap();
    assert_eq!(deck.settings.get().debug_ports.get(&w.key()), Some(&5005));
    let session = deck.sessions.connect(&deck.forwards, &deck.settings, &w).unwrap();
    assert_eq!(session.port, 5005);

    deck.sessions.rollback(&deck.settings, &w, prepared);
    assert_eq!(deck.settings.get().debug_ports.get(&w.key()), Some(&5005));
    assert_eq!(deck.sessions.list(), vec![session]);
}

#[tokio::test]
async fn starting_enables_the_agent_and_opens_the_session_stopping_undoes_both() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    // The workload as the cluster has it right now. Every patch sets it to the state after the patch.
    let current = Arc::new(Mutex::new(deployed(2, json!({}))));
    let (oc_calls, state) = (calls.clone(), current.clone());
    let mut deck = Deck::new(crate::disk::TempDir::new("debug-start"), move |args| {
        oc_calls.lock().unwrap().push(args.to_vec());
        let has = |a: &str| args.iter().any(|x| x == a);
        if has("deployment/orders-api") && has("get") {
            return FakeReply::json(&state.lock().unwrap());
        }
        if has("pods") && has("get") {
            let pod = json!({"metadata": {"name": "orders-api-1"}, "status": {"phase": "Running", "conditions": [{"type": "Ready", "status": "True"}]}});
            return FakeReply::json(&json!({"items": [pod]}));
        }
        if has("exec") {
            return FakeReply::err(1, "command terminated with exit code 1");
        }
        if has("patch") {
            let patch: Value = serde_json::from_str(args.last().unwrap()).unwrap();
            let mut w = state.lock().unwrap();
            *w = match patch["metadata"]["annotations"][Before::KEY].as_str() {
                Some(before) => {
                    let mut on = deployed(1, json!({Before::KEY: before}));
                    on["spec"]["template"]["spec"]["containers"][0] = json!({"name": "app", "env": [{"name": VAR, "value": AGENT}]});
                    on
                }
                None => deployed(2, json!({})),
            };
            return FakeReply::ok("deployment.apps/orders-api patched");
        }
        FakeReply::err(1, format!("unexpected: {args:?}"))
    });
    let w = orders();

    let session = deck.start(&w).await.unwrap();
    assert_eq!((session.port, session.workload.key()), (5005, w.key()));
    assert_eq!(deck.sessions.list(), vec![session]);
    assert_eq!(deck.settings.get().debug_ports.get(&w.key()), Some(&5005));
    assert_eq!(deck.announced(), 1);
    assert!(is_active(&current.lock().unwrap()));

    stop(&deck.oc, &deck.sessions, &deck.forwards, &w).await.unwrap();
    assert!(deck.sessions.list().is_empty());
    assert_eq!(deck.announced(), 1);
    assert!(!is_active(&current.lock().unwrap()));
    let patches = patches(&calls);
    assert_eq!(patches.len(), 2);
    assert_eq!((&patches[0]["spec"]["replicas"], &patches[1]["spec"]["replicas"]), (&json!(1), &json!(2)));
}
