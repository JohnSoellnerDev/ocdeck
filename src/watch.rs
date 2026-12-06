//! Hintergrundaufgaben, die den Nutzer auf Probleme hinweisen.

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

/// So lange darf ein Forward unterbrochen sein, bevor gemeldet wird. Ein Pod-Wechsel ist schneller.
const ALERT_AFTER: Duration = Duration::from_secs(10);
/// So oft sieht ocdeck in den gemerkten Namespaces nach abstürzenden Pods.
const WATCH_EVERY: Duration = Duration::from_secs(60);
/// Ab so vielen Neustarts gilt ein Pod im Fehlerzustand als wiederholt abstürzend.
const CRASH_RESTARTS: u64 = 3;
/// Derselbe abstürzende Dienst wird höchstens so oft gemeldet.
const REPEAT_AFTER: Duration = Duration::from_secs(30 * 60);

/// Meldet einen Forward, der lief und nicht von selbst wiederkommt.
pub fn forward_alerts(app: Arc<App>) {
    let delay = duration_from_env("OCDECK_ALERT_SECS", ALERT_AFTER);
    let mut events = app.events.subscribe();
    tokio::spawn(async move {
        let mut last: HashMap<Key, FwState> = HashMap::new();
        // Je unterbrochenem Forward die Wartezeit bis zur Meldung.
        let mut waiting: HashMap<Key, AbortHandle> = HashMap::new();
        loop {
            let status = match events.recv().await {
                Ok(Event::Forward(s)) => s,
                Ok(_) | Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => return,
            };
            // Die Meldung nennt das Profil; Forwards außerhalb der Profile meldet ocdeck nicht.
            let Some(profile_id) = status.key.owner.profile().map(str::to_string) else { continue };
            let key = status.key;
            let before = last.insert(key.clone(), status.state);
            if matches!(status.state, FwState::Active | FwState::Stopped | FwState::Starting) {
                // Wieder da, gestoppt oder vom Nutzer neu gestartet: Die Unterbrechung ist vorbei, die Wartezeit verfällt.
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
                let Some(now) = app.forwards.status(&watched).filter(|s| !matches!(s.state, FwState::Active | FwState::Stopped)) else { return };
                let Ok(profile) = app.store.get(&profile_id) else { return };
                let target = profile.forwards.iter().find(|f| f.id == watched.forward).map(|f| f.label()).unwrap_or_default();
                let reason = now.detail.map(|d| format!(": {d}")).unwrap_or_default();
                app.alert(format!("{}: {target} ist unterbrochen{reason}", profile.name));
            });
            waiting.insert(key, wait.abort_handle());
        }
    });
}

/// Achtet in den gemerkten Namespaces auf Pods, die wiederholt abstürzen.
pub fn crash_watch(app: Arc<App>) {
    let interval = duration_from_env("OCDECK_WATCH_SECS", WATCH_EVERY);
    tokio::spawn(async move {
        let mut reported: HashMap<String, Instant> = HashMap::new();
        loop {
            tokio::time::sleep(interval).await;
            let settings = app.settings.get();
            if !settings.notifications {
                continue;
            }
            // Cluster ohne Anmeldung oder Verbindung: Ihre übrigen Favoriten warten bis zum nächsten
            // Durchlauf, die der anderen Cluster kommen trotzdem dran.
            let mut down: HashSet<&str> = HashSet::new();
            for fav in &settings.favorites {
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
                    app.alert(format!("{}: {service} stürzt wiederholt ab ({}, {} Neustarts)", fav.namespace, pod.state.status, pod.state.restarts));
                }
            }
        }
    });
}
