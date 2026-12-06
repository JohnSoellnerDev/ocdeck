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
    collections::{BTreeMap, HashMap},
    net::SocketAddrV4,
    sync::{atomic::Ordering, Arc, Mutex},
    time::Duration,
};

use serde::{Deserialize, Serialize};
use tokio::{net::TcpStream, task::JoinHandle};

use crate::{
    app::{duration_from_env, App},
    cluster, disk,
    events::Event,
    forward::{Key, Owner, Spec},
    hosts::{self, Target},
    kube::{self, WorkloadRef},
    local::{HostRoute, Link},
    oc::now_ms,
    ports, rework,
    takeover::{self, tunnel::Pool},
    Error, ErrorKind,
};
use setup::{compute, write, Computed};

pub use setup::{preview, remove, save, valid_id, Choice, Preview, Saved};

/// So oft sieht ocdeck nach, ob die lokale App antwortet.
const WATCH: Duration = Duration::from_secs(3);
/// So lange darf die App auf dem Rechner brauchen, eine Verbindung anzunehmen. Auf dem eigenen
/// Rechner geht das sofort oder gar nicht; ein Blick soll daran nicht hängen bleiben.
const APP_ANSWER: Duration = Duration::from_millis(800);
/// Jeder so vielte Blick prüft auch den Workload im Cluster.
const CLUSTER_EVERY: u32 = 5;
/// Solange der Weiterleiter startet, sieht jeder so vielte Blick nach, ob seine Pods scheitern. Öfter
/// als `CLUSTER_EVERY`, denn bis dahin erreicht niemand den Dienst.
const RELAY_EVERY: u32 = 2;
/// Scheitert das Zurückholen, versucht es die Beobachtung frühestens nach dieser Zeit wieder; jeder
/// Versuch geht an den Cluster.
const RESTORE_RETRY: Duration = Duration::from_secs(30);

/// So lange hält ocdeck den Tunnel beim Zurückwechseln höchstens offen.
const RETURN_WAIT: Duration = Duration::from_secs(300);

/// So lange darf die lokale App beim Umleiten fehlen, bevor ocdeck zurückholt.
const GONE_AFTER: Duration = Duration::from_secs(600);

/// Beim Beenden darf ein Vorbereiten, das gerade läuft, so lange noch fertig werden.
const SHUTDOWN_PREPARE: Duration = Duration::from_secs(30);
/// Beim Beenden darf das Zurückholen eines Dienstes so lange dauern; danach beendet sich ocdeck
/// trotzdem, auch wenn der Dienst dann umgeleitet bleibt.
const SHUTDOWN_BACK: Duration = Duration::from_secs(15);

/// Die Tests kürzen die Frist über `OCDECK_LOCAL_GONE_SECS`.
fn gone_after() -> Duration {
    duration_from_env("OCDECK_LOCAL_GONE_SECS", GONE_AFTER)
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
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
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Redirect {
    pub phase: Phase,
    /// Ports der App im Pod und auf dem Rechner.
    pub ports: Vec<(u16, u16)>,
    /// Ohne Ports: Die Pods sind nur gestoppt, nichts wird weitergeleitet.
    pub stopped_only: bool,
    /// Forward zum Weiterleiter (`Owner::Local`).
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

impl Redirect {
    /// Trägt einen Blick ein: was der Tunnel gesehen hat und ob die App auf dem Rechner antwortet.
    /// Gibt zurück, ob sich etwas geändert hat, das die Oberfläche zeigt; der Zeitpunkt allein ändert
    /// sich bei jedem Blick.
    fn observe(&mut self, pool: Option<&Pool>, app_up: bool) -> bool {
        let shown = |r: &Redirect| (r.phase, r.served, r.app_seen_ms.is_some());
        let before = shown(self);
        if app_up {
            self.app_seen_ms = Some(now_ms());
        }
        // Auch Verbindungen über den Tunnel zählen: Sie sehen eine App, die nur kurz lief.
        let tunnel_seen = pool.map_or(0, |p| p.app_ms.load(Ordering::SeqCst));
        if tunnel_seen > self.app_seen_ms.unwrap_or(0) {
            self.app_seen_ms = Some(tunnel_seen);
        }
        self.served = pool.map_or(0, |p| p.served.load(Ordering::SeqCst));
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

    /// Fehlt die App so lange, dass ocdeck zurückholt? Die Frist läuft, seit sie zuletzt antwortete,
    /// frühestens seit Beginn der Beobachtung.
    fn app_gone(&self) -> bool {
        let since = self.app_seen_ms.unwrap_or(0).max(self.watched_from_ms);
        now_ms().saturating_sub(since) >= self.gone_after_secs * 1000
    }
}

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

struct Entry {
    run: Run,
    pool: Option<(Arc<Pool>, JoinHandle<()>)>,
    watch: Option<JoinHandle<()>>,
}

impl Entry {
    /// Löst die Umleitung: Tunnel und Beobachtung aus. `from_watch`: Aufruf aus der Beobachtung
    /// selbst, die sich dabei nicht abbrechen darf. Der Forward zum Weiterleiter der zurückgegebenen
    /// Umleitung ist noch offen.
    fn end_redirect(&mut self, from_watch: bool) -> Option<Redirect> {
        if let Some((_, task)) = self.pool.take() {
            task.abort();
        }
        match self.watch.take() {
            Some(task) if !from_watch => task.abort(),
            _ => {}
        }
        self.run.redirect.take()
    }
}

impl Drop for Entry {
    fn drop(&mut self) {
        self.end_redirect(false);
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
    if app.local.closing.load(Ordering::SeqCst) {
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
    for state in &links {
        let link = &state.link;
        app.forwards.launch(Spec {
            key: state.key(),
            context: w.context.clone(),
            namespace: link.namespace.clone(),
            target: link.target(),
            remote_port: link.port,
            local_port: link.local_port,
            host: None,
            choose: kube::is_ready,
            drain: false,
        });
    }
    let run = {
        let mut open = app.local.open.lock().unwrap();
        let entry = open.entry(id.to_string()).or_insert_with(|| Entry {
            run: Run {
                id: id.to_string(),
                workload: w.clone(),
                env_file: disk::slash_path(&computed.paths.env_file),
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
        (true, false) => start_redirect(app, id, &w, &setup.ports, &computed).await?,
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
async fn start_redirect(app: &Arc<App>, id: &str, w: &WorkloadRef, local_ports: &BTreeMap<u16, u16>, computed: &Computed) -> Result<Run, Error> {
    app.settings.ensure_writable(&w.context)?;
    let user = cluster::whoami(&app.oc, &w.context).await?;
    let (patch, old) = takeover::start_patch(&computed.workload, &user, now_ms())?;
    let stopped_only = old.ports.is_empty();
    // Vor dem Patch: Danach soll nichts mehr scheitern, was den Dienst umgeleitet zurückließe.
    let tunnel_port = ports::free()?;
    if let Some(patch) = patch {
        if !stopped_only {
            takeover::put_configmap(&app.oc, w, &computed.workload, &computed.paths.dir).await?;
        }
        rework::apply(&app.oc, w, &patch).await?;
    }
    let app_ports: Vec<(u16, u16)> = old.ports.iter().map(|p| (*p, local_ports.get(p).copied().unwrap_or(*p))).collect();
    let forward_id = format!("{}|tunnel", w.key());
    let mut pool = None;
    if !stopped_only {
        app.forwards.launch(Spec {
            key: Key::new(Owner::Local, &forward_id),
            context: w.context.clone(),
            namespace: w.namespace.clone(),
            target: w.target(),
            remote_port: old.tunnel,
            local_port: tunnel_port,
            host: None,
            choose: takeover::is_relay_pod,
            drain: true,
        });
        let state = Arc::new(Pool::default());
        let task = takeover::tunnel::spawn_pool(tunnel_port, app_ports.iter().copied().collect(), state.clone());
        pool = Some((state, task));
    }
    let ready_local = app_ports.iter().find(|(p, _)| *p == old.ready).map(|(_, l)| *l);
    let redirect = Redirect {
        phase: Phase::Starting,
        stopped_only,
        ports: app_ports,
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
            entry.end_redirect(false);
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
            app.forwards.stop(&Key::new(Owner::Local, &redirect.forward_id)).await;
            if let Err(e) = restore_own(app, w, &redirect).await {
                app.alert(format!("{} ließ sich nicht zurück in den Cluster holen ({e}) und bleibt umgeleitet.", w.name));
            }
            Err(Error::invalid("Der lokale Start wurde inzwischen beendet."))
        }
    }
}

/// Beobachtet eine Umleitung: Phase, App da oder weg, Workload noch umgeleitet.
async fn watch(app: Arc<App>, id: String, ready_local: Option<u16>) {
    let mut round: u32 = 0;
    // Scheitert das Zurückholen, versucht es die Beobachtung später wieder und meldet es einmal.
    let mut retry_at: u64 = 0;
    let mut warned = false;
    loop {
        tokio::time::sleep(WATCH).await;
        round = round.wrapping_add(1);
        let app_up = match ready_local {
            Some(port) => tokio::time::timeout(APP_ANSWER, TcpStream::connect(("127.0.0.1", port))).await.is_ok_and(|r| r.is_ok()),
            None => false,
        };
        let Some((w, r)) = look(&app, &id, app_up) else { return };

        // Auf dem Weg zurück: Tunnel zu, sobald kein Pod mit Weiterleiter mehr läuft.
        if let Some(since) = r.returning_ms {
            if !relays_left(&app, &w).await || now_ms().saturating_sub(since) >= RETURN_WAIT.as_millis() as u64 {
                detach(&app, &id, true).await;
                return;
            }
            continue;
        }

        if let Some(text) = restore_reason(&app, &w, &r, app_up, round).await {
            if now_ms() < retry_at {
                continue;
            }
            match finish(&app, &id, true, text).await {
                Ok(()) => return,
                Err(e) => {
                    retry_at = now_ms() + RESTORE_RETRY.as_millis() as u64;
                    if !std::mem::replace(&mut warned, true) {
                        app.alert(format!("{} ließ sich nicht zurück in den Cluster holen ({e}). ocdeck versucht es weiter.", w.name));
                    }
                    continue;
                }
            }
        }
        if round % CLUSTER_EVERY == 0 {
            if let Some(text) = no_longer_ours(&app, &w, &r).await {
                let _ = finish(&app, &id, false, text).await;
                return;
            }
        }
    }
}

/// Trägt einen Blick in die Umleitung von `id` ein (siehe `Redirect::observe`) und meldet der
/// Oberfläche, was sich sichtbar geändert hat. `None`: Die Umleitung ist vorbei.
fn look(app: &App, id: &str, app_up: bool) -> Option<(WorkloadRef, Redirect)> {
    let mut open = app.local.open.lock().unwrap();
    let entry = open.get_mut(id)?;
    let pool = entry.pool.as_ref().map(|(p, _)| p.as_ref());
    let r = entry.run.redirect.as_mut()?;
    let changed = r.observe(pool, app_up);
    let seen = (entry.run.workload.clone(), r.clone());
    drop(open);
    if changed {
        let _ = app.events.send(Event::Local);
    }
    Some(seen)
}

/// Läuft noch ein Pod mit Weiterleiter? Lässt sich das nicht nachsehen, gilt ja: Dann bleibt der
/// Tunnel offen, längstens `RETURN_WAIT`.
async fn relays_left(app: &App, w: &WorkloadRef) -> bool {
    match w.get(&app.oc).await {
        Ok(workload) => kube::pods_of(&app.oc, &w.context, &w.namespace, &workload).await.map_or(true, |pods| takeover::has_relay_pods(&pods)),
        Err(e) => e.kind != ErrorKind::NotFound,
    }
}

/// Warum ocdeck den Dienst von selbst zurückholt: Die App fehlt zu lange, oder der Weiterleiter
/// startet nicht.
async fn restore_reason(app: &App, w: &WorkloadRef, r: &Redirect, app_up: bool, round: u32) -> Option<String> {
    let name = &w.name;
    if !r.stopped_only && !app_up && r.app_gone() {
        let secs = r.gone_after_secs;
        let minutes = (secs + 30) / 60;
        let how_long = if minutes >= 1 { format!("{minutes} Minuten") } else { format!("{secs} Sekunden") };
        return Some(format!("{name} läuft wieder im Cluster: Deine lokale App hat {how_long} lang nicht geantwortet."));
    }
    if r.phase == Phase::Starting && round % RELAY_EVERY == 0 {
        let workload = w.get(&app.oc).await.ok()?;
        let pods = kube::pods_of(&app.oc, &w.context, &w.namespace, &workload).await.unwrap_or_default();
        return takeover::relay_problem(&pods).map(|problem| format!("{name} läuft wieder im Cluster. {problem}"));
    }
    None
}

/// Was ocdeck meldet, wenn die Umleitung im Cluster nicht mehr die eigene ist: Jemand kann
/// zurückgeholt und selbst umgeleitet haben.
async fn no_longer_ours(app: &App, w: &WorkloadRef, r: &Redirect) -> Option<String> {
    let name = &w.name;
    match w.get(&app.oc).await {
        Ok(workload) => match takeover::mark(&workload) {
            Some(m) if m.user == r.user && m.since == r.since_ms => None,
            Some(m) => Some(format!("{name} wurde zurückgeholt und läuft jetzt lokal bei {}.", m.user)),
            None => Some(format!("{name} wurde zurück in den Cluster geholt.")),
        },
        Err(e) if e.kind == ErrorKind::NotFound => Some(format!("{name} gibt es im Cluster nicht mehr.")),
        Err(_) => None,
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

/// Löst die Umleitung in diesem ocdeck (siehe `Entry::end_redirect`) und schließt den Forward zum
/// Weiterleiter.
async fn detach(app: &Arc<App>, id: &str, from_watch: bool) {
    let redirect = app.local.open.lock().unwrap().get_mut(id).and_then(|entry| entry.end_redirect(from_watch));
    if let Some(r) = redirect {
        app.forwards.stop(&Key::new(Owner::Local, r.forward_id)).await;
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
    for key in app.forwards.switched_on() {
        if key.owner == Owner::Local && !needed.contains(&key.forward) && !tunnels.contains(&key.forward) {
            app.forwards.stop(&key).await;
        }
    }
}

/// Beim Beenden von ocdeck: alle Umleitungen zurückholen, sonst wären die Dienste unerreichbar.
/// Ein Vorbereiten, das gerade läuft, darf noch fertig werden; ein neues gibt es nicht mehr.
pub async fn shutdown(app: &Arc<App>) {
    app.local.closing.store(true, Ordering::SeqCst);
    let _busy = tokio::time::timeout(SHUTDOWN_PREPARE, app.local.busy.lock()).await;
    let ids: Vec<String> = app.local.list().into_iter().filter(|r| r.redirect.is_some()).map(|r| r.id).collect();
    let backs = ids.iter().map(|id| tokio::time::timeout(SHUTDOWN_BACK, back(app, id)));
    futures_util::future::join_all(backs).await;
}
