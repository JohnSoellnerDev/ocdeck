//! Lokale Starts zur Laufzeit: Env-Datei schreiben, Forwards zu den Diensten öffnen, auf Wunsch den
//! Verkehr aus dem Cluster umleiten und wieder zurückholen.
//!
//! Ein lokaler Start ist in den Einstellungen gemerkt (`settings::LocalSetup`, eingerichtet in
//! `setup`), mit einer Kennung wie `orders-api`. `ocdeck local orders-api` (der Schritt vor dem
//! Start in IntelliJ) ruft `prepare` auf. Die Forwards gehören keinem Profil (`Owner::Local`) und
//! werden nicht für den nächsten Start gemerkt.
//!
//! Antwortet die lokale App beim Umleiten zehn Minuten lang nicht, holt ocdeck den Dienst von
//! selbst zurück in den Cluster; beim Beenden von ocdeck ebenso. Sonst bliebe der Dienst für alle
//! im Namespace unerreichbar.

mod setup;

use std::{
    collections::HashMap,
    net::SocketAddrV4,
    sync::{atomic::Ordering, Arc, Mutex},
    time::Duration,
};

use serde::{Deserialize, Serialize};
use tokio::{sync::broadcast, task::JoinHandle};

use crate::{
    app::{self, App},
    disk,
    events::Event,
    forward::{Key, Owner, Spec},
    hosts::{self, Target},
    kube::{self, WorkloadRef},
    local::{HostRoute, Link},
    settings::{LocalSetup, SettingsStore},
    takeover::{
        live::{self, Live, RedirectStore, Returning},
        tunnel::Pool,
    },
    Error,
};
use setup::{compute, link_key, write};

pub use crate::takeover::live::Redirect;
pub use setup::{preview, remove, save, valid_id, Choice, Preview, Saved};

/// Beim Beenden darf ein Vorbereiten, das gerade läuft, so lange noch fertig werden.
const SHUTDOWN_PREPARE: Duration = Duration::from_secs(30);
/// Beim Beenden darf das Zurückholen eines Dienstes so lange dauern; danach beendet sich ocdeck
/// trotzdem, auch wenn der Dienst dann umgeleitet bleibt.
const SHUTDOWN_BACK: Duration = Duration::from_secs(15);

/// Ein Dienst, den die App über einen Forward erreicht.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LinkState {
    #[serde(flatten)]
    pub link: Link,
    pub forward_id: String,
}

impl LinkState {
    pub fn key(&self) -> Key {
        Key::new(Owner::Local, &self.forward_id)
    }
}

/// Ein vorbereiteter lokaler Start.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Run {
    pub id: String,
    #[serde(flatten)]
    pub workload: WorkloadRef,
    pub env_file: String,
    pub links: Vec<LinkState>,
    /// Namen aus dem Cluster, die die App behält (Kafka), mit ihrem Ziel.
    pub hosts: Vec<HostRoute>,
    pub redirect: Option<Redirect>,
}

/// Ein lokaler Start in `Runs`. Seine Umleitung steht nur in `live`; `snapshot` liest sie von dort.
struct Entry {
    id: String,
    workload: WorkloadRef,
    env_file: String,
    links: Vec<LinkState>,
    hosts: Vec<HostRoute>,
    live: Option<Live>,
}

impl Entry {
    fn snapshot(&self) -> Run {
        Run {
            id: self.id.clone(),
            workload: self.workload.clone(),
            env_file: self.env_file.clone(),
            links: self.links.clone(),
            hosts: self.hosts.clone(),
            redirect: self.live.as_ref().map(|l| l.state.clone()),
        }
    }
}

/// Die lokalen Starts dieses Laufs von ocdeck. Jede Änderung meldet `Runs` selbst der Oberfläche
/// (`Event::Local`), nachdem es die Sperre wieder freigegeben hat.
#[derive(Clone)]
pub struct Runs(Arc<RunsInner>);

struct RunsInner {
    open: Mutex<HashMap<String, Entry>>,
    /// Immer nur ein Vorbereiten auf einmal; IntelliJ und die Oberfläche könnten gleichzeitig.
    busy: tokio::sync::Mutex<()>,
    /// ocdeck wird beendet: keine neuen Umleitungen mehr.
    closing: std::sync::atomic::AtomicBool,
    /// Die Adressen, an denen ocdeck für die Namen von Kafka annimmt.
    routers: hosts::Routers,
    events: broadcast::Sender<Event>,
}

impl Runs {
    pub fn new(events: broadcast::Sender<Event>) -> Self {
        Self(Arc::new(RunsInner {
            open: Mutex::default(),
            busy: tokio::sync::Mutex::default(),
            closing: Default::default(),
            routers: hosts::Routers::default(),
            events,
        }))
    }

    pub fn list(&self) -> Vec<Run> {
        let mut out: Vec<Run> = self.0.open.lock().unwrap().values().map(Entry::snapshot).collect();
        out.sort_by(|a, b| a.id.cmp(&b.id));
        out
    }

    pub fn get(&self, id: &str) -> Option<Run> {
        self.0.open.lock().unwrap().get(id).map(Entry::snapshot)
    }

    fn changed(&self) {
        let _ = self.0.events.send(Event::Local);
    }

    /// Legt den lokalen Start `id` an oder trägt neue Forwards und Namen ein; eine Umleitung bleibt.
    pub fn upsert(&self, id: &str, workload: &WorkloadRef, env_file: String, links: Vec<LinkState>, hosts: Vec<HostRoute>) -> Run {
        let run = {
            let mut open = self.0.open.lock().unwrap();
            let entry = open.entry(id.to_string()).or_insert_with(|| Entry {
                id: id.to_string(),
                workload: workload.clone(),
                env_file,
                links: Vec::new(),
                hosts: Vec::new(),
                live: None,
            });
            entry.links = links;
            entry.hosts = hosts;
            entry.snapshot()
        };
        self.changed();
        run
    }

    /// Vergisst den lokalen Start `id`; eine Umleitung endet mit ihm (siehe `Live`).
    pub fn remove(&self, id: &str) {
        let removed = self.0.open.lock().unwrap().remove(id);
        if removed.is_some() {
            drop(removed);
            self.changed();
        }
    }

    /// Merkt sich einen eingerichteten lokalen Start in den Einstellungen.
    pub fn save_setup(&self, settings: &SettingsStore, id: String, setup: LocalSetup) -> Result<(), Error> {
        settings.update(|s| {
            s.local.insert(id, setup);
        })?;
        self.changed();
        Ok(())
    }

    /// Vergisst einen eingerichteten lokalen Start; gibt zurück, was eingerichtet war.
    pub fn remove_setup(&self, settings: &SettingsStore, id: &str) -> Result<Option<LocalSetup>, Error> {
        let mut removed = None;
        settings.update(|s| removed = s.local.remove(id))?;
        if removed.is_some() {
            self.changed();
        }
        Ok(removed)
    }

    /// Öffnet und schließt die Adressen für die Namen von Kafka, wie es die lokalen Starts brauchen.
    /// Gibt zurück, welche sich nicht öffnen ließen.
    fn sync_routers(&self) -> Vec<String> {
        let distinct = hosts::distinct_loopback();
        let mut wanted: HashMap<SocketAddrV4, Vec<Target>> = HashMap::new();
        for run in self.list() {
            for (addr, target) in hosts::listeners(&run.hosts, distinct) {
                wanted.entry(addr).or_default().push(target);
            }
        }
        self.0.routers.sync(wanted)
    }
}

impl RedirectStore for Runs {
    fn get(&self, id: &str) -> Option<(WorkloadRef, Option<Redirect>)> {
        self.0.open.lock().unwrap().get(id).map(|e| (e.workload.clone(), e.live.as_ref().map(|l| l.state.clone())))
    }

    fn find_redirected(&self, w: &WorkloadRef) -> Option<String> {
        let open = self.0.open.lock().unwrap();
        let mut ids: Vec<&String> = open.values().filter(|e| &e.workload == w && e.live.is_some()).map(|e| &e.id).collect();
        ids.sort();
        ids.first().map(|id| id.to_string())
    }

    fn attach(
        &self,
        id: &str,
        redirect: Redirect,
        pool: Option<(Arc<Pool>, JoinHandle<()>)>,
        spawn_watch: Box<dyn FnOnce() -> JoinHandle<()> + Send>,
    ) -> bool {
        // Eine alte Umleitung endet hier (siehe `Drop for Live`), erst nach der Sperre.
        let old = {
            let mut open = self.0.open.lock().unwrap();
            let Some(entry) = open.get_mut(id) else { return false };
            entry.live.replace(Live::new(redirect, pool, Some(spawn_watch())))
        };
        drop(old);
        self.changed();
        true
    }

    fn observe(&self, id: &str, app_up: bool) -> Option<(WorkloadRef, Redirect)> {
        let (seen, changed) = {
            let mut open = self.0.open.lock().unwrap();
            let entry = open.get_mut(id)?;
            let live = entry.live.as_mut()?;
            let changed = live.observe(app_up);
            ((entry.workload.clone(), live.state.clone()), changed)
        };
        if changed {
            self.changed();
        }
        Some(seen)
    }

    fn mark_returning(&self, id: &str) -> Returning {
        let marked = self.0.open.lock().unwrap().get_mut(id).and_then(|e| e.live.as_mut()).map_or(Returning::Immediate, Live::mark_returning);
        if marked == Returning::Started {
            self.changed();
        }
        marked
    }

    fn end(&self, id: &str, from_watch: bool) -> Option<Redirect> {
        let live = self.0.open.lock().unwrap().get_mut(id).and_then(|e| e.live.take());
        let ended = live.map(|l| l.end(from_watch));
        if ended.is_some() {
            self.changed();
        }
        ended
    }
}

/// Was eine Umleitung von ocdeck braucht. Nur Teile von `App`, nie `App` selbst: Die Beobachtung
/// hielte es sonst über `Runs` am Leben.
fn redirect_deps(app: &App) -> live::Deps {
    let (events, settings) = (app.events.clone(), app.settings.clone());
    let writable = app.settings.clone();
    live::Deps {
        oc: app.oc.clone(),
        forwards: app.forwards.clone(),
        store: Arc::new(app.local.clone()),
        alert: Arc::new(move |text| app::alert(&events, &settings, text)),
        ensure_writable: Arc::new(move |context| writable.ensure_writable(context)),
    }
}

/// Vorbereiten vor dem Start: Werte frisch holen, Forwards öffnen, auf Wunsch umleiten.
pub async fn prepare(app: &Arc<App>, id: &str) -> Result<Run, Error> {
    let _busy = app.local.0.busy.lock().await;
    if app.local.0.closing.load(Ordering::SeqCst) {
        return Err(Error::invalid("ocdeck wird gerade beendet."));
    }
    let setup = app.settings.get().local.get(id).cloned().ok_or_else(|| Error::missing(format!("Einen lokalen Start „{id}“ gibt es nicht.")))?;
    let w = &setup.workload;
    let computed = compute(app, id, w, &setup.ports).await?;
    write(&computed, w)?;

    let links: Vec<LinkState> = computed
        .plan
        .links
        .keys()
        .map(|l| LinkState { link: l.clone(), forward_id: link_key(w.context(), &l.namespace, &l.target(), l.port) })
        .collect();
    for state in &links {
        let link = &state.link;
        app.forwards.launch(Spec {
            key: state.key(),
            context: w.context().to_string(),
            namespace: link.namespace.clone(),
            target: link.target(),
            remote_port: link.port,
            local_port: link.local_port,
            host: None,
            choose: kube::is_ready,
            drain: false,
        });
    }
    let run = app.local.upsert(id, w, disk::slash_path(&computed.paths.env_file), links, computed.plan.hosts.clone());
    let problems = app.local.sync_routers();
    stop_unused_links(app).await;
    if !problems.is_empty() {
        return Err(Error::io(format!("Kafka aus dem Cluster ist so nicht erreichbar: {}", problems.join(" "))));
    }
    let run = match (setup.intercept, run.redirect.is_some()) {
        (true, false) => {
            live::start(&redirect_deps(app), id, w, &setup.ports, &computed.paths.dir).await?;
            app.local.get(id).unwrap_or(run)
        }
        // Umleiten ist inzwischen abgewählt.
        (false, true) => {
            back(app, id).await?;
            app.local.get(id).unwrap_or(run)
        }
        _ => run,
    };
    Ok(run)
}

/// Holt einen umgeleiteten Dienst zurück in den Cluster, egal wer ihn umgeleitet hat.
pub async fn restore(app: &Arc<App>, w: &WorkloadRef) -> Result<(), Error> {
    live::restore(&redirect_deps(app), w).await
}

/// „Zurück in den Cluster“: die eigene Umleitung beenden, die Forwards zu den Diensten bleiben
/// (siehe `takeover::live::back`).
pub async fn back(app: &Arc<App>, id: &str) -> Result<(), Error> {
    live::back(&redirect_deps(app), id).await
}

/// Beendet einen lokalen Start ganz: Umleitung zurück, Forwards zu.
pub async fn stop(app: &Arc<App>, id: &str) -> Result<(), Error> {
    let redirected = app.local.get(id).is_some_and(|r| r.redirect.is_some());
    if redirected {
        back(app, id).await?;
    }
    app.local.remove(id);
    let _ = app.local.sync_routers();
    stop_unused_links(app).await;
    Ok(())
}

/// Schließt Forwards zu Diensten, die kein lokaler Start mehr braucht.
async fn stop_unused_links(app: &Arc<App>) {
    let needed: Vec<String> = app.local.list().iter().flat_map(|r| r.links.iter().map(|l| l.forward_id.clone())).collect();
    let tunnels: Vec<String> = app.local.list().iter().filter_map(|r| r.redirect.as_ref().map(|x| x.forward_id.clone())).collect();
    for key in app.forwards.switched_on() {
        if key.owner == Owner::Local && !needed.contains(&key.forward) && !tunnels.contains(&key.forward) {
            app.forwards.stop(&key).await;
        }
    }
}

/// Beim Beenden von ocdeck: alle Umleitungen zurückholen, sonst wären die Dienste unerreichbar.
/// Ein Vorbereiten, das gerade läuft, darf noch fertig werden; ein neues gibt es nicht mehr.
pub async fn shutdown(app: &Arc<App>) {
    app.local.0.closing.store(true, Ordering::SeqCst);
    let _busy = tokio::time::timeout(SHUTDOWN_PREPARE, app.local.0.busy.lock()).await;
    let ids: Vec<String> = app.local.list().into_iter().filter(|r| r.redirect.is_some()).map(|r| r.id).collect();
    let backs = ids.iter().map(|id| tokio::time::timeout(SHUTDOWN_BACK, back(app, id)));
    futures_util::future::join_all(backs).await;
}

#[cfg(test)]
mod tests {
    use tokio::sync::broadcast::{error::TryRecvError, Receiver};

    use super::*;
    use crate::{disk::TempDir, takeover::live::Phase};

    fn orders() -> WorkloadRef {
        WorkloadRef::new("dev", "shop", "deployment/orders-api").unwrap()
    }

    /// Wie oft `Event::Local` kam, seit zuletzt nachgesehen wurde.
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

        assert!(!runs.attach("unbekannt", redirect(false), None, Box::new(|| unreachable!("kein lokaler Start, keine Beobachtung"))));
        assert_eq!(local_events(&mut rx), 0, "attach ohne lokalen Start");
        assert!(runs.attach("orders", redirect(false), None, watching()));
        assert_eq!(local_events(&mut rx), 1, "attach");
        let shown = runs.get("orders").unwrap().redirect.unwrap();
        assert_eq!((shown.user.as_str(), shown.since_ms, shown.phase), ("anna", 42, Phase::Starting));
        assert_eq!(runs.find_redirected(&orders()).as_deref(), Some("orders"));

        // Ohne sichtbare Änderung (Phase, Verbindungen, App gesehen) keine Meldung.
        assert!(runs.observe("orders", false).is_some());
        assert_eq!(local_events(&mut rx), 0, "observe ohne Änderung");
        let (_, seen) = runs.observe("orders", true).unwrap();
        assert!(seen.app_seen_ms.is_some() && seen.app_seen.is_some());
        assert_eq!(local_events(&mut rx), 1, "observe: App gesehen");
        runs.observe("orders", true).unwrap();
        assert_eq!(local_events(&mut rx), 0, "observe: wieder gesehen, sonst gleich");
        assert!(runs.observe("unbekannt", true).is_none());

        assert_eq!(runs.mark_returning("orders"), Returning::Started);
        assert_eq!(local_events(&mut rx), 1, "mark_returning");
        assert!(runs.get("orders").unwrap().redirect.unwrap().returning_ms.is_some());
        assert_eq!(runs.mark_returning("orders"), Returning::Already);
        assert_eq!(local_events(&mut rx), 0, "mark_returning ein zweites Mal");

        assert_eq!(runs.end("orders", false).map(|r| r.user), Some("anna".to_string()));
        assert_eq!(local_events(&mut rx), 1, "end");
        assert!(runs.get("orders").unwrap().redirect.is_none());
        assert!(runs.end("orders", false).is_none());
        assert_eq!(local_events(&mut rx), 0, "end ohne Umleitung");

        runs.remove("orders");
        assert_eq!(local_events(&mut rx), 1, "remove");
        runs.remove("orders");
        assert_eq!(local_events(&mut rx), 0, "remove ohne lokalen Start");
        assert!(runs.list().is_empty());
    }

    #[tokio::test]
    async fn a_redirect_without_relay_or_watch_is_not_kept_open_on_the_way_back() {
        let runs = Runs::new(broadcast::channel(16).0);
        runs.upsert("a", &orders(), String::new(), Vec::new(), Vec::new());
        assert!(runs.attach("a", redirect(true), None, watching()));
        assert_eq!(runs.mark_returning("a"), Returning::Immediate, "nur gestoppt: kein Tunnel offen zu halten");

        runs.upsert("b", &orders(), String::new(), Vec::new(), Vec::new());
        assert!(runs.attach("b", redirect(false), None, Box::new(|| tokio::spawn(async {}))));
        for _ in 0..100 {
            tokio::task::yield_now().await;
        }
        assert_eq!(runs.mark_returning("b"), Returning::Immediate, "die Beobachtung läuft nicht mehr");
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
        // Die Beobachtung ist abgebrochen; ihr Ende schließt den Kanal.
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
        assert_eq!(local_events(&mut rx), 0, "remove_setup ohne Eintrag");
        assert!(settings.get().local.is_empty());
    }
}
