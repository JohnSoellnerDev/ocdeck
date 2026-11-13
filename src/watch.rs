//! Hintergrundaufgaben, die den Nutzer auf Probleme hinweisen.

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use tokio::sync::broadcast::error::RecvError;

use crate::{cluster, events::Event, forward::FwState, notify, oc::OcErrorKind, server::App};

/// So lange darf ein Forward unterbrochen sein, bevor gemeldet wird. Ein Pod-Wechsel ist schneller.
const DEFAULT_ALERT_SECS: u64 = 10;
const DEFAULT_WATCH_SECS: u64 = 60;
/// Derselbe abstürzende Dienst wird höchstens so oft gemeldet.
const REPEAT_AFTER: Duration = Duration::from_secs(30 * 60);

fn seconds(var: &str, default: u64) -> Duration {
    Duration::from_secs(std::env::var(var).ok().and_then(|v| v.parse().ok()).unwrap_or(default))
}

fn alert(app: &App, text: String) {
    let _ = app.events.send(Event::Notice { text: text.clone(), problem: true });
    if app.settings.get().notifications {
        notify::send("ocdeck", &text);
    }
}

/// Meldet einen Forward, der lief und nicht von selbst wiederkommt.
pub fn forward_alerts(app: Arc<App>) {
    let delay = seconds("OCDECK_ALERT_SECS", DEFAULT_ALERT_SECS);
    let mut events = app.events.subscribe();
    let pending: Arc<Mutex<HashSet<(String, String)>>> = Arc::default();
    tokio::spawn(async move {
        let mut last: HashMap<(String, String), FwState> = HashMap::new();
        loop {
            let status = match events.recv().await {
                Ok(Event::Forward(s)) => s,
                Ok(_) | Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => return,
            };
            let key = (status.profile_id.clone(), status.forward_id.clone());
            let before = last.insert(key.clone(), status.state);
            let broke = before == Some(FwState::Active)
                && matches!(status.state, FwState::Reconnecting | FwState::PortBusy | FwState::Failed);
            if !broke || !pending.lock().unwrap().insert(key.clone()) {
                continue;
            }
            let (app, pending) = (app.clone(), pending.clone());
            tokio::spawn(async move {
                tokio::time::sleep(delay).await;
                pending.lock().unwrap().remove(&key);
                let now = app.forwards.statuses().into_iter().find(|s| s.profile_id == key.0 && s.forward_id == key.1);
                let Some(now) = now.filter(|s| !matches!(s.state, FwState::Active | FwState::Stopped)) else { return };
                let Some(profile) = app.store.get(&key.0) else { return };
                let target = profile.forwards.iter().find(|f| f.id == key.1).map(|f| f.target.clone()).unwrap_or_default();
                let reason = now.detail.map(|d| format!(": {d}")).unwrap_or_default();
                alert(&app, format!("{}: {target} ist unterbrochen{reason}", profile.name));
            });
        }
    });
}

/// Achtet in den gemerkten Namespaces auf Pods, die wiederholt abstürzen.
pub fn crash_watch(app: Arc<App>) {
    let interval = seconds("OCDECK_WATCH_SECS", DEFAULT_WATCH_SECS);
    tokio::spawn(async move {
        let mut reported: HashMap<String, Instant> = HashMap::new();
        loop {
            tokio::time::sleep(interval).await;
            let settings = app.settings.get();
            if !settings.notifications {
                continue;
            }
            for fav in &settings.favorites {
                let pods = match cluster::pods(&app.oc, &fav.context, &fav.namespace).await {
                    Ok(p) => p,
                    // Ohne Anmeldung oder Verbindung gibt es nichts zu melden; der nächste Durchlauf versucht es wieder.
                    Err(e) if matches!(e.kind, OcErrorKind::Unauthorized | OcErrorKind::Unreachable) => break,
                    Err(_) => continue,
                };
                for pod in pods.iter().filter(|p| p.severity == "error" && p.restarts >= 3) {
                    let service = pod.workload.clone().unwrap_or_else(|| pod.name.clone());
                    let id = format!("{}|{}|{service}", fav.context, fav.namespace);
                    if reported.get(&id).is_some_and(|at| at.elapsed() < REPEAT_AFTER) {
                        continue;
                    }
                    reported.insert(id, Instant::now());
                    alert(
                        &app,
                        format!("{}: {service} stürzt wiederholt ab ({}, {} Neustarts)", fav.namespace, pod.status, pod.restarts),
                    );
                }
            }
        }
    });
}
