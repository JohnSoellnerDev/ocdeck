//! Lokale Starts zur Laufzeit: Env-Datei schreiben, Forwards zu den Diensten öffnen, auf Wunsch den
//! Verkehr aus dem Cluster umleiten und wieder zurückholen.
//!
//! Ein lokaler Start ist in den Einstellungen gemerkt (`settings::LocalSetup`, eingerichtet in
//! `setup`), mit einer Kennung wie `orders-api`. `ocdeck local orders-api` (der Schritt vor dem
//! Start in IntelliJ) ruft `prepare` auf. Die Forwards laufen unter dem Profil `local`, das nicht
//! für den nächsten Start gemerkt wird.
//!
//! Antwortet die lokale App beim Umleiten zehn Minuten lang nicht, holt ocdeck den Dienst von
//! selbst zurück in den Cluster; beim Beenden von ocdeck ebenso. Sonst bliebe der Dienst für alle
//! im Namespace unerreichbar.

mod setup;

use std::{
    collections::{BTreeMap, HashMap},
    net::{SocketAddrV4, TcpListener},
    sync::{Arc, Mutex},
    time::Duration,
};

use serde::Serialize;
use serde_json::Value;
use tokio::{net::TcpStream, task::JoinHandle};

use crate::{
    app::{duration_from_env, App},
    cluster, debug,
    events::Event,
    forward::Extra,
    hosts::{self, Target},
    kube::{self, WorkloadRef},
    local::{self, HostRoute, Link},
    oc::now_ms,
    takeover::{self, Pool},
    Error, ErrorKind,
};
use setup::{compute, write};

pub use setup::{preview, remove, save, valid_id, Choice, Preview, Saved};

/// Profil der Forwards von lokalen Starts beim `ForwardManager`.
pub const FORWARD_PROFILE: &str = "local";
/// So oft sieht ocdeck nach, ob die lokale App antwortet.
const WATCH: Duration = Duration::from_secs(3);
/// Jeder so vielte Blick prüft auch den Workload im Cluster.
const CLUSTER_EVERY: u32 = 5;

/// So lange hält ocdeck den Tunnel beim Zurückwechseln höchstens offen.
const RETURN_WAIT: Duration = Duration::from_secs(300);

/// So lange darf die lokale App beim Umleiten fehlen, bevor ocdeck zurückholt.
const GONE_AFTER: Duration = Duration::from_secs(600);

fn gone_after() -> Duration {
    duration_from_env("OCDECK_LOCAL_GONE_SECS", GONE_AFTER)
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    /// Der Weiterleiter startet im Pod, der Tunnel steht noch nicht.
    Starting,
    /// Der Tunnel steht, die App auf dem Rechner antwortet nicht.
    Waiting,
    /// Anfragen aus dem Cluster gehen an die App auf dem Rechner.
    Active,
}

/// Wie es um die Umleitung steht.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Redirect {
    pub phase: Phase,
    /// Ports der App im Pod und auf dem Rechner.
    pub ports: Vec<(u16, u16)>,
    /// Ohne Ports: Die Pods sind nur gestoppt, nichts wird weitergeleitet.
    pub stopped_only: bool,
    /// Forward zum Weiterleiter (Profil `local`).
    pub forward_id: String,
    /// Wer umgeleitet hat; mit `since_ms` die Kennung dieser Umleitung im Cluster.
    pub user: String,
    pub since_ms: u64,
    /// Seit wann dieses ocdeck die Umleitung beobachtet; ab da zählt die Frist ohne App.
    #[serde(skip)]
    pub watched_from_ms: u64,
    /// Zuletzt hat die lokale App geantwortet.
    pub app_seen_ms: Option<u64>,
    /// Verbindungen aus dem Cluster, die schon zur App gingen.
    pub served: u64,
    /// Nach so vielen Sekunden ohne App holt ocdeck zurück.
    pub gone_after_secs: u64,
    /// Seit wann der Dienst zurück in den Cluster wechselt. Bis seine Pods bereit sind, bleibt der
    /// Tunnel offen, damit weiter alles ankommt.
    pub returning_ms: Option<u64>,
}

/// Ein Dienst, den die App über einen Forward erreicht.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct LinkState {
    #[serde(flatten)]
    pub link: Link,
    pub forward_id: String,
}

/// Ein vorbereiteter lokaler Start.
#[derive(Clone, Debug, PartialEq, Serialize)]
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

struct Entry {
    run: Run,
    pool: Option<(Arc<Pool>, JoinHandle<()>)>,
    watch: Option<JoinHandle<()>>,
}

impl Entry {
    fn end_redirect(&mut self) {
        if let Some((_, task)) = self.pool.take() {
            task.abort();
        }
        if let Some(task) = self.watch.take() {
            task.abort();
        }
        self.run.redirect = None;
    }
}

impl Drop for Entry {
    fn drop(&mut self) {
        self.end_redirect();
    }
}

/// Die lokalen Starts dieses Laufs von ocdeck.
#[derive(Default)]
pub struct Runs {
    open: Mutex<HashMap<String, Entry>>,
    /// Immer nur ein Vorbereiten auf einmal; IntelliJ und die Oberfläche könnten gleichzeitig.
    busy: tokio::sync::Mutex<()>,
    /// ocdeck wird beendet: keine neuen Umleitungen mehr.
    closing: std::sync::atomic::AtomicBool,
    /// Die Adressen, an denen ocdeck für die Namen von Kafka annimmt.
    routers: hosts::Routers,
}

impl Runs {
    pub fn list(&self) -> Vec<Run> {
        let mut out: Vec<Run> = self.open.lock().unwrap().values().map(|e| e.run.clone()).collect();
        out.sort_by(|a, b| a.id.cmp(&b.id));
        out
    }

    pub fn get(&self, id: &str) -> Option<Run> {
        self.open.lock().unwrap().get(id).map(|e| e.run.clone())
    }
}

fn link_forward_id(context: &str, link: &Link) -> String {
    format!("{context}|{}|{}:{}", link.namespace, link.target(), link.port)
}

fn free_port() -> Result<u16, Error> {
    TcpListener::bind(("127.0.0.1", 0)).and_then(|l| l.local_addr()).map(|a| a.port()).map_err(|e| Error::io(format!("Kein freier lokaler Port: {e}")))
}

/// Öffnet und schließt die Adressen für die Namen von Kafka, wie es die lokalen Starts brauchen.
/// Gibt zurück, welche sich nicht öffnen ließen.
fn sync_routers(app: &App) -> Vec<String> {
    let distinct = hosts::distinct_loopback();
    let mut wanted: HashMap<SocketAddrV4, Vec<Target>> = HashMap::new();
    for run in app.local.list() {
        for (addr, target) in hosts::listeners(&run.hosts, distinct) {
            wanted.entry(addr).or_default().push(target);
        }
    }
    app.local.routers.sync(wanted)
}

/// Vorbereiten vor dem Start: Werte frisch holen, Forwards öffnen, auf Wunsch umleiten.
pub async fn prepare(app: &Arc<App>, id: &str) -> Result<Run, Error> {
    let _busy = app.local.busy.lock().await;
    if app.local.closing.load(std::sync::atomic::Ordering::SeqCst) {
        return Err(Error::invalid("ocdeck wird gerade beendet."));
    }
    let setup = app.settings.get().local.get(id).cloned().ok_or_else(|| Error::missing(format!("Einen lokalen Start „{id}“ gibt es nicht.")))?;
    let w = setup.workload().ok_or_else(|| Error::invalid(format!("Der lokale Start „{id}“ nennt keinen gültigen Workload.")))?;
    let computed = compute(app, id, &w, &setup.ports).await?;
    write(&computed, &w)?;

    let links: Vec<LinkState> = computed
        .plan
        .links
        .iter()
        .map(|l| LinkState { link: l.clone(), forward_id: link_forward_id(&w.context, l) })
        .collect();
    for l in &links {
        let key = (FORWARD_PROFILE.to_string(), l.forward_id.clone());
        let link = &l.link;
        let extra = Extra { context: &w.context, namespace: &link.namespace, target: &link.target(), remote_port: link.port, local_port: link.local_port, choose: kube::is_ready, drain: false };
        app.forwards.start_extra(key, extra);
    }
    let run = {
        let mut open = app.local.open.lock().unwrap();
        let entry = open.entry(id.to_string()).or_insert_with(|| Entry {
            run: Run {
                id: id.to_string(),
                workload: w.clone(),
                env_file: local::slash_path(&computed.env_file),
                links: Vec::new(),
                hosts: Vec::new(),
                redirect: None,
            },
            pool: None,
            watch: None,
        });
        entry.run.links = links;
        entry.run.hosts = computed.plan.hosts.clone();
        entry.run.clone()
    };
    let problems = sync_routers(app);
    stop_unused_links(app).await;
    if !problems.is_empty() {
        return Err(Error::io(format!("Kafka aus dem Cluster ist so nicht erreichbar: {}", problems.join(" "))));
    }
    let run = match (setup.intercept, run.redirect.is_some()) {
        (true, false) => start_redirect(app, id, &w, &setup.ports, &computed.workload).await?,
        // Umleiten ist inzwischen abgewählt.
        (false, true) => {
            back(app, id).await?;
            app.local.get(id).unwrap_or(run)
        }
        _ => run,
    };
    let _ = app.events.send(Event::Local);
    Ok(run)
}

/// Leitet den Verkehr aus dem Cluster zur lokalen App um.
async fn start_redirect(app: &Arc<App>, id: &str, w: &WorkloadRef, local_ports: &BTreeMap<u16, u16>, workload: &Value) -> Result<Run, Error> {
    app.settings.ensure_writable(&w.context)?;
    let user = cluster::whoami(&app.oc, &w.context).await?;
    let (patch, old) = takeover::start_patch(workload, &user, now_ms())?;
    // Vor dem Patch: Danach soll nichts mehr scheitern, was den Dienst umgeleitet zurückließe.
    let tunnel = free_port()?;
    if let Some(patch) = patch {
        if !old.ports.is_empty() {
            let scratch = app.config_dir.join("local");
            takeover::put_configmap(&app.oc, w, workload, &scratch).await?;
        }
        debug::apply(&app.oc, w, &patch).await?;
    }
    let ports: Vec<(u16, u16)> = old.ports.iter().map(|p| (*p, local_ports.get(p).copied().unwrap_or(*p))).collect();
    let forward_id = format!("{}|tunnel", w.key());
    let mut pool = None;
    if !old.ports.is_empty() {
        let key = (FORWARD_PROFILE.to_string(), forward_id.clone());
        let extra = Extra { context: &w.context, namespace: &w.namespace, target: &w.target(), remote_port: old.tunnel, local_port: tunnel, choose: takeover::is_relay_pod, drain: true };
        app.forwards.start_extra(key, extra);
        let state = Arc::new(Pool::default());
        let task = takeover::spawn_pool(tunnel, ports.iter().copied().collect(), state.clone());
        pool = Some((state, task));
    }
    let ready_local = ports.iter().find(|(p, _)| *p == old.ready).map(|(_, l)| *l);
    let redirect = Redirect {
        phase: Phase::Starting,
        stopped_only: old.ports.is_empty(),
        ports,
        forward_id,
        user: old.user.clone(),
        since_ms: old.since,
        watched_from_ms: now_ms(),
        app_seen_ms: None,
        served: 0,
        gone_after_secs: gone_after().as_secs(),
        returning_ms: None,
    };
    let attached = {
        let mut open = app.local.open.lock().unwrap();
        open.get_mut(id).map(|entry| {
            entry.end_redirect();
            entry.run.redirect = Some(redirect.clone());
            entry.pool = pool.take();
            entry.watch = Some(tokio::spawn(watch(app.clone(), id.to_string(), ready_local)));
            entry.run.clone()
        })
    };
    match attached {
        Some(run) => Ok(run),
        None => {
            // Inzwischen beendet: Ohne Beobachtung bliebe der Dienst umgeleitet, also gleich zurück.
            if let Some((_, task)) = pool {
                task.abort();
            }
            app.forwards.stop_forward(FORWARD_PROFILE, &redirect.forward_id).await;
            app.forwards.forget_forward(FORWARD_PROFILE, &redirect.forward_id);
            if let Err(e) = restore_own(app, w, &redirect).await {
                app.alert(format!("{} ließ sich nicht zurück in den Cluster holen ({e}) und bleibt umgeleitet.", w.name));
            }
            Err(Error::invalid("Der lokale Start wurde inzwischen beendet."))
        }
    }
}

/// Beobachtet eine Umleitung: Phase, App da oder weg, Workload noch umgeleitet.
async fn watch(app: Arc<App>, id: String, ready_local: Option<u16>) {
    let gone = gone_after();
    let mut round: u32 = 0;
    // Scheitert das Zurückholen, versucht es die Beobachtung später wieder und meldet es einmal.
    let mut retry_at: u64 = 0;
    let mut warned = false;
    loop {
        tokio::time::sleep(WATCH).await;
        round = round.wrapping_add(1);
        let app_up = match ready_local {
            Some(port) => tokio::time::timeout(Duration::from_millis(800), TcpStream::connect(("127.0.0.1", port))).await.is_ok_and(|r| r.is_ok()),
            None => false,
        };
        let (changed, reference, starting, run, redirect) = {
            let mut open = app.local.open.lock().unwrap();
            let Some(entry) = open.get_mut(&id) else { return };
            let connected = entry.pool.as_ref().is_some_and(|(p, _)| p.connected());
            let served = entry.pool.as_ref().map_or(0, |(p, _)| p.served.load(std::sync::atomic::Ordering::SeqCst));
            // Auch Verbindungen über den Tunnel zählen: Sie sehen eine App, die nur kurz lief.
            let tunnel_seen = entry.pool.as_ref().map_or(0, |(p, _)| p.app_ms.load(std::sync::atomic::Ordering::SeqCst));
            let Some(r) = entry.run.redirect.as_mut() else { return };
            let before = r.clone();
            if app_up {
                r.app_seen_ms = Some(now_ms());
            }
            if tunnel_seen > r.app_seen_ms.unwrap_or(0) {
                r.app_seen_ms = Some(tunnel_seen);
            }
            r.served = served;
            r.phase = if r.stopped_only || (connected && app_up) {
                Phase::Active
            } else if connected {
                Phase::Waiting
            } else {
                Phase::Starting
            };
            // Nur Phase und Zähler melden; der Zeitpunkt allein ändert sich bei jedem Blick.
            let changed = r.phase != before.phase || r.served != before.served || r.app_seen_ms.is_some() != before.app_seen_ms.is_some();
            let reference = r.app_seen_ms.unwrap_or(0).max(r.watched_from_ms);
            let starting = r.phase == Phase::Starting;
            let redirect = r.clone();
            (changed, reference, starting, entry.run.clone(), redirect)
        };
        if changed {
            let _ = app.events.send(Event::Local);
        }
        let (w, name) = (&run.workload, &run.workload.name);

        // Auf dem Weg zurück: Tunnel zu, sobald kein Pod mit Weiterleiter mehr läuft.
        if let Some(since) = redirect.returning_ms {
            // Lässt sich das nicht nachsehen, bleibt der Tunnel offen, längstens `RETURN_WAIT`.
            let relays_left = match w.get(&app.oc).await {
                Ok(workload) => {
                    kube::pods_of(&app.oc, &w.context, &w.namespace, &workload).await.map_or(true, |pods| takeover::has_relay_pods(&pods))
                }
                Err(e) => e.kind != ErrorKind::NotFound,
            };
            if !relays_left || now_ms().saturating_sub(since) >= RETURN_WAIT.as_millis() as u64 {
                detach(&app, &id, true).await;
                return;
            }
            continue;
        }

        // Zurückholen, weil die App zu lange fehlt oder der Weiterleiter nicht startet.
        let mut reason: Option<String> = None;
        if !redirect.stopped_only && !app_up && now_ms().saturating_sub(reference) >= gone.as_millis() as u64 {
            let minutes = (gone.as_secs() + 30) / 60;
            let why = if minutes >= 1 { format!("{minutes} Minuten") } else { format!("{} Sekunden", gone.as_secs()) };
            reason = Some(format!("{name} läuft wieder im Cluster: Deine lokale App hat {why} lang nicht geantwortet."));
        } else if starting && round % 2 == 0 {
            if let Ok(workload) = w.get(&app.oc).await {
                let pods = kube::pods_of(&app.oc, &w.context, &w.namespace, &workload).await.unwrap_or_default();
                if let Some(problem) = takeover::relay_problem(&pods) {
                    reason = Some(format!("{name} läuft wieder im Cluster. {problem}"));
                }
            }
        }
        if let Some(text) = reason {
            if now_ms() < retry_at {
                continue;
            }
            match finish(&app, &id, true, text).await {
                Ok(()) => return,
                Err(e) => {
                    retry_at = now_ms() + 30_000;
                    if !std::mem::replace(&mut warned, true) {
                        app.alert(format!("{name} ließ sich nicht zurück in den Cluster holen ({e}). ocdeck versucht es weiter."));
                    }
                    continue;
                }
            }
        }
        // Noch die eigene Umleitung? Jemand kann zurückgeholt und selbst umgeleitet haben.
        if round % CLUSTER_EVERY == 0 {
            let ours = |b: &takeover::Before| b.user == redirect.user && b.since == redirect.since_ms;
            let message = match w.get(&app.oc).await {
                Ok(workload) => match takeover::before(&workload) {
                    Some(b) if ours(&b) => None,
                    Some(b) => Some(format!("{name} wurde zurückgeholt und läuft jetzt lokal bei {}.", b.user)),
                    None => Some(format!("{name} wurde zurück in den Cluster geholt.")),
                },
                Err(e) if e.kind == ErrorKind::NotFound => Some(format!("{name} gibt es im Cluster nicht mehr.")),
                Err(_) => None,
            };
            if let Some(text) = message {
                let _ = finish(&app, &id, false, text).await;
                return;
            }
        }
    }
}

/// Holt einen umgeleiteten Dienst zurück in den Cluster, egal wer ihn umgeleitet hat.
pub async fn restore(app: &Arc<App>, w: &WorkloadRef) -> Result<(), Error> {
    let mine = app.local.list().into_iter().find(|r| &r.workload == w && r.redirect.is_some());
    match mine {
        Some(run) => back(app, &run.id).await?,
        None => restore_workload(app, w, None).await?,
    }
    let _ = app.events.send(Event::Local);
    Ok(())
}

/// Holt einen Workload zurück in den Cluster (siehe `takeover::restore`) und meldet, was danach
/// noch fehlt.
async fn restore_workload(app: &App, w: &WorkloadRef, expected: Option<(&str, u64)>) -> Result<(), Error> {
    if let Some(problem) = takeover::restore(&app.oc, w, expected).await? {
        app.alert(problem);
    }
    Ok(())
}

/// Holt den Workload aus der eigenen Umleitung zurück in den Cluster.
async fn restore_own(app: &App, w: &WorkloadRef, r: &Redirect) -> Result<(), Error> {
    match restore_workload(app, w, Some((&r.user, r.since_ms))).await {
        // Den Workload gibt es nicht mehr: nichts zurückzuholen.
        Err(e) if e.kind == ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

/// Beendet die Umleitung in diesem ocdeck; mit `restore` holt es den Workload vorher zurück. Das
/// geschieht, solange der Tunnel noch steht: Bis die Pods der App bereit sind, kommt weiter alles an.
/// Scheitert das Zurückholen, bleibt die Umleitung bestehen.
async fn finish(app: &Arc<App>, id: &str, restore: bool, notice: String) -> Result<(), Error> {
    let Some(run) = app.local.get(id) else { return Ok(()) };
    let Some(r) = run.redirect.clone() else { return Ok(()) };
    if restore {
        restore_own(app, &run.workload, &r).await?;
    }
    detach(app, id, true).await;
    app.alert(notice);
    Ok(())
}

/// Löst die Umleitung in diesem ocdeck: Tunnel zu, Beobachtung aus. `from_watch`: Aufruf aus der
/// Beobachtung selbst, die sich dabei nicht abbrechen darf.
async fn detach(app: &Arc<App>, id: &str, from_watch: bool) {
    let redirect = {
        let mut open = app.local.open.lock().unwrap();
        open.get_mut(id).and_then(|entry| {
            let r = entry.run.redirect.take();
            if let Some((_, task)) = entry.pool.take() {
                task.abort();
            }
            match entry.watch.take() {
                Some(task) if !from_watch => task.abort(),
                _ => {}
            }
            r
        })
    };
    if let Some(r) = redirect {
        app.forwards.stop_forward(FORWARD_PROFILE, &r.forward_id).await;
        app.forwards.forget_forward(FORWARD_PROFILE, &r.forward_id);
    }
    let _ = app.events.send(Event::Local);
}

/// „Zurück in den Cluster“: die eigene Umleitung beenden, die Forwards zu den Diensten bleiben.
/// Der Tunnel bleibt offen, bis die Pods der App bereit sind (siehe `watch`); so geht der Wechsel
/// ohne Lücke, solange die App auf dem Rechner noch läuft. Scheitert das Zurückholen, bleibt die
/// Umleitung bestehen.
pub async fn back(app: &Arc<App>, id: &str) -> Result<(), Error> {
    let run = app.local.get(id).ok_or_else(|| Error::invalid(format!("Der lokale Start „{id}“ läuft nicht.")))?;
    let Some(r) = run.redirect.clone() else { return Ok(()) };
    if r.returning_ms.is_some() {
        return Ok(());
    }
    restore_own(app, &run.workload, &r).await?;
    let watched = {
        let mut open = app.local.open.lock().unwrap();
        open.get_mut(id).is_some_and(|entry| {
            let watching = entry.watch.as_ref().is_some_and(|t| !t.is_finished());
            match entry.run.redirect.as_mut() {
                Some(x) if watching && !x.stopped_only => {
                    x.returning_ms = Some(now_ms());
                    true
                }
                _ => false,
            }
        })
    };
    if watched {
        let _ = app.events.send(Event::Local);
    } else {
        detach(app, id, false).await;
    }
    Ok(())
}

/// Beendet einen lokalen Start ganz: Umleitung zurück, Forwards zu.
pub async fn stop(app: &Arc<App>, id: &str) -> Result<(), Error> {
    let redirected = app.local.get(id).is_some_and(|r| r.redirect.is_some());
    if redirected {
        back(app, id).await?;
    }
    app.local.open.lock().unwrap().remove(id);
    let _ = sync_routers(app);
    stop_unused_links(app).await;
    let _ = app.events.send(Event::Local);
    Ok(())
}

/// Schließt Forwards zu Diensten, die kein lokaler Start mehr braucht.
async fn stop_unused_links(app: &Arc<App>) {
    let needed: Vec<String> = app.local.list().iter().flat_map(|r| r.links.iter().map(|l| l.forward_id.clone())).collect();
    let tunnels: Vec<String> = app.local.list().iter().filter_map(|r| r.redirect.as_ref().map(|x| x.forward_id.clone())).collect();
    for (profile, forward) in app.forwards.switched_on() {
        if profile == FORWARD_PROFILE && !needed.contains(&forward) && !tunnels.contains(&forward) {
            app.forwards.stop_forward(FORWARD_PROFILE, &forward).await;
            app.forwards.forget_forward(FORWARD_PROFILE, &forward);
        }
    }
}

/// Beim Beenden von ocdeck: alle Umleitungen zurückholen, sonst wären die Dienste unerreichbar.
/// Ein Vorbereiten, das gerade läuft, darf noch fertig werden; ein neues gibt es nicht mehr.
pub async fn shutdown(app: &Arc<App>) {
    app.local.closing.store(true, std::sync::atomic::Ordering::SeqCst);
    let _busy = tokio::time::timeout(Duration::from_secs(30), app.local.busy.lock()).await;
    let ids: Vec<String> = app.local.list().into_iter().filter(|r| r.redirect.is_some()).map(|r| r.id).collect();
    let backs = ids.iter().map(|id| tokio::time::timeout(Duration::from_secs(15), back(app, id)));
    futures_util::future::join_all(backs).await;
}
