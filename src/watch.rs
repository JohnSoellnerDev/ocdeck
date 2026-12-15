//! Background tasks that point the user to problems.

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::{Duration, Instant},
};

use tokio::{sync::broadcast::error::RecvError, task::AbortHandle};

use crate::{
    app::{duration_from_env, App},
    cluster::{self, Severity},
    events::Event,
    forward::{FwState, Key},
    ErrorKind,
};

/// How long a forward may be down before it is reported. Switching pods is faster than that.
const ALERT_AFTER: Duration = Duration::from_secs(10);
/// How often ocdeck looks for crashing pods in the remembered namespaces.
const WATCH_EVERY: Duration = Duration::from_secs(60);
/// From this many restarts on, a pod in an error state counts as crashing repeatedly.
const CRASH_RESTARTS: u64 = 3;
/// The same crashing service is reported at most this often.
const REPEAT_AFTER: Duration = Duration::from_secs(30 * 60);

/// Reports a forward that was running and doesn't come back by itself.
pub fn forward_alerts(app: Arc<App>) {
    let delay = duration_from_env("OCDECK_ALERT_SECS", ALERT_AFTER);
    let mut events = app.events.subscribe();
    tokio::spawn(async move {
        let mut last: HashMap<Key, FwState> = HashMap::new();
        // Per forward that is down, the wait until it is reported.
        let mut waiting: HashMap<Key, AbortHandle> = HashMap::new();
        loop {
            let status = match events.recv().await {
                Ok(Event::Forward(s)) => s,
                Ok(_) | Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => return,
            };
            // The message names the profile. ocdeck doesn't report forwards outside the profiles.
            let Some(profile_id) = status.key.owner.profile().map(str::to_string) else { continue };
            let key = status.key;
            let before = last.insert(key.clone(), status.state);
            if matches!(status.state, FwState::Active | FwState::Stopped | FwState::Starting) {
                // Back, stopped or started again by the user. The outage is over and the wait is dropped.
                if let Some(wait) = waiting.remove(&key) {
                    wait.abort();
                }
                continue;
            }
            if before != Some(FwState::Active) {
                continue;
            }
            let (app, watched) = (app.clone(), key.clone());
            let wait = tokio::spawn(async move {
                tokio::time::sleep(delay).await;
                let Some(now) = app.forwards.status(&watched).filter(|s| !matches!(s.state, FwState::Active | FwState::Stopped)) else {
                    return;
                };
                let Ok(profile) = app.store.get(&profile_id) else { return };
                let target = profile.forwards.iter().find(|f| f.id == watched.forward).map(|f| f.label()).unwrap_or_default();
                let reason = now.detail.map(|d| format!(" ({d})")).unwrap_or_default();
                app.alert(format!("{}: {target} is down{reason}", profile.name));
            });
            waiting.insert(key, wait.abort_handle());
        }
    });
}

/// Watches the remembered namespaces for pods that crash repeatedly.
pub fn crash_watch(app: Arc<App>) {
    let interval = duration_from_env("OCDECK_WATCH_SECS", WATCH_EVERY);
    tokio::spawn(async move {
        let mut reported: HashMap<String, Instant> = HashMap::new();
        loop {
            tokio::time::sleep(interval).await;
            let prefs = app.settings.get().prefs;
            if !prefs.notifications {
                continue;
            }
            // For clusters without login or connection, their other favorites wait until the next
            // round. Those of the other clusters still get their turn.
            let mut down: HashSet<&str> = HashSet::new();
            for fav in &prefs.favorites {
                if down.contains(fav.context.as_str()) {
                    continue;
                }
                let pods = match cluster::pods(&app.oc, &fav.context, &fav.namespace).await {
                    Ok(p) => p,
                    Err(e) if matches!(e.kind, ErrorKind::Unauthorized | ErrorKind::Unreachable) => {
                        down.insert(&fav.context);
                        continue;
                    }
                    Err(_) => continue,
                };
                for pod in pods.iter().filter(|p| p.state.severity == Severity::Error && p.state.restarts >= CRASH_RESTARTS) {
                    let service = pod.workload.clone().unwrap_or_else(|| pod.name.clone());
                    let id = format!("{}|{}|{service}", fav.context, fav.namespace);
                    if reported.get(&id).is_some_and(|at| at.elapsed() < REPEAT_AFTER) {
                        continue;
                    }
                    reported.insert(id, Instant::now());
                    app.alert(format!(
                        "{}: {service} keeps crashing ({}, {} restarts)",
                        fav.namespace, pod.state.status, pod.state.restarts
                    ));
                }
            }
        }
    });
}
