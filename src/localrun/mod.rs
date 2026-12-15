//! Local runs at runtime. This writes the env file, opens forwards to the services, redirects the
//! traffic from the cluster on request and brings it back.
//!
//! A local run is stored in the settings (`settings::LocalSetup`, set up in `setup`), with an id
//! like `orders-api`. `ocdeck local orders-api` (the step before the start in IntelliJ) calls
//! `prepare`. The forwards belong to no profile (`Owner::Local`) and are not remembered for the
//! next start.
//!
//! If the local app doesn't answer for ten minutes during a redirect, ocdeck brings the service
//! back to the cluster on its own. It does the same when ocdeck quits. Otherwise the service would
//! stay unreachable for everyone in the namespace.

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

/// When ocdeck quits, a prepare that is running may take this long to finish.
const SHUTDOWN_PREPARE: Duration = Duration::from_secs(30);
/// When ocdeck quits, bringing a service back may take this long. After that ocdeck quits anyway,
/// even if the service then stays redirected.
const SHUTDOWN_BACK: Duration = Duration::from_secs(15);

/// A service that the app reaches through a forward.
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

/// A prepared local run.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Run {
    pub id: String,
    #[serde(flatten)]
    pub workload: WorkloadRef,
    pub env_file: String,
    pub links: Vec<LinkState>,
    /// Names from the cluster that the app keeps (Kafka), with their target.
    pub hosts: Vec<HostRoute>,
    pub redirect: Option<Redirect>,
}

/// A local run in `Runs`. Its redirect is only in `live`, and `snapshot` reads it from there.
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

/// The local runs of this ocdeck process. `Runs` reports every change to the UI itself
/// (`Event::Local`), after it has released the lock.
#[derive(Clone)]
pub struct Runs(Arc<RunsInner>);

struct RunsInner {
    open: Mutex<HashMap<String, Entry>>,
    /// Only one prepare at a time. IntelliJ and the UI could start one at the same time.
    busy: tokio::sync::Mutex<()>,
    /// ocdeck is quitting, so no new redirects.
    closing: std::sync::atomic::AtomicBool,
    /// The addresses where ocdeck accepts connections for the Kafka names.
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

    /// Creates the local run `id` or enters new forwards and names. A redirect stays.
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

    /// Forgets the local run `id`. A redirect ends with it (see `Live`).
    pub fn remove(&self, id: &str) {
        let removed = self.0.open.lock().unwrap().remove(id);
        if removed.is_some() {
            drop(removed);
            self.changed();
        }
    }

    /// Stores a local run that was set up in the settings.
    pub fn save_setup(&self, settings: &SettingsStore, id: String, setup: LocalSetup) -> Result<(), Error> {
        settings.update(|s| {
            s.local.insert(id, setup);
        })?;
        self.changed();
        Ok(())
    }

    /// Forgets a local run that was set up. Returns what was set up.
    pub fn remove_setup(&self, settings: &SettingsStore, id: &str) -> Result<Option<LocalSetup>, Error> {
        let mut removed = None;
        settings.update(|s| removed = s.local.remove(id))?;
        if removed.is_some() {
            self.changed();
        }
        Ok(removed)
    }

    /// Opens and closes the addresses for the Kafka names as the local runs need them.
    /// Returns the ones that could not be opened.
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
        // An old redirect ends here (see `Drop for Live`), only after the lock.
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
        let marked =
            self.0.open.lock().unwrap().get_mut(id).and_then(|e| e.live.as_mut()).map_or(Returning::Immediate, Live::mark_returning);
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

/// What a redirect needs from ocdeck. Only parts of `App`, never `App` itself, because the watch
/// would otherwise keep it alive through `Runs`.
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

/// Prepare before the start. This fetches fresh values, opens forwards and redirects on request.
pub async fn prepare(app: &Arc<App>, id: &str) -> Result<Run, Error> {
    let _busy = app.local.0.busy.lock().await;
    if app.local.0.closing.load(Ordering::SeqCst) {
        return Err(Error::invalid("ocdeck is quitting right now."));
    }
    let setup = app.settings.get().local.get(id).cloned().ok_or_else(|| Error::missing(format!("There is no local run “{id}”.")))?;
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
        return Err(Error::io(format!("Kafka from the cluster can't be reached like this: {}", problems.join(" "))));
    }
    let run = match (setup.intercept, run.redirect.is_some()) {
        (true, false) => {
            live::start(&redirect_deps(app), id, w, &setup.ports, &computed.paths.dir).await?;
            app.local.get(id).unwrap_or(run)
        }
        // The redirect was turned off in the meantime.
        (false, true) => {
            back(app, id).await?;
            app.local.get(id).unwrap_or(run)
        }
        _ => run,
    };
    Ok(run)
}

/// Brings a redirected service back to the cluster, no matter who redirected it.
pub async fn restore(app: &Arc<App>, w: &WorkloadRef) -> Result<(), Error> {
    live::restore(&redirect_deps(app), w).await
}

/// “Back to the cluster” ends your own redirect. The forwards to the services stay
/// (see `takeover::live::back`).
pub async fn back(app: &Arc<App>, id: &str) -> Result<(), Error> {
    live::back(&redirect_deps(app), id).await
}

/// Ends a local run fully. The redirect comes back and the forwards close.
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

/// Closes forwards to services that no local run needs anymore.
async fn stop_unused_links(app: &Arc<App>) {
    let needed: Vec<String> = app.local.list().iter().flat_map(|r| r.links.iter().map(|l| l.forward_id.clone())).collect();
    let tunnels: Vec<String> = app.local.list().iter().filter_map(|r| r.redirect.as_ref().map(|x| x.forward_id.clone())).collect();
    for key in app.forwards.switched_on() {
        if key.owner == Owner::Local && !needed.contains(&key.forward) && !tunnels.contains(&key.forward) {
            app.forwards.stop(&key).await;
        }
    }
}

/// When ocdeck quits, this brings back all redirects. Otherwise the services would be unreachable.
/// A prepare that is running may still finish, but no new one starts.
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
}
