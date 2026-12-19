use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    },
};

use serde_json::{json, Value};

use super::*;
use crate::oc::FakeReply;

/// The tests' store, with redirects by ID and no reports to a UI. If the second field is set, a
/// concurrent “back” starts the switch right after the next `get`.
#[derive(Default)]
struct TestStore(Mutex<HashMap<String, (WorkloadRef, Option<Live>)>>, AtomicBool);

impl TestStore {
    fn add(&self, id: &str, w: &WorkloadRef) {
        self.0.lock().unwrap().insert(id.to_string(), (w.clone(), None));
    }

    fn redirect(&self, id: &str) -> Option<Redirect> {
        self.0.lock().unwrap().get(id).and_then(|(_, l)| l.as_ref().map(|l| l.state.clone()))
    }
}

impl RedirectStore for TestStore {
    fn get(&self, id: &str) -> Option<(WorkloadRef, Option<Redirect>)> {
        let got = self.0.lock().unwrap().get(id).map(|(w, l)| (w.clone(), l.as_ref().map(|l| l.state.clone())));
        if self.1.swap(false, Ordering::SeqCst) {
            assert_eq!(self.mark_returning(id), Returning::Started);
        }
        got
    }

    fn find_redirected(&self, w: &WorkloadRef) -> Option<String> {
        self.0.lock().unwrap().iter().find(|(_, (x, l))| x == w && l.is_some()).map(|(id, _)| id.clone())
    }

    fn attach(
        &self,
        id: &str,
        redirect: Redirect,
        pool: Option<(Arc<Pool>, JoinHandle<()>)>,
        spawn_watch: Box<dyn FnOnce() -> JoinHandle<()> + Send>,
    ) -> bool {
        let mut open = self.0.lock().unwrap();
        let Some((_, live)) = open.get_mut(id) else { return false };
        *live = Some(Live::new(redirect, pool, Some(spawn_watch())));
        true
    }

    fn observe(&self, id: &str, app_up: bool) -> Option<(WorkloadRef, Redirect)> {
        let mut open = self.0.lock().unwrap();
        let (w, live) = open.get_mut(id)?;
        let live = live.as_mut()?;
        live.observe(app_up);
        Some((w.clone(), live.state.clone()))
    }

    fn mark_returning(&self, id: &str) -> Returning {
        self.0.lock().unwrap().get_mut(id).and_then(|(_, l)| l.as_mut()).map_or(Returning::Immediate, Live::mark_returning)
    }

    fn end(&self, id: &str, from_watch: bool) -> Option<Redirect> {
        let live = self.0.lock().unwrap().get_mut(id).and_then(|(_, l)| l.take());
        live.map(|l| l.end(from_watch))
    }
}

const USER: &str = "anna";
const SINCE: u64 = 42;

fn orders() -> WorkloadRef {
    WorkloadRef::new("dev", "shop", "deployment/orders-api").unwrap()
}

/// The workload as it is in the cluster before the redirect.
fn workload() -> Value {
    json!({
        "apiVersion": "apps/v1",
        "kind": "Deployment",
        "metadata": {"name": "orders-api", "uid": "u-1"},
        "spec": {"replicas": 2, "selector": {"matchLabels": {"app": "orders-api"}}, "template": {"spec": {
            "containers": [{"name": "app", "command": ["java", "-jar", "/app.jar"], "ports": [{"containerPort": 8080}]}]
        }}}
    })
}

/// The workload, redirected by `user` since `since`.
fn redirected_by(user: &str, since: u64) -> Value {
    let mut w = workload();
    let (patch, _) = super::super::start_patch(&w, user, since).unwrap();
    w["metadata"]["annotations"] = patch.unwrap()["metadata"]["annotations"].clone();
    w
}

/// A pod with the relay. With `failing` it doesn't start because the image has no Java.
fn relay_pod(failing: bool) -> Value {
    let mut pod = json!({
        "metadata": {"name": "orders-api-1"},
        "spec": {"containers": [{"name": "app", "command": ["java", "-cp", super::super::MOUNT, super::super::CLASS_NAME]}]}
    });
    if failing {
        pod["status"] = json!({"containerStatuses": [{"name": "app", "restartCount": 0, "state": {"waiting": {
            "reason": "StartError", "message": "exec: \"java\": executable file not found in $PATH"
        }}}]});
    }
    pod
}

/// What the fake cluster answers right now. The tests change it on the way.
struct Cluster {
    workload: Result<Value, String>,
    pods: Vec<Value>,
    /// How many of the next patches fail.
    failing_patches: u32,
}

/// A test with a fake `oc`, fake time and the store `store`.
struct Rig {
    deps: Deps,
    store: Arc<TestStore>,
    cluster: Arc<Mutex<Cluster>>,
    calls: Arc<Mutex<Vec<Vec<String>>>>,
    alerts: Arc<Mutex<Vec<String>>>,
}

impl Rig {
    fn new() -> Self {
        let cluster = Arc::new(Mutex::new(Cluster { workload: Ok(redirected_by(USER, SINCE)), pods: Vec::new(), failing_patches: 0 }));
        let calls = Arc::new(Mutex::new(Vec::new()));
        let (answers, seen) = (cluster.clone(), calls.clone());
        let events = tokio::sync::broadcast::channel(256).0;
        let oc = Arc::new(Oc::fake(events.clone(), move |args| {
            seen.lock().unwrap().push(args.to_vec());
            let has = |a: &str| args.iter().any(|x| x == a);
            let mut c = answers.lock().unwrap();
            if has("get") && has("deployment/orders-api") {
                match &c.workload {
                    Ok(w) => FakeReply::json(w),
                    Err(e) => FakeReply::err(1, e.clone()),
                }
            } else if has("get") && has("pods") {
                FakeReply::json(&json!({"items": c.pods}))
            } else if has("patch") && c.failing_patches > 0 {
                c.failing_patches -= 1;
                FakeReply::err(1, "Error from server (InternalError): etcd is gone right now")
            } else {
                FakeReply::ok("")
            }
        }));
        let store = Arc::new(TestStore::default());
        let alerts = Arc::new(Mutex::new(Vec::new()));
        let said = alerts.clone();
        let deps = Deps {
            forwards: ForwardManager::new(oc.clone(), events),
            oc,
            store: store.clone(),
            alert: Arc::new(move |text| said.lock().unwrap().push(text)),
            ensure_writable: Arc::new(|_| Ok(())),
        };
        Self { deps, store, cluster, calls, alerts }
    }

    /// Attaches an own redirect to `run` and watches it. The app answers while `app` is set.
    fn redirect(&self, gone_after_secs: u64, app: Arc<AtomicBool>) {
        self.store.add("run", &orders());
        let redirect = Redirect {
            phase: Phase::Starting,
            ports: vec![(8080, 18080)],
            stopped_only: false,
            forward_id: "dev|shop|deployment/orders-api|tunnel".into(),
            user: USER.into(),
            since_ms: SINCE,
            watched_from: Some(Instant::now()),
            app_seen_ms: None,
            app_seen: None,
            served: 0,
            gone_after_secs,
            returning_ms: None,
            returning_at: None,
        };
        let deps = self.deps.clone();
        let probe = move |_| {
            let up = app.load(Ordering::SeqCst);
            async move { up }
        };
        let spawn = Box::new(move || tokio::spawn(watch_with(deps, "run".into(), Some(18080), probe)));
        assert!(self.store.attach("run", redirect, None, spawn));
    }

    fn calls(&self, verb: &str) -> usize {
        self.calls.lock().unwrap().iter().filter(|a| a.iter().any(|x| x == verb)).count()
    }

    fn alerts(&self) -> Vec<String> {
        self.alerts.lock().unwrap().clone()
    }

    fn attached(&self) -> bool {
        self.store.redirect("run").is_some()
    }
}

/// Waits `secs` seconds of fake time. The watch keeps running meanwhile.
async fn wait(secs: f64) {
    tokio::time::sleep(Duration::from_secs_f64(secs)).await;
}

#[tokio::test(start_paused = true)]
async fn an_app_that_stays_away_brings_the_service_back_after_the_deadline() {
    let rig = Rig::new();
    let app = Arc::new(AtomicBool::new(true));
    rig.redirect(60, app.clone());
    // Checks at 3 and 6 seconds see the app, then it is gone.
    wait(7.5).await;
    assert!(rig.store.redirect("run").unwrap().app_seen_ms.is_some());
    app.store(false, Ordering::SeqCst);

    // The deadline counts from the last check that saw it (6 s). Until 66 s everything stays.
    wait(57.0).await;
    assert!(rig.attached());
    assert_eq!(rig.calls("patch"), 0);
    assert!(rig.alerts().is_empty());

    wait(2.0).await;
    assert!(!rig.attached());
    assert_eq!(rig.calls("patch"), 1);
    let alerts = rig.alerts();
    assert_eq!(alerts.len(), 1, "{alerts:?}");
    assert!(
        alerts[0].contains("orders-api is running in the cluster again") && alerts[0].contains("did not answer for 1 minute."),
        "{alerts:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_failed_restore_is_retried_later_and_reported_once() {
    let rig = Rig::new();
    rig.cluster.lock().unwrap().failing_patches = 2;
    rig.redirect(9, Arc::new(AtomicBool::new(false)));
    // The third check (9 s) brings the service back, and the patch fails.
    wait(9.5).await;
    assert_eq!(rig.calls("patch"), 1);
    let alerts = rig.alerts();
    assert!(alerts.len() == 1 && alerts[0].contains("ocdeck keeps trying") && alerts[0].contains("etcd is gone right now"), "{alerts:?}");
    assert!(rig.attached());

    // Only after `RESTORE_RETRY` again, not on every check.
    wait(25.0).await;
    assert_eq!(rig.calls("patch"), 1);
    wait(5.0).await;
    assert_eq!(rig.calls("patch"), 2);
    assert_eq!(rig.alerts().len(), 1, "reported once");
    assert!(rig.attached());

    wait(30.0).await;
    assert_eq!(rig.calls("patch"), 3);
    assert!(!rig.attached());
    let alerts = rig.alerts();
    assert_eq!(alerts.len(), 2, "{alerts:?}");
    assert!(alerts[1].contains("orders-api is running in the cluster again") && alerts[1].contains("9 seconds"), "{alerts:?}");
}

/// After `CLUSTER_EVERY` checks, sees a workload as `cluster` shows it. Returns the message the
/// redirect ended with.
async fn ended_by(workload: Result<Value, String>) -> String {
    let rig = Rig::new();
    rig.redirect(600, Arc::new(AtomicBool::new(false)));
    wait(WATCH.as_secs_f64() * f64::from(CLUSTER_EVERY - 1) + 1.5).await;
    assert!(rig.attached());
    rig.cluster.lock().unwrap().workload = workload;
    wait(WATCH.as_secs_f64()).await;
    assert!(!rig.attached());
    assert_eq!(rig.calls("patch"), 0, "nothing to bring back that is no longer its own redirect");
    let alerts = rig.alerts();
    assert_eq!(alerts.len(), 1, "{alerts:?}");
    alerts[0].clone()
}

#[tokio::test(start_paused = true)]
async fn the_watch_lets_go_of_a_redirect_that_is_no_longer_its_own() {
    assert_eq!(ended_by(Ok(workload())).await, "orders-api was brought back to the cluster.");
    assert_eq!(ended_by(Ok(redirected_by("ben", 99))).await, "orders-api was brought back and is now running on ben's machine.");
    let gone = Err("Error from server (NotFound): deployments.apps \"orders-api\" not found".to_string());
    assert_eq!(ended_by(gone).await, "orders-api no longer exists in the cluster.");
}

#[tokio::test(start_paused = true)]
async fn going_back_keeps_the_tunnel_until_the_relay_pods_are_gone() {
    let rig = Rig::new();
    rig.cluster.lock().unwrap().pods = vec![relay_pod(false)];
    rig.redirect(600, Arc::new(AtomicBool::new(true)));
    wait(1.5).await;
    back(&rig.deps, "run").await.unwrap();
    assert_eq!(rig.calls("patch"), 1);
    assert!(rig.store.redirect("run").unwrap().returning_ms.is_some());

    wait(30.0).await;
    assert!(rig.attached(), "pods with the relay are still running");
    // A second “back” doesn't bring the service back again.
    back(&rig.deps, "run").await.unwrap();
    assert_eq!(rig.calls("patch"), 1);

    rig.cluster.lock().unwrap().pods.clear();
    wait(WATCH.as_secs_f64()).await;
    assert!(!rig.attached());
    assert!(rig.alerts().is_empty(), "{:?}", rig.alerts());
}

#[tokio::test(start_paused = true)]
async fn a_concurrent_going_back_keeps_the_tunnel_and_the_watch() {
    let rig = Rig::new();
    rig.cluster.lock().unwrap().pods = vec![relay_pod(false)];
    rig.redirect(600, Arc::new(AtomicBool::new(true)));
    wait(1.5).await;
    // Another “back” starts the switch while this one has already checked.
    rig.store.1.store(true, Ordering::SeqCst);
    back(&rig.deps, "run").await.unwrap();
    assert!(rig.attached(), "the tunnel stays open for a switch without a gap");
    assert!(rig.store.redirect("run").unwrap().returning_ms.is_some());

    wait(30.0).await;
    assert!(rig.attached(), "pods with the relay are still running");
    // The watch is still running and closes the tunnel as soon as the pods are gone.
    rig.cluster.lock().unwrap().pods.clear();
    wait(WATCH.as_secs_f64()).await;
    assert!(!rig.attached());
    assert!(rig.alerts().is_empty(), "{:?}", rig.alerts());
}

#[tokio::test(start_paused = true)]
async fn going_back_closes_the_tunnel_after_the_return_wait_at_the_latest() {
    let rig = Rig::new();
    rig.cluster.lock().unwrap().pods = vec![relay_pod(false)];
    rig.redirect(600, Arc::new(AtomicBool::new(true)));
    wait(1.5).await;
    back(&rig.deps, "run").await.unwrap();

    wait(RETURN_WAIT.as_secs_f64() - 3.0).await;
    assert!(rig.attached());
    wait(5.0).await;
    assert!(!rig.attached());
}

#[tokio::test(start_paused = true)]
async fn a_relay_that_cannot_start_brings_the_service_back() {
    let rig = Rig::new();
    rig.cluster.lock().unwrap().pods = vec![relay_pod(true)];
    rig.redirect(600, Arc::new(AtomicBool::new(false)));
    wait(WATCH.as_secs_f64() * f64::from(RELAY_EVERY) - 1.5).await;
    assert!(rig.attached());
    assert_eq!(rig.store.redirect("run").unwrap().phase, Phase::Starting);

    wait(3.0).await;
    assert!(!rig.attached());
    assert_eq!(rig.calls("patch"), 1);
    let alerts = rig.alerts();
    assert!(
        alerts.len() == 1 && alerts[0].starts_with("orders-api is running in the cluster again.") && alerts[0].contains("has no Java"),
        "{alerts:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_protected_cluster_is_not_touched_at_all() {
    let mut rig = Rig::new();
    rig.deps.ensure_writable = Arc::new(|_| Err(Error::new(ErrorKind::Protected, "This cluster is read-only.")));
    rig.store.add("run", &orders());
    let scratch = crate::disk::TempDir::new("live-protected");
    let err = start(&rig.deps, "run", &orders(), &BTreeMap::new(), &scratch).await.unwrap_err();
    assert_eq!(err.kind, ErrorKind::Protected);
    assert!(rig.calls.lock().unwrap().is_empty(), "{:?}", rig.calls.lock().unwrap());
    assert!(!rig.attached());
}
