//! A redirect at runtime. This builds the tunnel, watches it, brings the service back on its own when
//! the app on the machine is missing for too long or the relay doesn't start, and switches back to
//! the cluster without a gap.
//!
//! The caller decides where the redirects are kept (`RedirectStore`, in ocdeck the local runs in
//! `localrun`). Everything else a redirect needs is in `Deps`. That way the flows here also run in
//! tests with a fake `oc` and fake time.

use std::{collections::BTreeMap, future::Future, path::Path, sync::Arc, time::Duration};

use serde::{Deserialize, Serialize};
use tokio::{net::TcpStream, task::JoinHandle, time::Instant};

use super::tunnel::{self, Pool};
use crate::{
    app::duration_from_env,
    cluster,
    forward::{ForwardManager, Key, Owner, Spec},
    kube::WorkloadRef,
    oc::{now_ms, Oc},
    ports, Error, ErrorKind,
};

/// How often ocdeck checks whether the local app answers.
pub const WATCH: Duration = Duration::from_secs(3);
/// How long the app on the machine may take to accept a connection. On your own machine that happens
/// right away or not at all, and a check should not get stuck on it.
pub const APP_ANSWER: Duration = Duration::from_millis(800);
/// One check in this many also looks at the workload in the cluster.
pub const CLUSTER_EVERY: u32 = 5;
/// While the relay starts, one check in this many looks whether its pods fail. That is more often
/// than `CLUSTER_EVERY`, because until the relay runs nobody reaches the service.
pub const RELAY_EVERY: u32 = 2;
/// If bringing the service back fails, the watch tries again after this time at the earliest. Every
/// attempt goes to the cluster.
pub const RESTORE_RETRY: Duration = Duration::from_secs(30);

/// ocdeck keeps the tunnel open at most this long when switching back.
pub const RETURN_WAIT: Duration = Duration::from_secs(300);

/// How long the local app may be missing during a redirect before ocdeck brings the service back.
pub const GONE_AFTER: Duration = Duration::from_secs(600);

/// The tests shorten the deadline through `OCDECK_LOCAL_GONE_SECS`.
pub fn gone_after() -> Duration {
    duration_from_env("OCDECK_LOCAL_GONE_SECS", GONE_AFTER)
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    /// The relay is starting in the pod, and the tunnel is not up yet.
    Starting,
    /// The tunnel is up, but the app on the machine doesn't answer.
    Waiting,
    /// Requests from the cluster go to the app on the machine.
    Active,
}

/// The state of the redirect.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Redirect {
    pub phase: Phase,
    /// Ports of the app in the pod and on the machine.
    pub ports: Vec<(u16, u16)>,
    /// Without ports, the pods are only stopped and nothing is passed on.
    pub stopped_only: bool,
    /// Forward to the relay (`Owner::Local`).
    pub forward_id: String,
    /// Who redirected. Together with `since_ms` this identifies the redirect in the cluster.
    pub user: String,
    pub since_ms: u64,
    /// Since when this ocdeck watches the redirect. The deadline without an app counts from then.
    #[serde(skip)]
    pub watched_from: Option<Instant>,
    /// When the local app last answered.
    pub app_seen_ms: Option<u64>,
    /// Like `app_seen_ms`, for the deadlines. The machine's clock can jump, this one can't.
    #[serde(skip)]
    pub app_seen: Option<Instant>,
    /// Connections from the cluster that went to the app so far.
    pub served: u64,
    /// ocdeck brings the service back after this many seconds without the app.
    pub gone_after_secs: u64,
    /// Since when the service is switching back to the cluster. The tunnel stays open until its pods
    /// are ready, so everything keeps arriving.
    pub returning_ms: Option<u64>,
    /// Like `returning_ms`, for the deadline `RETURN_WAIT`.
    #[serde(skip)]
    pub returning_at: Option<Instant>,
}

impl Redirect {
    /// Records a check, with what the tunnel saw and whether the app on the machine answers. Returns
    /// whether something changed that the UI shows. The time alone changes with every check.
    pub fn observe(&mut self, pool: Option<&Pool>, app_up: bool) -> bool {
        let shown = |r: &Redirect| (r.phase, r.served, r.app_seen_ms.is_some());
        let before = shown(self);
        let now = Instant::now();
        if app_up {
            self.app_seen = Some(now);
            self.app_seen_ms = Some(now_ms());
        }
        // Connections through the tunnel count too. They see an app that only ran briefly.
        if let Some((tunnel_seen, tunnel_seen_ms)) = pool.and_then(Pool::app_seen) {
            if self.app_seen.is_none_or(|prev| tunnel_seen > prev) {
                self.app_seen = Some(tunnel_seen);
                self.app_seen_ms = Some(tunnel_seen_ms);
            }
        }
        self.served = pool.map_or(0, |p| p.served.load(std::sync::atomic::Ordering::SeqCst));
        let connected = pool.is_some_and(Pool::connected);
        self.phase = if self.stopped_only || (connected && app_up) {
            Phase::Active
        } else if connected {
            Phase::Waiting
        } else {
            Phase::Starting
        };
        shown(self) != before
    }

    /// Has the app been missing so long that ocdeck brings the service back? The deadline runs from
    /// when the app last answered, at the earliest from when the watch began.
    pub fn app_gone(&self, now: Instant) -> bool {
        let since = match (self.app_seen, self.watched_from) {
            (Some(a), Some(w)) => a.max(w),
            (Some(a), None) => a,
            (None, Some(w)) => w,
            (None, None) => now,
        };
        now.saturating_duration_since(since) >= Duration::from_secs(self.gone_after_secs)
    }
}

/// What `mark_returning` found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Returning {
    /// The switch back starts now. The tunnel stays open.
    Started,
    /// The switch back was already running. The tunnel stays open.
    Already,
    /// Without a running watch or tunnel there is nothing to keep open, so let go right away.
    Immediate,
}

/// A running redirect with its state, the tunnel and the watch. When it is dropped, the tunnel and the
/// watch end with it.
pub struct Live {
    pub state: Redirect,
    pool: Option<(Arc<Pool>, JoinHandle<()>)>,
    watch: Option<JoinHandle<()>>,
}

impl Live {
    pub fn new(state: Redirect, pool: Option<(Arc<Pool>, JoinHandle<()>)>, watch: Option<JoinHandle<()>>) -> Self {
        Self { state, pool, watch }
    }

    /// Records a check (see `Redirect::observe`).
    pub fn observe(&mut self, app_up: bool) -> bool {
        let pool = self.pool.as_ref().map(|(p, _)| p.as_ref());
        self.state.observe(pool, app_up)
    }

    /// The service switches back to the cluster. The tunnel stays open until the watch closes it (see
    /// `Returning`).
    pub fn mark_returning(&mut self) -> Returning {
        let watching = self.watch.as_ref().is_some_and(|t| !t.is_finished());
        if !watching || self.state.stopped_only {
            return Returning::Immediate;
        }
        if self.state.returning_ms.is_some() {
            return Returning::Already;
        }
        self.state.returning_ms = Some(now_ms());
        self.state.returning_at = Some(Instant::now());
        Returning::Started
    }

    /// Lets go of the redirect and ends the tunnel and the watch. `from_watch` means the call comes
    /// from the watch itself, which must not abort itself on the way. The forward to the relay of the
    /// returned redirect is still open.
    pub fn end(mut self, from_watch: bool) -> Redirect {
        if let Some((_, task)) = self.pool.take() {
            task.abort();
        }
        if let Some(task) = self.watch.take() {
            if !from_watch {
                task.abort();
            }
        }
        self.state.clone()
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        if let Some((_, task)) = self.pool.take() {
            task.abort();
        }
        if let Some(task) = self.watch.take() {
            task.abort();
        }
    }
}

/// Where the running redirects are kept, by the ID of their local run. The store itself reports every
/// change to the UI.
pub trait RedirectStore: Send + Sync + 'static {
    /// The workload of a local run and its redirect, if one is running.
    fn get(&self, id: &str) -> Option<(WorkloadRef, Option<Redirect>)>;
    /// The ID of the local run that is redirecting `w` right now.
    fn find_redirected(&self, w: &WorkloadRef) -> Option<String>;
    /// Attaches a redirect to the local run `id` and starts its watch with `spawn_watch`. An old
    /// redirect there ends. `false` means the local run doesn't exist (anymore), nothing was attached
    /// and `spawn_watch` was never called.
    fn attach(
        &self,
        id: &str,
        redirect: Redirect,
        pool: Option<(Arc<Pool>, JoinHandle<()>)>,
        spawn_watch: Box<dyn FnOnce() -> JoinHandle<()> + Send>,
    ) -> bool;
    /// Records a check (see `Live::observe`). `None` means the redirect is over.
    fn observe(&self, id: &str, app_up: bool) -> Option<(WorkloadRef, Redirect)>;
    /// See `Live::mark_returning`. Without a redirect it is `Returning::Immediate`.
    fn mark_returning(&self, id: &str) -> Returning;
    /// Lets go of the redirect (see `Live::end`), or `None` if none was running.
    fn end(&self, id: &str, from_watch: bool) -> Option<Redirect>;
}

/// What a redirect needs from ocdeck.
#[derive(Clone)]
pub struct Deps {
    pub oc: Arc<Oc>,
    pub forwards: ForwardManager,
    pub store: Arc<dyn RedirectStore>,
    /// Points out a problem (see `App::alert`).
    pub alert: Arc<dyn Fn(String) + Send + Sync>,
    /// See `SettingsStore::ensure_writable`.
    pub ensure_writable: Arc<dyn Fn(&str) -> Result<(), Error> + Send + Sync>,
}

/// Redirects traffic from the cluster to the local app and attaches the redirect to the local run
/// `id`. `local_ports` maps ports of the app to other local ports. `scratch` is a folder for files on
/// the way.
pub async fn start(deps: &Deps, id: &str, w: &WorkloadRef, local_ports: &BTreeMap<u16, u16>, scratch: &Path) -> Result<(), Error> {
    (deps.ensure_writable)(w.context())?;
    let user = cluster::whoami(&deps.oc, w.context()).await?;
    // Before the redirect, because after it nothing should fail that would leave the service redirected.
    let tunnel_port = ports::free()?;
    let old = super::redirect(&deps.oc, w, &user, scratch).await?;
    let forward_id = format!("{}|tunnel", w.key());
    // Only stopped, without a relay. No port, no tunnel, nothing for the readiness.
    let (app_ports, pool, ready_local) = match &old.relay {
        None => (Vec::new(), None, None),
        Some(relay) => {
            let app_ports: Vec<(u16, u16)> = relay.ports.iter().map(|p| (*p, local_ports.get(p).copied().unwrap_or(*p))).collect();
            deps.forwards.launch(Spec {
                key: Key::new(Owner::Local, &forward_id),
                context: w.context().to_string(),
                namespace: w.namespace().to_string(),
                target: w.target(),
                remote_port: relay.tunnel,
                local_port: tunnel_port,
                host: None,
                choose: super::is_relay_pod,
                drain: true,
            });
            let state = Arc::new(Pool::default());
            let task = tunnel::spawn_pool(tunnel_port, app_ports.iter().copied().collect(), state.clone());
            let ready_local = app_ports.iter().find(|(p, _)| *p == relay.ready).map(|(_, l)| *l);
            (app_ports, Some((state, task)), ready_local)
        }
    };
    let redirect = Redirect {
        phase: Phase::Starting,
        stopped_only: old.relay.is_none(),
        ports: app_ports,
        forward_id,
        user: old.user.clone(),
        since_ms: old.since,
        watched_from: Some(Instant::now()),
        app_seen_ms: None,
        app_seen: None,
        served: 0,
        gone_after_secs: gone_after().as_secs(),
        returning_ms: None,
        returning_at: None,
    };
    // If `pool` goes to the store and nothing gets attached there, the tunnel must still end.
    let pool_abort = pool.as_ref().map(|(_, task)| task.abort_handle());
    let (watch_deps, watch_id) = (deps.clone(), id.to_string());
    let spawn_watch = Box::new(move || tokio::spawn(watch(watch_deps, watch_id, ready_local)));
    if deps.store.attach(id, redirect.clone(), pool, spawn_watch) {
        return Ok(());
    }
    // Stopped in the meantime. Without a watch the service would stay redirected, so bring it back right away.
    if let Some(task) = pool_abort {
        task.abort();
    }
    deps.forwards.stop(&Key::new(Owner::Local, &redirect.forward_id)).await;
    if let Err(e) = restore_own(deps, w, &redirect).await {
        (deps.alert)(format!("{} could not be brought back to the cluster ({e}) and stays redirected.", w.name()));
    }
    Err(Error::invalid("The local run was stopped in the meantime."))
}

/// Watches a redirect for its phase, whether the app is there or gone, and whether the workload is still redirected.
async fn watch(deps: Deps, id: String, ready_local: Option<u16>) {
    let probe =
        |port: u16| async move { tokio::time::timeout(APP_ANSWER, TcpStream::connect(("127.0.0.1", port))).await.is_ok_and(|r| r.is_ok()) };
    watch_with(deps, id, ready_local, probe).await;
}

/// Like `watch`. `probe` checks whether the app answers on the local port.
pub(crate) async fn watch_with<F, Fut>(deps: Deps, id: String, ready_local: Option<u16>, probe: F)
where
    F: Fn(u16) -> Fut,
    Fut: Future<Output = bool>,
{
    let mut round: u32 = 0;
    // If bringing the service back fails, the watch tries again later and reports it once.
    let mut retry_at: Option<Instant> = None;
    let mut warned = false;
    loop {
        tokio::time::sleep(WATCH).await;
        round = round.wrapping_add(1);
        let app_up = match ready_local {
            Some(port) => probe(port).await,
            None => false,
        };
        let Some((w, r)) = deps.store.observe(&id, app_up) else { return };

        // On the way back. Close the tunnel as soon as no pod with the relay runs anymore.
        if let Some(since) = r.returning_at {
            if Instant::now().saturating_duration_since(since) >= RETURN_WAIT || !relays_left(&deps, &w).await {
                detach(&deps, &id, true).await;
                return;
            }
            continue;
        }

        if let Some(text) = restore_reason(&deps, &w, &r, app_up, round).await {
            if retry_at.is_some_and(|t| Instant::now() < t) {
                continue;
            }
            match finish(&deps, &id, true, text).await {
                Ok(()) => return,
                Err(e) => {
                    retry_at = Some(Instant::now() + RESTORE_RETRY);
                    if !std::mem::replace(&mut warned, true) {
                        (deps.alert)(format!("{} could not be brought back to the cluster ({e}). ocdeck keeps trying.", w.name()));
                    }
                    continue;
                }
            }
        }
        if round.is_multiple_of(CLUSTER_EVERY) {
            if let Some(text) = no_longer_ours(&deps, &w, &r).await {
                let _ = finish(&deps, &id, false, text).await;
                return;
            }
        }
    }
}

/// Does a pod with the relay still run? If that can't be checked, the answer is yes. Then the tunnel
/// stays open, at most for `RETURN_WAIT`.
async fn relays_left(deps: &Deps, w: &WorkloadRef) -> bool {
    match w.get(&deps.oc).await {
        Ok(workload) => w.pods(&deps.oc, &workload).await.map_or(true, |pods| super::has_relay_pods(&pods)),
        Err(e) => e.kind != ErrorKind::NotFound,
    }
}

/// Why ocdeck brings the service back on its own. Either the app is missing for too long, or the
/// relay doesn't start.
async fn restore_reason(deps: &Deps, w: &WorkloadRef, r: &Redirect, app_up: bool, round: u32) -> Option<String> {
    let name = w.name();
    if !r.stopped_only && !app_up && r.app_gone(Instant::now()) {
        let secs = r.gone_after_secs;
        let minutes = (secs + 30) / 60;
        let how_long = match minutes {
            0 if secs == 1 => "1 second".to_string(),
            0 => format!("{secs} seconds"),
            1 => "1 minute".to_string(),
            _ => format!("{minutes} minutes"),
        };
        return Some(format!("{name} is running in the cluster again. Your local app did not answer for {how_long}."));
    }
    if r.phase == Phase::Starting && round.is_multiple_of(RELAY_EVERY) {
        let workload = w.get(&deps.oc).await.ok()?;
        let pods = w.pods(&deps.oc, &workload).await.unwrap_or_default();
        return super::relay_problem(&pods).map(|problem| format!("{name} is running in the cluster again. {problem}"));
    }
    None
}

/// What ocdeck reports when the redirect in the cluster is no longer its own. Someone may have
/// brought the service back and redirected it themselves.
async fn no_longer_ours(deps: &Deps, w: &WorkloadRef, r: &Redirect) -> Option<String> {
    let name = w.name();
    match w.get(&deps.oc).await {
        Ok(workload) => match super::mark(&workload) {
            Some(m) if m.user == r.user && m.since == r.since_ms => None,
            Some(m) => Some(format!("{name} was brought back and is now running on {}'s machine.", m.user)),
            None => Some(format!("{name} was brought back to the cluster.")),
        },
        Err(e) if e.kind == ErrorKind::NotFound => Some(format!("{name} no longer exists in the cluster.")),
        Err(_) => None,
    }
}

/// Brings a redirected service back to the cluster, no matter who redirected it.
pub async fn restore(deps: &Deps, w: &WorkloadRef) -> Result<(), Error> {
    match deps.store.find_redirected(w) {
        Some(id) => back(deps, &id).await,
        None => restore_workload(deps, w, None).await,
    }
}

/// Brings a workload back to the cluster (see `takeover::restore`) and reports what is still missing
/// afterwards.
async fn restore_workload(deps: &Deps, w: &WorkloadRef, expected: Option<(&str, u64)>) -> Result<(), Error> {
    if let Some(problem) = super::restore(&deps.oc, w, expected).await? {
        (deps.alert)(problem);
    }
    Ok(())
}

/// Brings the workload back to the cluster from this ocdeck's own redirect.
async fn restore_own(deps: &Deps, w: &WorkloadRef, r: &Redirect) -> Result<(), Error> {
    match restore_workload(deps, w, Some((&r.user, r.since_ms))).await {
        // The workload no longer exists, so there is nothing to bring back.
        Err(e) if e.kind == ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

/// Ends the redirect in this ocdeck. With `restore` it brings the workload back first. That happens
/// while the tunnel is still up, so everything keeps arriving until the app's pods are ready. If
/// bringing back fails, the redirect stays.
async fn finish(deps: &Deps, id: &str, restore: bool, notice: String) -> Result<(), Error> {
    let Some((w, Some(r))) = deps.store.get(id) else { return Ok(()) };
    if restore {
        restore_own(deps, &w, &r).await?;
    }
    detach(deps, id, true).await;
    (deps.alert)(notice);
    Ok(())
}

/// Lets go of the redirect in this ocdeck (see `Live::end`) and closes the forward to the relay.
pub async fn detach(deps: &Deps, id: &str, from_watch: bool) {
    if let Some(r) = deps.store.end(id, from_watch) {
        deps.forwards.stop(&Key::new(Owner::Local, r.forward_id)).await;
    }
}

/// “Back to the cluster” ends this ocdeck's own redirect, and the forwards to the services stay. The
/// tunnel stays open until the app's pods are ready (see `watch`), so the switch has no gap while
/// the app on the machine still runs. If bringing back fails, the redirect stays.
pub async fn back(deps: &Deps, id: &str) -> Result<(), Error> {
    let (w, r) = deps.store.get(id).ok_or_else(|| Error::invalid(format!("The local run “{id}” is not running.")))?;
    let Some(r) = r else { return Ok(()) };
    if r.returning_ms.is_some() {
        return Ok(());
    }
    restore_own(deps, &w, &r).await?;
    // A concurrent “back” may have started the switch already. Then the tunnel stays open.
    if deps.store.mark_returning(id) == Returning::Immediate {
        detach(deps, id, false).await;
    }
    Ok(())
}

#[cfg(test)]
#[path = "../../tests/unit/takeover/live.tests.rs"]
mod tests;
