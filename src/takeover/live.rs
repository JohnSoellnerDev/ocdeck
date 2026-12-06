//! Eine Umleitung zur Laufzeit: Tunnel aufbauen, beobachten, von selbst zurückholen, wenn die App
//! auf dem Rechner zu lange fehlt oder der Weiterleiter nicht startet, und den Wechsel zurück in den
//! Cluster ohne Lücke.
//!
//! Wo die Umleitungen stehen, entscheidet der Aufrufer (`RedirectStore`, in ocdeck die lokalen
//! Starts in `localrun`). Was eine Umleitung sonst braucht, steht in `Deps`; so laufen die Abläufe
//! hier auch in Tests mit falschem `oc` und falscher Zeit.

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

/// So oft sieht ocdeck nach, ob die lokale App antwortet.
pub const WATCH: Duration = Duration::from_secs(3);
/// So lange darf die App auf dem Rechner brauchen, eine Verbindung anzunehmen. Auf dem eigenen
/// Rechner geht das sofort oder gar nicht; ein Blick soll daran nicht hängen bleiben.
pub const APP_ANSWER: Duration = Duration::from_millis(800);
/// Jeder so vielte Blick prüft auch den Workload im Cluster.
pub const CLUSTER_EVERY: u32 = 5;
/// Solange der Weiterleiter startet, sieht jeder so vielte Blick nach, ob seine Pods scheitern. Öfter
/// als `CLUSTER_EVERY`, denn bis dahin erreicht niemand den Dienst.
pub const RELAY_EVERY: u32 = 2;
/// Scheitert das Zurückholen, versucht es die Beobachtung frühestens nach dieser Zeit wieder; jeder
/// Versuch geht an den Cluster.
pub const RESTORE_RETRY: Duration = Duration::from_secs(30);

/// So lange hält ocdeck den Tunnel beim Zurückwechseln höchstens offen.
pub const RETURN_WAIT: Duration = Duration::from_secs(300);

/// So lange darf die lokale App beim Umleiten fehlen, bevor ocdeck zurückholt.
pub const GONE_AFTER: Duration = Duration::from_secs(600);

/// Die Tests kürzen die Frist über `OCDECK_LOCAL_GONE_SECS`.
pub fn gone_after() -> Duration {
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
    pub watched_from: Option<Instant>,
    /// Zuletzt hat die lokale App geantwortet.
    pub app_seen_ms: Option<u64>,
    /// Wie `app_seen_ms`, für die Fristen: Die Uhr des Rechners kann springen, diese nicht.
    #[serde(skip)]
    pub app_seen: Option<Instant>,
    /// Verbindungen aus dem Cluster, die schon zur App gingen.
    pub served: u64,
    /// Nach so vielen Sekunden ohne App holt ocdeck zurück.
    pub gone_after_secs: u64,
    /// Seit wann der Dienst zurück in den Cluster wechselt. Bis seine Pods bereit sind, bleibt der
    /// Tunnel offen, damit weiter alles ankommt.
    pub returning_ms: Option<u64>,
    /// Wie `returning_ms`, für die Frist `RETURN_WAIT`.
    #[serde(skip)]
    pub returning_at: Option<Instant>,
}

impl Redirect {
    /// Trägt einen Blick ein: was der Tunnel gesehen hat und ob die App auf dem Rechner antwortet.
    /// Gibt zurück, ob sich etwas geändert hat, das die Oberfläche zeigt; der Zeitpunkt allein ändert
    /// sich bei jedem Blick.
    pub fn observe(&mut self, pool: Option<&Pool>, app_up: bool) -> bool {
        let shown = |r: &Redirect| (r.phase, r.served, r.app_seen_ms.is_some());
        let before = shown(self);
        let now = Instant::now();
        if app_up {
            self.app_seen = Some(now);
            self.app_seen_ms = Some(now_ms());
        }
        // Auch Verbindungen über den Tunnel zählen: Sie sehen eine App, die nur kurz lief.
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

    /// Fehlt die App so lange, dass ocdeck zurückholt? Die Frist läuft, seit sie zuletzt antwortete,
    /// frühestens seit Beginn der Beobachtung.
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

/// Was `mark_returning` vorfand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Returning {
    /// Der Wechsel zurück beginnt jetzt; der Tunnel bleibt offen.
    Started,
    /// Der Wechsel zurück lief schon; der Tunnel bleibt offen.
    Already,
    /// Ohne laufende Beobachtung oder Tunnel gibt es nichts offen zu halten: gleich lösen.
    Immediate,
}

/// Eine laufende Umleitung: ihr Stand, der Tunnel und die Beobachtung. Fällt sie weg, enden Tunnel
/// und Beobachtung mit ihr.
pub struct Live {
    pub state: Redirect,
    pool: Option<(Arc<Pool>, JoinHandle<()>)>,
    watch: Option<JoinHandle<()>>,
}

impl Live {
    pub fn new(state: Redirect, pool: Option<(Arc<Pool>, JoinHandle<()>)>, watch: Option<JoinHandle<()>>) -> Self {
        Self { state, pool, watch }
    }

    /// Trägt einen Blick ein (siehe `Redirect::observe`).
    pub fn observe(&mut self, app_up: bool) -> bool {
        let pool = self.pool.as_ref().map(|(p, _)| p.as_ref());
        self.state.observe(pool, app_up)
    }

    /// Der Dienst wechselt zurück in den Cluster; der Tunnel bleibt offen, bis die Beobachtung ihn
    /// schließt (siehe `Returning`).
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

    /// Löst die Umleitung: Tunnel und Beobachtung aus. `from_watch`: Aufruf aus der Beobachtung
    /// selbst, die sich dabei nicht abbrechen darf. Der Forward zum Weiterleiter der zurückgegebenen
    /// Umleitung ist noch offen.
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

/// Wo die laufenden Umleitungen stehen, nach der Kennung ihres lokalen Starts. Jede Änderung meldet
/// der Speicher selbst der Oberfläche.
pub trait RedirectStore: Send + Sync + 'static {
    /// Der Workload eines lokalen Starts und seine Umleitung, falls eine läuft.
    fn get(&self, id: &str) -> Option<(WorkloadRef, Option<Redirect>)>;
    /// Die Kennung des lokalen Starts, der `w` gerade umleitet.
    fn find_redirected(&self, w: &WorkloadRef) -> Option<String>;
    /// Hängt eine Umleitung an den lokalen Start `id` und startet mit `spawn_watch` ihre Beobachtung;
    /// eine alte Umleitung dort endet. `false`: Den lokalen Start gibt es nicht (mehr), nichts wurde
    /// angehängt und `spawn_watch` nie aufgerufen.
    fn attach(
        &self,
        id: &str,
        redirect: Redirect,
        pool: Option<(Arc<Pool>, JoinHandle<()>)>,
        spawn_watch: Box<dyn FnOnce() -> JoinHandle<()> + Send>,
    ) -> bool;
    /// Trägt einen Blick ein (siehe `Live::observe`). `None`: Die Umleitung ist vorbei.
    fn observe(&self, id: &str, app_up: bool) -> Option<(WorkloadRef, Redirect)>;
    /// Siehe `Live::mark_returning`; ohne Umleitung `Returning::Immediate`.
    fn mark_returning(&self, id: &str) -> Returning;
    /// Löst die Umleitung (siehe `Live::end`); `None`, wenn keine lief.
    fn end(&self, id: &str, from_watch: bool) -> Option<Redirect>;
}

/// Was eine Umleitung von ocdeck braucht.
#[derive(Clone)]
pub struct Deps {
    pub oc: Arc<Oc>,
    pub forwards: ForwardManager,
    pub store: Arc<dyn RedirectStore>,
    /// Weist auf ein Problem hin (siehe `App::alert`).
    pub alert: Arc<dyn Fn(String) + Send + Sync>,
    /// Siehe `SettingsStore::ensure_writable`.
    pub ensure_writable: Arc<dyn Fn(&str) -> Result<(), Error> + Send + Sync>,
}

/// Leitet den Verkehr aus dem Cluster zur lokalen App um und hängt die Umleitung an den lokalen
/// Start `id`. `local_ports` legt Ports der App auf andere lokale Ports, `scratch` ist ein Ordner
/// für Dateien auf dem Weg.
pub async fn start(deps: &Deps, id: &str, w: &WorkloadRef, local_ports: &BTreeMap<u16, u16>, scratch: &Path) -> Result<(), Error> {
    (deps.ensure_writable)(w.context())?;
    let user = cluster::whoami(&deps.oc, w.context()).await?;
    // Vor dem Umleiten: Danach soll nichts mehr scheitern, was den Dienst umgeleitet zurückließe.
    let tunnel_port = ports::free()?;
    let old = super::redirect(&deps.oc, w, &user, scratch).await?;
    let forward_id = format!("{}|tunnel", w.key());
    // Nur gestoppt, ohne Weiterleiter: kein Port, kein Tunnel, nichts für die Readiness.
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
    // Geht `pool` an den Speicher und hängt dort nichts an, muss der Tunnel trotzdem enden.
    let pool_abort = pool.as_ref().map(|(_, task)| task.abort_handle());
    let (watch_deps, watch_id) = (deps.clone(), id.to_string());
    let spawn_watch = Box::new(move || tokio::spawn(watch(watch_deps, watch_id, ready_local)));
    if deps.store.attach(id, redirect.clone(), pool, spawn_watch) {
        return Ok(());
    }
    // Inzwischen beendet: Ohne Beobachtung bliebe der Dienst umgeleitet, also gleich zurück.
    if let Some(task) = pool_abort {
        task.abort();
    }
    deps.forwards.stop(&Key::new(Owner::Local, &redirect.forward_id)).await;
    if let Err(e) = restore_own(deps, w, &redirect).await {
        (deps.alert)(format!("{} ließ sich nicht zurück in den Cluster holen ({e}) und bleibt umgeleitet.", w.name()));
    }
    Err(Error::invalid("Der lokale Start wurde inzwischen beendet."))
}

/// Beobachtet eine Umleitung: Phase, App da oder weg, Workload noch umgeleitet.
async fn watch(deps: Deps, id: String, ready_local: Option<u16>) {
    let probe = |port: u16| async move { tokio::time::timeout(APP_ANSWER, TcpStream::connect(("127.0.0.1", port))).await.is_ok_and(|r| r.is_ok()) };
    watch_with(deps, id, ready_local, probe).await;
}

/// Wie `watch`; `probe` sieht nach, ob die App auf dem lokalen Port antwortet.
pub(crate) async fn watch_with<F, Fut>(deps: Deps, id: String, ready_local: Option<u16>, probe: F)
where
    F: Fn(u16) -> Fut,
    Fut: Future<Output = bool>,
{
    let mut round: u32 = 0;
    // Scheitert das Zurückholen, versucht es die Beobachtung später wieder und meldet es einmal.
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

        // Auf dem Weg zurück: Tunnel zu, sobald kein Pod mit Weiterleiter mehr läuft.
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
                        (deps.alert)(format!("{} ließ sich nicht zurück in den Cluster holen ({e}). ocdeck versucht es weiter.", w.name()));
                    }
                    continue;
                }
            }
        }
        if round % CLUSTER_EVERY == 0 {
            if let Some(text) = no_longer_ours(&deps, &w, &r).await {
                let _ = finish(&deps, &id, false, text).await;
                return;
            }
        }
    }
}

/// Läuft noch ein Pod mit Weiterleiter? Lässt sich das nicht nachsehen, gilt ja: Dann bleibt der
/// Tunnel offen, längstens `RETURN_WAIT`.
async fn relays_left(deps: &Deps, w: &WorkloadRef) -> bool {
    match w.get(&deps.oc).await {
        Ok(workload) => w.pods(&deps.oc, &workload).await.map_or(true, |pods| super::has_relay_pods(&pods)),
        Err(e) => e.kind != ErrorKind::NotFound,
    }
}

/// Warum ocdeck den Dienst von selbst zurückholt: Die App fehlt zu lange, oder der Weiterleiter
/// startet nicht.
async fn restore_reason(deps: &Deps, w: &WorkloadRef, r: &Redirect, app_up: bool, round: u32) -> Option<String> {
    let name = w.name();
    if !r.stopped_only && !app_up && r.app_gone(Instant::now()) {
        let secs = r.gone_after_secs;
        let minutes = (secs + 30) / 60;
        let how_long = if minutes >= 1 { format!("{minutes} Minuten") } else { format!("{secs} Sekunden") };
        return Some(format!("{name} läuft wieder im Cluster: Deine lokale App hat {how_long} lang nicht geantwortet."));
    }
    if r.phase == Phase::Starting && round % RELAY_EVERY == 0 {
        let workload = w.get(&deps.oc).await.ok()?;
        let pods = w.pods(&deps.oc, &workload).await.unwrap_or_default();
        return super::relay_problem(&pods).map(|problem| format!("{name} läuft wieder im Cluster. {problem}"));
    }
    None
}

/// Was ocdeck meldet, wenn die Umleitung im Cluster nicht mehr die eigene ist: Jemand kann
/// zurückgeholt und selbst umgeleitet haben.
async fn no_longer_ours(deps: &Deps, w: &WorkloadRef, r: &Redirect) -> Option<String> {
    let name = w.name();
    match w.get(&deps.oc).await {
        Ok(workload) => match super::mark(&workload) {
            Some(m) if m.user == r.user && m.since == r.since_ms => None,
            Some(m) => Some(format!("{name} wurde zurückgeholt und läuft jetzt lokal bei {}.", m.user)),
            None => Some(format!("{name} wurde zurück in den Cluster geholt.")),
        },
        Err(e) if e.kind == ErrorKind::NotFound => Some(format!("{name} gibt es im Cluster nicht mehr.")),
        Err(_) => None,
    }
}

/// Holt einen umgeleiteten Dienst zurück in den Cluster, egal wer ihn umgeleitet hat.
pub async fn restore(deps: &Deps, w: &WorkloadRef) -> Result<(), Error> {
    match deps.store.find_redirected(w) {
        Some(id) => back(deps, &id).await,
        None => restore_workload(deps, w, None).await,
    }
}

/// Holt einen Workload zurück in den Cluster (siehe `takeover::restore`) und meldet, was danach
/// noch fehlt.
async fn restore_workload(deps: &Deps, w: &WorkloadRef, expected: Option<(&str, u64)>) -> Result<(), Error> {
    if let Some(problem) = super::restore(&deps.oc, w, expected).await? {
        (deps.alert)(problem);
    }
    Ok(())
}

/// Holt den Workload aus der eigenen Umleitung zurück in den Cluster.
async fn restore_own(deps: &Deps, w: &WorkloadRef, r: &Redirect) -> Result<(), Error> {
    match restore_workload(deps, w, Some((&r.user, r.since_ms))).await {
        // Den Workload gibt es nicht mehr: nichts zurückzuholen.
        Err(e) if e.kind == ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

/// Beendet die Umleitung in diesem ocdeck; mit `restore` holt es den Workload vorher zurück. Das
/// geschieht, solange der Tunnel noch steht: Bis die Pods der App bereit sind, kommt weiter alles an.
/// Scheitert das Zurückholen, bleibt die Umleitung bestehen.
async fn finish(deps: &Deps, id: &str, restore: bool, notice: String) -> Result<(), Error> {
    let Some((w, Some(r))) = deps.store.get(id) else { return Ok(()) };
    if restore {
        restore_own(deps, &w, &r).await?;
    }
    detach(deps, id, true).await;
    (deps.alert)(notice);
    Ok(())
}

/// Löst die Umleitung in diesem ocdeck (siehe `Live::end`) und schließt den Forward zum
/// Weiterleiter.
pub async fn detach(deps: &Deps, id: &str, from_watch: bool) {
    if let Some(r) = deps.store.end(id, from_watch) {
        deps.forwards.stop(&Key::new(Owner::Local, r.forward_id)).await;
    }
}

/// „Zurück in den Cluster“: die eigene Umleitung beenden, die Forwards zu den Diensten bleiben.
/// Der Tunnel bleibt offen, bis die Pods der App bereit sind (siehe `watch`); so geht der Wechsel
/// ohne Lücke, solange die App auf dem Rechner noch läuft. Scheitert das Zurückholen, bleibt die
/// Umleitung bestehen.
pub async fn back(deps: &Deps, id: &str) -> Result<(), Error> {
    let (w, r) = deps.store.get(id).ok_or_else(|| Error::invalid(format!("Der lokale Start „{id}“ läuft nicht.")))?;
    let Some(r) = r else { return Ok(()) };
    if r.returning_ms.is_some() {
        return Ok(());
    }
    restore_own(deps, &w, &r).await?;
    // Ein gleichzeitiges „Zurück“ kann den Wechsel schon begonnen haben: Dann bleibt der Tunnel offen.
    if deps.store.mark_returning(id) == Returning::Immediate {
        detach(deps, id, false).await;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{
        collections::HashMap,
        sync::{
            atomic::{AtomicBool, Ordering},
            Mutex,
        },
    };

    use serde_json::{json, Value};

    use super::*;
    use crate::oc::FakeReply;

    /// Der Speicher der Tests: Umleitungen nach Kennung, ohne Meldungen an eine Oberfläche. Ist das
    /// zweite Feld gesetzt, beginnt ein gleichzeitiges „Zurück“ den Wechsel gleich nach dem nächsten
    /// `get`.
    #[derive(Default)]
    struct TestStore(Mutex<HashMap<String, (WorkloadRef, Option<Live>)>>, AtomicBool);

    impl TestStore {
        fn add(&self, id: &str, w: &WorkloadRef) {
            self.0.lock().unwrap().insert(id.to_string(), (w.clone(), None));
        }

        fn redirect(&self, id: &str) -> Option<Redirect> {
            self.0.lock().unwrap().get(id).and_then(|(_, l)| l.as_ref().map(|l| l.state.clone()))
        }
    }

    impl RedirectStore for TestStore {
        fn get(&self, id: &str) -> Option<(WorkloadRef, Option<Redirect>)> {
            let got = self.0.lock().unwrap().get(id).map(|(w, l)| (w.clone(), l.as_ref().map(|l| l.state.clone())));
            if self.1.swap(false, Ordering::SeqCst) {
                assert_eq!(self.mark_returning(id), Returning::Started);
            }
            got
        }

        fn find_redirected(&self, w: &WorkloadRef) -> Option<String> {
            self.0.lock().unwrap().iter().find(|(_, (x, l))| x == w && l.is_some()).map(|(id, _)| id.clone())
        }

        fn attach(
            &self,
            id: &str,
            redirect: Redirect,
            pool: Option<(Arc<Pool>, JoinHandle<()>)>,
            spawn_watch: Box<dyn FnOnce() -> JoinHandle<()> + Send>,
        ) -> bool {
            let mut open = self.0.lock().unwrap();
            let Some((_, live)) = open.get_mut(id) else { return false };
            *live = Some(Live::new(redirect, pool, Some(spawn_watch())));
            true
        }

        fn observe(&self, id: &str, app_up: bool) -> Option<(WorkloadRef, Redirect)> {
            let mut open = self.0.lock().unwrap();
            let (w, live) = open.get_mut(id)?;
            let live = live.as_mut()?;
            live.observe(app_up);
            Some((w.clone(), live.state.clone()))
        }

        fn mark_returning(&self, id: &str) -> Returning {
            self.0.lock().unwrap().get_mut(id).and_then(|(_, l)| l.as_mut()).map_or(Returning::Immediate, Live::mark_returning)
        }

        fn end(&self, id: &str, from_watch: bool) -> Option<Redirect> {
            let live = self.0.lock().unwrap().get_mut(id).and_then(|(_, l)| l.take());
            live.map(|l| l.end(from_watch))
        }
    }

    const USER: &str = "anna";
    const SINCE: u64 = 42;

    fn orders() -> WorkloadRef {
        WorkloadRef::new("dev", "shop", "deployment/orders-api").unwrap()
    }

    /// Der Workload, wie er vor dem Umleiten im Cluster steht.
    fn workload() -> Value {
        json!({
            "apiVersion": "apps/v1",
            "kind": "Deployment",
            "metadata": {"name": "orders-api", "uid": "u-1"},
            "spec": {"replicas": 2, "selector": {"matchLabels": {"app": "orders-api"}}, "template": {"spec": {
                "containers": [{"name": "app", "command": ["java", "-jar", "/app.jar"], "ports": [{"containerPort": 8080}]}]
            }}}
        })
    }

    /// Der Workload, umgeleitet von `user` seit `since`.
    fn redirected_by(user: &str, since: u64) -> Value {
        let mut w = workload();
        let (patch, _) = super::super::start_patch(&w, user, since).unwrap();
        w["metadata"]["annotations"] = patch.unwrap()["metadata"]["annotations"].clone();
        w
    }

    /// Ein Pod mit dem Weiterleiter; mit `failing` startet er nicht, weil das Image kein Java hat.
    fn relay_pod(failing: bool) -> Value {
        let mut pod = json!({
            "metadata": {"name": "orders-api-1"},
            "spec": {"containers": [{"name": "app", "command": ["java", "-cp", super::super::MOUNT, super::super::CLASS_NAME]}]}
        });
        if failing {
            pod["status"] = json!({"containerStatuses": [{"name": "app", "restartCount": 0, "state": {"waiting": {
                "reason": "StartError", "message": "exec: \"java\": executable file not found in $PATH"
            }}}]});
        }
        pod
    }

    /// Was der falsche Cluster gerade antwortet; die Tests ändern es unterwegs.
    struct Cluster {
        workload: Result<Value, String>,
        pods: Vec<Value>,
        /// Scheitern die nächsten so vielen Patches?
        failing_patches: u32,
    }

    /// Ein Test mit falschem `oc`, falscher Zeit und dem Speicher `store`.
    struct Rig {
        deps: Deps,
        store: Arc<TestStore>,
        cluster: Arc<Mutex<Cluster>>,
        calls: Arc<Mutex<Vec<Vec<String>>>>,
        alerts: Arc<Mutex<Vec<String>>>,
    }

    impl Rig {
        fn new() -> Self {
            let cluster = Arc::new(Mutex::new(Cluster { workload: Ok(redirected_by(USER, SINCE)), pods: Vec::new(), failing_patches: 0 }));
            let calls = Arc::new(Mutex::new(Vec::new()));
            let (answers, seen) = (cluster.clone(), calls.clone());
            let events = tokio::sync::broadcast::channel(256).0;
            let oc = Arc::new(Oc::fake(events.clone(), move |args| {
                seen.lock().unwrap().push(args.to_vec());
                let has = |a: &str| args.iter().any(|x| x == a);
                let mut c = answers.lock().unwrap();
                if has("get") && has("deployment/orders-api") {
                    match &c.workload {
                        Ok(w) => FakeReply::json(w),
                        Err(e) => FakeReply::err(1, e.clone()),
                    }
                } else if has("get") && has("pods") {
                    FakeReply::json(&json!({"items": c.pods}))
                } else if has("patch") && c.failing_patches > 0 {
                    c.failing_patches -= 1;
                    FakeReply::err(1, "Error from server (InternalError): etcd ist gerade weg")
                } else {
                    FakeReply::ok("")
                }
            }));
            let store = Arc::new(TestStore::default());
            let alerts = Arc::new(Mutex::new(Vec::new()));
            let said = alerts.clone();
            let deps = Deps {
                forwards: ForwardManager::new(oc.clone(), events),
                oc,
                store: store.clone(),
                alert: Arc::new(move |text| said.lock().unwrap().push(text)),
                ensure_writable: Arc::new(|_| Ok(())),
            };
            Self { deps, store, cluster, calls, alerts }
        }

        /// Hängt eine eigene Umleitung an `run` und beobachtet sie; die App antwortet, solange `app`
        /// gesetzt ist.
        fn redirect(&self, gone_after_secs: u64, app: Arc<AtomicBool>) {
            self.store.add("run", &orders());
            let redirect = Redirect {
                phase: Phase::Starting,
                ports: vec![(8080, 18080)],
                stopped_only: false,
                forward_id: "dev|shop|deployment/orders-api|tunnel".into(),
                user: USER.into(),
                since_ms: SINCE,
                watched_from: Some(Instant::now()),
                app_seen_ms: None,
                app_seen: None,
                served: 0,
                gone_after_secs,
                returning_ms: None,
                returning_at: None,
            };
            let deps = self.deps.clone();
            let probe = move |_| {
                let up = app.load(Ordering::SeqCst);
                async move { up }
            };
            let spawn = Box::new(move || tokio::spawn(watch_with(deps, "run".into(), Some(18080), probe)));
            assert!(self.store.attach("run", redirect, None, spawn));
        }

        fn calls(&self, verb: &str) -> usize {
            self.calls.lock().unwrap().iter().filter(|a| a.iter().any(|x| x == verb)).count()
        }

        fn alerts(&self) -> Vec<String> {
            self.alerts.lock().unwrap().clone()
        }

        fn attached(&self) -> bool {
            self.store.redirect("run").is_some()
        }
    }

    /// Wartet `secs` Sekunden falscher Zeit; die Beobachtung läuft derweil weiter.
    async fn wait(secs: f64) {
        tokio::time::sleep(Duration::from_secs_f64(secs)).await;
    }

    #[tokio::test(start_paused = true)]
    async fn an_app_that_stays_away_brings_the_service_back_after_the_deadline() {
        let rig = Rig::new();
        let app = Arc::new(AtomicBool::new(true));
        rig.redirect(60, app.clone());
        // Blicke bei 3 und 6 Sekunden sehen die App, dann ist sie weg.
        wait(7.5).await;
        assert!(rig.store.redirect("run").unwrap().app_seen_ms.is_some());
        app.store(false, Ordering::SeqCst);

        // Die Frist zählt ab dem letzten Blick, der sie sah (6 s): Bis 66 s bleibt alles.
        wait(57.0).await;
        assert!(rig.attached());
        assert_eq!(rig.calls("patch"), 0);
        assert!(rig.alerts().is_empty());

        wait(2.0).await;
        assert!(!rig.attached());
        assert_eq!(rig.calls("patch"), 1);
        let alerts = rig.alerts();
        assert_eq!(alerts.len(), 1, "{alerts:?}");
        assert!(alerts[0].contains("orders-api läuft wieder im Cluster") && alerts[0].contains("hat 1 Minuten lang nicht geantwortet"), "{alerts:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_restore_is_retried_later_and_reported_once() {
        let rig = Rig::new();
        rig.cluster.lock().unwrap().failing_patches = 2;
        rig.redirect(9, Arc::new(AtomicBool::new(false)));
        // Der dritte Blick (9 s) holt zurück; der Patch scheitert.
        wait(9.5).await;
        assert_eq!(rig.calls("patch"), 1);
        let alerts = rig.alerts();
        assert!(alerts.len() == 1 && alerts[0].contains("ocdeck versucht es weiter") && alerts[0].contains("etcd ist gerade weg"), "{alerts:?}");
        assert!(rig.attached());

        // Erst nach `RESTORE_RETRY` wieder, nicht bei jedem Blick.
        wait(25.0).await;
        assert_eq!(rig.calls("patch"), 1);
        wait(5.0).await;
        assert_eq!(rig.calls("patch"), 2);
        assert_eq!(rig.alerts().len(), 1, "einmal gemeldet");
        assert!(rig.attached());

        wait(30.0).await;
        assert_eq!(rig.calls("patch"), 3);
        assert!(!rig.attached());
        let alerts = rig.alerts();
        assert_eq!(alerts.len(), 2, "{alerts:?}");
        assert!(alerts[1].contains("orders-api läuft wieder im Cluster") && alerts[1].contains("9 Sekunden"), "{alerts:?}");
    }

    /// Sieht nach `CLUSTER_EVERY` Blicken einen Workload, wie ihn `cluster` zeigt; gibt die Meldung
    /// zurück, mit der die Umleitung endete.
    async fn ended_by(workload: Result<Value, String>) -> String {
        let rig = Rig::new();
        rig.redirect(600, Arc::new(AtomicBool::new(false)));
        wait(WATCH.as_secs_f64() * f64::from(CLUSTER_EVERY - 1) + 1.5).await;
        assert!(rig.attached());
        rig.cluster.lock().unwrap().workload = workload;
        wait(WATCH.as_secs_f64()).await;
        assert!(!rig.attached());
        assert_eq!(rig.calls("patch"), 0, "nichts zurückzuholen, was nicht mehr die eigene Umleitung ist");
        let alerts = rig.alerts();
        assert_eq!(alerts.len(), 1, "{alerts:?}");
        alerts[0].clone()
    }

    #[tokio::test(start_paused = true)]
    async fn the_watch_lets_go_of_a_redirect_that_is_no_longer_its_own() {
        assert_eq!(ended_by(Ok(workload())).await, "orders-api wurde zurück in den Cluster geholt.");
        assert_eq!(ended_by(Ok(redirected_by("ben", 99))).await, "orders-api wurde zurückgeholt und läuft jetzt lokal bei ben.");
        let gone = Err("Error from server (NotFound): deployments.apps \"orders-api\" not found".to_string());
        assert_eq!(ended_by(gone).await, "orders-api gibt es im Cluster nicht mehr.");
    }

    #[tokio::test(start_paused = true)]
    async fn going_back_keeps_the_tunnel_until_the_relay_pods_are_gone() {
        let rig = Rig::new();
        rig.cluster.lock().unwrap().pods = vec![relay_pod(false)];
        rig.redirect(600, Arc::new(AtomicBool::new(true)));
        wait(1.5).await;
        back(&rig.deps, "run").await.unwrap();
        assert_eq!(rig.calls("patch"), 1);
        assert!(rig.store.redirect("run").unwrap().returning_ms.is_some());

        wait(30.0).await;
        assert!(rig.attached(), "noch laufen Pods mit dem Weiterleiter");
        // Ein zweites „Zurück“ holt nicht noch einmal zurück.
        back(&rig.deps, "run").await.unwrap();
        assert_eq!(rig.calls("patch"), 1);

        rig.cluster.lock().unwrap().pods.clear();
        wait(WATCH.as_secs_f64()).await;
        assert!(!rig.attached());
        assert!(rig.alerts().is_empty(), "{:?}", rig.alerts());
    }

    #[tokio::test(start_paused = true)]
    async fn a_concurrent_going_back_keeps_the_tunnel_and_the_watch() {
        let rig = Rig::new();
        rig.cluster.lock().unwrap().pods = vec![relay_pod(false)];
        rig.redirect(600, Arc::new(AtomicBool::new(true)));
        wait(1.5).await;
        // Ein anderes „Zurück“ beginnt den Wechsel, während dieses schon nachgesehen hat.
        rig.store.1.store(true, Ordering::SeqCst);
        back(&rig.deps, "run").await.unwrap();
        assert!(rig.attached(), "der Tunnel bleibt für den Wechsel ohne Lücke offen");
        assert!(rig.store.redirect("run").unwrap().returning_ms.is_some());

        wait(30.0).await;
        assert!(rig.attached(), "noch laufen Pods mit dem Weiterleiter");
        // Die Beobachtung läuft noch und schließt den Tunnel, sobald die Pods weg sind.
        rig.cluster.lock().unwrap().pods.clear();
        wait(WATCH.as_secs_f64()).await;
        assert!(!rig.attached());
        assert!(rig.alerts().is_empty(), "{:?}", rig.alerts());
    }

    #[tokio::test(start_paused = true)]
    async fn going_back_closes_the_tunnel_after_the_return_wait_at_the_latest() {
        let rig = Rig::new();
        rig.cluster.lock().unwrap().pods = vec![relay_pod(false)];
        rig.redirect(600, Arc::new(AtomicBool::new(true)));
        wait(1.5).await;
        back(&rig.deps, "run").await.unwrap();

        wait(RETURN_WAIT.as_secs_f64() - 3.0).await;
        assert!(rig.attached());
        wait(5.0).await;
        assert!(!rig.attached());
    }

    #[tokio::test(start_paused = true)]
    async fn a_relay_that_cannot_start_brings_the_service_back() {
        let rig = Rig::new();
        rig.cluster.lock().unwrap().pods = vec![relay_pod(true)];
        rig.redirect(600, Arc::new(AtomicBool::new(false)));
        wait(WATCH.as_secs_f64() * f64::from(RELAY_EVERY) - 1.5).await;
        assert!(rig.attached());
        assert_eq!(rig.store.redirect("run").unwrap().phase, Phase::Starting);

        wait(3.0).await;
        assert!(!rig.attached());
        assert_eq!(rig.calls("patch"), 1);
        let alerts = rig.alerts();
        assert!(alerts.len() == 1 && alerts[0].starts_with("orders-api läuft wieder im Cluster.") && alerts[0].contains("kein Java"), "{alerts:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_protected_cluster_is_not_touched_at_all() {
        let mut rig = Rig::new();
        rig.deps.ensure_writable = Arc::new(|_| Err(Error::new(ErrorKind::Protected, "Dieser Cluster ist schreibgeschützt.")));
        rig.store.add("run", &orders());
        let scratch = crate::disk::TempDir::new("live-protected");
        let err = start(&rig.deps, "run", &orders(), &BTreeMap::new(), &scratch).await.unwrap_err();
        assert_eq!(err.kind, ErrorKind::Protected);
        assert!(rig.calls.lock().unwrap().is_empty(), "{:?}", rig.calls.lock().unwrap());
        assert!(!rig.attached());
    }
}
