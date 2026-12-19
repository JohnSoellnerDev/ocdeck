use tokio::sync::broadcast::{error::TryRecvError, Receiver};

use super::*;
use crate::{disk::TempDir, takeover::live::Phase};

fn orders() -> WorkloadRef {
    WorkloadRef::new("dev", "shop", "deployment/orders-api").unwrap()
}

/// How often `Event::Local` came since the last look.
fn local_events(rx: &mut Receiver<Event>) -> usize {
    let mut n = 0;
    loop {
        match rx.try_recv() {
            Ok(Event::Local) => n += 1,
            Ok(_) => {}
            Err(TryRecvError::Lagged(_)) => {}
            Err(_) => return n,
        }
    }
}

fn redirect(stopped_only: bool) -> Redirect {
    Redirect {
        phase: Phase::Starting,
        ports: if stopped_only { Vec::new() } else { vec![(8080, 8080)] },
        stopped_only,
        forward_id: "dev|shop|deployment/orders-api|tunnel".into(),
        user: "anna".into(),
        since_ms: 42,
        watched_from: Some(tokio::time::Instant::now()),
        app_seen_ms: None,
        app_seen: None,
        served: 0,
        gone_after_secs: 600,
        returning_ms: None,
        returning_at: None,
    }
}

fn watching() -> Box<dyn FnOnce() -> JoinHandle<()> + Send> {
    Box::new(|| tokio::spawn(std::future::pending()))
}

#[tokio::test]
async fn every_change_to_the_runs_is_reported_and_nothing_else() {
    let (events, mut rx) = broadcast::channel(64);
    let runs = Runs::new(events);

    let run = runs.upsert("orders", &orders(), "/tmp/orders.env".into(), Vec::new(), Vec::new());
    assert_eq!((run.id.as_str(), run.redirect.is_none()), ("orders", true));
    assert_eq!(local_events(&mut rx), 1, "upsert");

    assert!(!runs.attach("unknown", redirect(false), None, Box::new(|| unreachable!("no local run, no watch"))));
    assert_eq!(local_events(&mut rx), 0, "attach without a local run");
    assert!(runs.attach("orders", redirect(false), None, watching()));
    assert_eq!(local_events(&mut rx), 1, "attach");
    let shown = runs.get("orders").unwrap().redirect.unwrap();
    assert_eq!((shown.user.as_str(), shown.since_ms, shown.phase), ("anna", 42, Phase::Starting));
    assert_eq!(runs.find_redirected(&orders()).as_deref(), Some("orders"));

    // No report without a visible change (phase, connections, app seen).
    assert!(runs.observe("orders", false).is_some());
    assert_eq!(local_events(&mut rx), 0, "observe without a change");
    let (_, seen) = runs.observe("orders", true).unwrap();
    assert!(seen.app_seen_ms.is_some() && seen.app_seen.is_some());
    assert_eq!(local_events(&mut rx), 1, "observe: app seen");
    runs.observe("orders", true).unwrap();
    assert_eq!(local_events(&mut rx), 0, "observe: seen again, otherwise the same");
    assert!(runs.observe("unknown", true).is_none());

    assert_eq!(runs.mark_returning("orders"), Returning::Started);
    assert_eq!(local_events(&mut rx), 1, "mark_returning");
    assert!(runs.get("orders").unwrap().redirect.unwrap().returning_ms.is_some());
    assert_eq!(runs.mark_returning("orders"), Returning::Already);
    assert_eq!(local_events(&mut rx), 0, "mark_returning a second time");

    assert_eq!(runs.end("orders", false).map(|r| r.user), Some("anna".to_string()));
    assert_eq!(local_events(&mut rx), 1, "end");
    assert!(runs.get("orders").unwrap().redirect.is_none());
    assert!(runs.end("orders", false).is_none());
    assert_eq!(local_events(&mut rx), 0, "end without a redirect");

    runs.remove("orders");
    assert_eq!(local_events(&mut rx), 1, "remove");
    runs.remove("orders");
    assert_eq!(local_events(&mut rx), 0, "remove without a local run");
    assert!(runs.list().is_empty());
}

#[tokio::test]
async fn a_redirect_without_relay_or_watch_is_not_kept_open_on_the_way_back() {
    let runs = Runs::new(broadcast::channel(16).0);
    runs.upsert("a", &orders(), String::new(), Vec::new(), Vec::new());
    assert!(runs.attach("a", redirect(true), None, watching()));
    assert_eq!(runs.mark_returning("a"), Returning::Immediate, "only stopped, so there is no tunnel to keep open");

    runs.upsert("b", &orders(), String::new(), Vec::new(), Vec::new());
    assert!(runs.attach("b", redirect(false), None, Box::new(|| tokio::spawn(async {}))));
    for _ in 0..100 {
        tokio::task::yield_now().await;
    }
    assert_eq!(runs.mark_returning("b"), Returning::Immediate, "the watch is no longer running");
}

#[tokio::test]
async fn ending_a_run_stops_its_watch() {
    let runs = Runs::new(broadcast::channel(16).0);
    runs.upsert("orders", &orders(), String::new(), Vec::new(), Vec::new());
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let watch = Box::new(move || {
        tokio::spawn(async move {
            let _tx = tx;
            std::future::pending::<()>().await;
        })
    });
    assert!(runs.attach("orders", redirect(false), None, watch));
    runs.remove("orders");
    // The watch was aborted. Its end closes the channel.
    assert!(tokio::time::timeout(Duration::from_secs(5), rx).await.unwrap().is_err());
}

#[test]
fn setups_are_saved_and_removed_with_a_report() {
    let (events, mut rx) = broadcast::channel(16);
    let runs = Runs::new(events);
    let dir = TempDir::new("localrun-setups");
    let settings = SettingsStore::load(&dir).unwrap();
    let setup = LocalSetup {
        workload: orders(),
        project: String::new(),
        main_class: String::new(),
        module: String::new(),
        intercept: true,
        ports: Default::default(),
    };
    runs.save_setup(&settings, "orders".into(), setup.clone()).unwrap();
    assert_eq!(local_events(&mut rx), 1, "save_setup");
    assert_eq!(settings.get().local["orders"], setup);

    assert_eq!(runs.remove_setup(&settings, "orders").unwrap(), Some(setup));
    assert_eq!(local_events(&mut rx), 1, "remove_setup");
    assert_eq!(runs.remove_setup(&settings, "orders").unwrap(), None);
    assert_eq!(local_events(&mut rx), 0, "remove_setup without an entry");
    assert!(settings.get().local.is_empty());
}
