use serde_json::json;

use super::*;

#[tokio::test]
async fn a_forward_started_again_while_it_stops_keeps_its_new_state() {
    let (events, _) = broadcast::channel(16);
    let manager = ForwardManager::new(Arc::new(Oc::new("oc".into(), events.clone())), events);
    let key = Key::new(Owner::Profile("profile".into()), "forward");
    let (release, released) = tokio::sync::oneshot::channel::<()>();
    let old = Running { stop: watch::channel(false).0, task: tokio::spawn(async { _ = released.await }) };
    let stopping = manager.finish(vec![(key.clone(), old)]);
    // Started again while the old run is still ending.
    let restart = async {
        let new = Running { stop: watch::channel(false).0, task: tokio::spawn(std::future::pending()) };
        manager.running.lock().unwrap().insert(key.clone(), new);
        manager.shared.publish(ForwardStatus::new(key.clone(), FwState::Starting));
        release.send(()).unwrap();
    };
    tokio::join!(stopping, restart);
    assert_eq!(manager.statuses()[0].state, FwState::Starting);
}

#[tokio::test]
async fn a_forward_outside_the_profiles_is_gone_once_stopped() {
    let (events, _) = broadcast::channel(16);
    let manager = ForwardManager::new(Arc::new(Oc::new("oc".into(), events.clone())), events);
    let profile = Key::new(Owner::Profile("a1b2c3d4e5f6".into()), "f1");
    let local = Key::new(Owner::Local, "ctx|ns|service/db:5432");
    for key in [&profile, &local] {
        let ended = Running { stop: watch::channel(false).0, task: tokio::spawn(async {}) };
        manager.running.lock().unwrap().insert(key.clone(), ended);
        manager.stop(key).await;
    }
    let states = manager.statuses();
    assert_eq!(states.len(), 1);
    assert_eq!(states[0].state, FwState::Stopped);
    let shown = serde_json::to_value(&states[0]).unwrap();
    assert_eq!((&shown["profile_id"], &shown["forward_id"]), (&json!("a1b2c3d4e5f6"), &json!("f1")));
    assert_eq!(serde_json::to_value(ForwardStatus::new(local, FwState::Active)).unwrap()["profile_id"], "local");
}
