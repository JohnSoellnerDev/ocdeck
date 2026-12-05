//! Lokale Starts zur Laufzeit: Env-Datei schreiben, Forwards zu den Diensten öffnen, auf Wunsch den
//! Verkehr aus dem Cluster umleiten und wieder zurückholen.
//!
//! Ein lokaler Start ist in den Einstellungen gemerkt (`settings::LocalSetup`), mit einer Kennung
//! wie `orders-api`. `ocdeck local orders-api` (der Schritt vor dem Start in IntelliJ) ruft
//! `prepare` auf. Die Forwards laufen unter dem Profil `local`, das nicht für den nächsten Start
//! gemerkt wird.
//!
//! Antwortet die lokale App beim Umleiten zehn Minuten lang nicht, holt ocdeck den Dienst von
//! selbst zurück in den Cluster; beim Beenden von ocdeck ebenso. Sonst bliebe der Dienst für alle
//! im Namespace unerreichbar.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    net::{SocketAddrV4, TcpListener},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use serde::Serialize;
use serde_json::Value;
use tokio::{net::TcpStream, task::JoinHandle};

use crate::{
    cluster::{self, text},
    debug, disk,
    events::Event,
    forward::Extra,
    hosts::{self, Target},
    intellij,
    local::{self, HostRoute, Link},
    oc::{now_ms, OcError, OcErrorKind},
    server::App,
    settings::LocalSetup,
    takeover::{self, Pool},
};

/// Profil der Forwards von lokalen Starts beim `ForwardManager`.
pub const FORWARD_PROFILE: &str = "local";
/// So oft sieht ocdeck nach, ob die lokale App antwortet.
const WATCH: Duration = Duration::from_secs(3);
/// Jeder so vielte Blick prüft auch den Workload im Cluster.
const CLUSTER_EVERY: u32 = 5;
/// Erster lokaler Port für Forwards zu Diensten.
const FIRST_LINK_PORT: u16 = 15000;

/// So lange hält ocdeck den Tunnel beim Zurückwechseln höchstens offen.
const RETURN_WAIT: Duration = Duration::from_secs(300);

/// So lange darf die lokale App beim Umleiten fehlen, bevor ocdeck zurückholt. Die Tests verkürzen
/// das mit `OCDECK_LOCAL_GONE_SECS`.
pub fn gone_after() -> Duration {
    Duration::from_secs(std::env::var("OCDECK_LOCAL_GONE_SECS").ok().and_then(|v| v.parse().ok()).unwrap_or(600))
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
    pub context: String,
    pub namespace: String,
    pub target: String,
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

/// `orders-api` aus `deployment/orders-api`.
fn workload_name(target: &str) -> &str {
    target.rsplit('/').next().unwrap_or(target)
}

/// Eine Kennung für einen neuen lokalen Start: der Name des Workloads, bei Bedarf mit Namespace.
pub fn new_id(setups: &BTreeMap<String, LocalSetup>, context: &str, namespace: &str, target: &str) -> String {
    if let Some((id, _)) = setups.iter().find(|(_, s)| s.context == context && s.namespace == namespace && s.target == target) {
        return id.clone();
    }
    let name = workload_name(target);
    let clean = |s: &str| s.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' }).collect::<String>();
    let base = clean(name);
    let mut candidates = vec![base.clone(), format!("{base}-{}", clean(namespace))];
    candidates.extend((2..100).map(|n| format!("{base}-{n}")));
    candidates.into_iter().find(|c| !setups.contains_key(c)).unwrap_or(base)
}

/// Die Kennung landet in Dateinamen (Env-Datei, eigener Ordner) und in Run-Konfigurationen.
pub fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 120 && id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

fn link_forward_id(context: &str, link: &Link) -> String {
    format!("{context}|{}|{}:{}", link.namespace, link.target(), link.port)
}

fn free_port() -> Result<u16, String> {
    TcpListener::bind(("127.0.0.1", 0)).and_then(|l| l.local_addr()).map(|a| a.port()).map_err(|e| format!("Kein freier lokaler Port: {e}"))
}

/// Pfad der Env-Datei eines lokalen Starts.
pub fn env_path(config_dir: &Path, id: &str) -> PathBuf {
    config_dir.join("local").join(format!("{id}.env"))
}

/// Ergebnis der Berechnung mit den Pfaden, unter denen es landet.
pub struct Computed {
    pub plan: local::Plan,
    pub workload: Value,
    pub env_file: PathBuf,
    pub files_dir: PathBuf,
}

/// Holt alles aus dem Cluster und rechnet den lokalen Start aus. Neue lokale Ports für Dienste
/// werden gemerkt, damit die Adressen über die Starts hinweg gleich bleiben.
pub async fn compute(app: &App, id: &str, context: &str, namespace: &str, target: &str, ports: &BTreeMap<u16, u16>) -> Result<Computed, OcError> {
    let oc = &app.oc;
    let workload = cluster::workload_json(oc, context, namespace, target).await?;
    let container = takeover::original_container(&workload).ok_or_else(|| OcError::other("Der Workload hat keinen Container."))?;
    let ns = format!("--namespace={namespace}");
    let (configmap_names, secret_names) = local::sources(&workload, &container);
    let get = |kind: &'static str, name: String| {
        let ns = ns.clone();
        async move {
            let json = oc.run(Some(context), &["get", kind, &name, &ns, "-o", "json"]).await.ok()?;
            Some((name, serde_json::from_str::<Value>(&json).ok()?))
        }
    };
    let configmaps: HashMap<String, Value> =
        futures_util::future::join_all(configmap_names.into_iter().map(|n| get("configmap", n))).await.into_iter().flatten().collect();
    let secrets: HashMap<String, Value> =
        futures_util::future::join_all(secret_names.into_iter().map(|n| get("secret", n))).await.into_iter().flatten().collect();
    let mut services: HashMap<(String, String), Value> = HashMap::new();
    if let Ok(json) = oc.run(Some(context), &["get", "services", &ns, "-o", "json"]).await {
        if let Ok(v) = serde_json::from_str::<Value>(&json) {
            for svc in cluster::items(&v) {
                if let Some(name) = text(svc, "/metadata/name") {
                    services.insert((namespace.to_string(), name), svc.clone());
                }
            }
        }
    }

    let files_dir = local::dir_of(&app.config_dir, id).join("files");
    let files_text = local::slash_path(&files_dir);
    let mut known = app.settings.get().local_ports;
    let mut taken: Vec<u16> = known.values().copied().collect();
    taken.extend(ports.values().copied());
    taken.extend(app.store.list().iter().flat_map(|p| p.forwards.iter().map(|f| f.local_port)));
    let mut added: BTreeMap<String, u16> = BTreeMap::new();
    let mut alloc = |ns: &str, svc: &str, port: u16| -> u16 {
        let key = format!("{context}|{ns}|{svc}:{port}");
        if let Some(p) = known.get(&key) {
            return *p;
        }
        let p = (FIRST_LINK_PORT..u16::MAX)
            .find(|p| !taken.contains(p) && TcpListener::bind(("127.0.0.1", *p)).is_ok())
            .unwrap_or(FIRST_LINK_PORT);
        taken.push(p);
        known.insert(key.clone(), p);
        added.insert(key, p);
        p
    };
    // Bis zu drei Durchgänge: Was der Plan noch braucht, holt ocdeck nach und rechnet neu. Erst mit
    // den Services aus anderen Namespaces erkennt der Plan Kafka dort, erst mit dessen Pods stehen
    // die Wege zu den einzelnen Brokern.
    let mut pods: HashMap<(String, String), Vec<Value>> = HashMap::new();
    let mut tried: HashSet<(String, String)> = HashSet::new();
    let mut plan;
    let mut round = 0;
    loop {
        let inputs = local::Inputs {
            namespace,
            workload: &workload,
            container: &container,
            configmaps: &configmaps,
            secrets: &secrets,
            services: &services,
            pods: &pods,
        };
        plan = local::plan(&inputs, &files_text, ports, &mut alloc);
        round += 1;
        let missing: Vec<(String, String)> = plan.unknown_services.iter().filter(|k| !tried.contains(*k)).cloned().collect();
        let want_pods: Vec<(String, String)> = plan.wants_pods.iter().filter(|k| !pods.contains_key(*k)).cloned().collect();
        if round >= 3 || (missing.is_empty() && want_pods.is_empty()) {
            break;
        }
        for (svc_ns, name) in missing {
            tried.insert((svc_ns.clone(), name.clone()));
            let other = format!("--namespace={svc_ns}");
            if let Ok(json) = oc.run(Some(context), &["get", "service", &name, &other, "-o", "json"]).await {
                if let Ok(v) = serde_json::from_str::<Value>(&json) {
                    services.insert((svc_ns, name), v);
                }
            }
        }
        for key in want_pods {
            let selector = services.get(&key).map(cluster::service_selector).unwrap_or_default();
            let found = if selector.is_empty() {
                Vec::new()
            } else {
                cluster::selected_pods(oc, context, &key.0, &selector)
                    .await
                    .ok()
                    .and_then(|json| serde_json::from_str::<Value>(&json).ok())
                    .map(|v| cluster::items(&v).cloned().collect())
                    .unwrap_or_default()
            };
            pods.insert(key, found);
        }
    }
    if !added.is_empty() {
        let _ = app.settings.update(|s| s.local_ports.extend(added));
    }
    Ok(Computed { plan, workload, env_file: env_path(&app.config_dir, id), files_dir })
}

/// Schreibt Env-Datei und Dateien aus dem Pod.
pub fn write(computed: &Computed, context: &str, namespace: &str, target: &str) -> Result<(), String> {
    let header = format!(
        "ocdeck: {target} in {namespace} ({context})\nVon ocdeck geschrieben und bei jedem Start neu erzeugt. Änderungen gehen verloren.\nNur für dich lesbar: Sie enthält Werte aus Secrets."
    );
    let err = |e: std::io::Error| format!("Die Dateien für den lokalen Start lassen sich nicht schreiben: {e}");
    disk::write_private(&computed.env_file, local::env_file(&header, &computed.plan.vars).as_bytes()).map_err(err)?;
    if !computed.plan.hosts.is_empty() {
        let (jar, list) = local::agent_paths(&local::slash_path(&computed.files_dir));
        disk::write_private(Path::new(&jar), &hosts::agent_jar()).map_err(err)?;
        disk::write_private(Path::new(&list), hosts::hosts_file(&computed.plan.hosts, hosts::distinct_loopback()).as_bytes()).map_err(err)?;
    }
    local::write_files(&computed.files_dir, &computed.plan.files).map_err(err)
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

/// Der Befehl, den IntelliJ vor dem Start ausführt.
pub fn prepare_command(app: &App, id: &str) -> Result<String, String> {
    let exe = cli_path().ok_or("Für IntelliJ braucht es den Befehl ocdeck (cargo install …); er ist nicht zu finden.")?;
    let mut parts = vec![intellij::shell_word(&exe.display().to_string())];
    parts.push("--config-dir".into());
    parts.push(intellij::shell_word(&app.config_dir.display().to_string()));
    if let Some(oc) = resolve_program(app.oc.bin()) {
        parts.push("--oc".into());
        parts.push(intellij::shell_word(&oc.display().to_string()));
    }
    parts.push("local".into());
    parts.push(intellij::shell_word(id));
    Ok(parts.join(" "))
}

/// Das Kommandozeilenprogramm `ocdeck`: dieses Programm, außer es ist die Fenster-Hülle.
fn cli_path() -> Option<PathBuf> {
    let me = std::env::current_exe().ok();
    let is_cli = me.as_ref().is_some_and(|p| {
        let stem = p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        stem == "ocdeck" && !p.to_string_lossy().contains(".app/Contents/")
    });
    if is_cli {
        return me;
    }
    resolve_program("ocdeck").or_else(|| dirs::home_dir().map(|h| h.join(".cargo/bin/ocdeck")).filter(|p| p.is_file()))
}

/// Ein Programm als absoluter Pfad: wie angegeben, falls es einer ist, sonst über PATH. Links bleiben
/// stehen: Ihr Ziel kann mit einem Update wechseln (etwa bei Homebrew), und der Pfad landet in der
/// Run-Konfiguration.
fn resolve_program(name: &str) -> Option<PathBuf> {
    let given = Path::new(name);
    if given.components().count() > 1 {
        return std::path::absolute(given).ok().filter(|p| p.is_file());
    }
    let exts: &[&str] = if cfg!(windows) { &["", ".exe"] } else { &[""] };
    std::env::split_paths(&std::env::var_os("PATH")?)
        .flat_map(|dir| exts.iter().map(move |e| dir.join(format!("{name}{e}"))))
        .find(|p| p.is_file())
}

/// Vorbereiten vor dem Start: Werte frisch holen, Forwards öffnen, auf Wunsch umleiten.
pub async fn prepare(app: &Arc<App>, id: &str) -> Result<Run, String> {
    let _busy = app.local.busy.lock().await;
    if app.local.closing.load(std::sync::atomic::Ordering::SeqCst) {
        return Err("ocdeck wird gerade beendet.".into());
    }
    let setup = app.settings.get().local.get(id).cloned().ok_or_else(|| format!("Einen lokalen Start „{id}“ gibt es nicht."))?;
    let (context, namespace, target) = (setup.context.as_str(), setup.namespace.as_str(), setup.target.as_str());
    let computed = compute(app, id, context, namespace, target, &setup.ports).await.map_err(|e| e.message)?;
    write(&computed, context, namespace, target)?;

    let links: Vec<LinkState> = computed
        .plan
        .links
        .iter()
        .map(|l| LinkState { link: l.clone(), forward_id: link_forward_id(context, l) })
        .collect();
    for l in &links {
        let key = (FORWARD_PROFILE.to_string(), l.forward_id.clone());
        let link = &l.link;
        let extra = Extra { context, namespace: &link.namespace, target: &link.target(), remote_port: link.port, local_port: link.local_port, choose: None, drain: false };
        app.forwards.start_extra(key, extra);
    }
    let run = {
        let mut open = app.local.open.lock().unwrap();
        let entry = open.entry(id.to_string()).or_insert_with(|| Entry {
            run: Run {
                id: id.to_string(),
                context: context.into(),
                namespace: namespace.into(),
                target: target.into(),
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
        return Err(format!("Kafka aus dem Cluster ist so nicht erreichbar: {}", problems.join(" ")));
    }
    let run = match (setup.intercept, run.redirect.is_some()) {
        (true, false) => start_redirect(app, id, &setup, &computed.workload).await?,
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
async fn start_redirect(app: &Arc<App>, id: &str, setup: &LocalSetup, workload: &Value) -> Result<Run, String> {
    let (context, namespace, target) = (setup.context.as_str(), setup.namespace.as_str(), setup.target.as_str());
    if app.settings.is_protected(context) {
        return Err("Dieser Cluster ist schreibgeschützt; umleiten geht hier nicht.".into());
    }
    let user = cluster::whoami(&app.oc, context).await.map_err(|e| e.message)?;
    let (patch, old) = takeover::start_patch(workload, &user, now_ms())?;
    // Vor dem Patch: Danach soll nichts mehr scheitern, was den Dienst umgeleitet zurückließe.
    let tunnel = free_port()?;
    if let Some(patch) = patch {
        if !old.ports.is_empty() {
            let scratch = app.config_dir.join("local");
            takeover::put_configmap(&app.oc, context, namespace, workload, &scratch).await.map_err(|e| e.message)?;
        }
        debug::apply(&app.oc, context, namespace, target, &patch).await.map_err(|e| e.message)?;
    }
    let ports: Vec<(u16, u16)> = old.ports.iter().map(|p| (*p, setup.ports.get(p).copied().unwrap_or(*p))).collect();
    let forward_id = format!("{}|tunnel", cluster::workload_key(context, namespace, target));
    let mut pool = None;
    if !old.ports.is_empty() {
        let key = (FORWARD_PROFILE.to_string(), forward_id.clone());
        let extra = Extra { context, namespace, target, remote_port: old.tunnel, local_port: tunnel, choose: Some(takeover::is_relay_pod), drain: true };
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
            if let Err(e) = restore_own(app, context, namespace, target, &redirect).await {
                alert(app, format!("{} ließ sich nicht zurück in den Cluster holen ({e}) und bleibt umgeleitet.", workload_name(target)));
            }
            Err("Der lokale Start wurde inzwischen beendet.".into())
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
        let (context, namespace, target) = (run.context.as_str(), run.namespace.as_str(), run.target.as_str());
        let name = workload_name(target);

        // Auf dem Weg zurück: Tunnel zu, sobald kein Pod mit Weiterleiter mehr läuft.
        if let Some(since) = redirect.returning_ms {
            let relays_left = match cluster::workload_json(&app.oc, context, namespace, target).await {
                Ok(workload) => {
                    let selector = cluster::workload_selector(&workload);
                    match cluster::selected_pods(&app.oc, context, namespace, &selector).await {
                        Ok(pods) => serde_json::from_str::<Value>(&pods).is_ok_and(|p| takeover::has_relay_pods(&p)),
                        Err(_) => true,
                    }
                }
                Err(e) => e.kind != OcErrorKind::NotFound,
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
            if let Ok(workload) = cluster::workload_json(&app.oc, context, namespace, target).await {
                let selector = cluster::workload_selector(&workload);
                if let Ok(pods) = cluster::selected_pods(&app.oc, context, namespace, &selector).await {
                    if let Some(problem) = serde_json::from_str::<Value>(&pods).ok().and_then(|p| takeover::relay_problem(&p)) {
                        reason = Some(format!("{name} läuft wieder im Cluster. {problem}"));
                    }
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
                        alert(&app, format!("{name} ließ sich nicht zurück in den Cluster holen ({e}). ocdeck versucht es weiter."));
                    }
                    continue;
                }
            }
        }
        // Noch die eigene Umleitung? Jemand kann zurückgeholt und selbst umgeleitet haben.
        if round % CLUSTER_EVERY == 0 {
            let ours = |b: &takeover::Before| b.user == redirect.user && b.since == redirect.since_ms;
            let message = match cluster::workload_json(&app.oc, context, namespace, target).await {
                Ok(workload) => match takeover::before(&workload) {
                    Some(b) if ours(&b) => None,
                    Some(b) => Some(format!("{name} wurde zurückgeholt und läuft jetzt lokal bei {}.", b.user)),
                    None => Some(format!("{name} wurde zurück in den Cluster geholt.")),
                },
                Err(e) if e.kind == OcErrorKind::NotFound => Some(format!("{name} gibt es im Cluster nicht mehr.")),
                Err(_) => None,
            };
            if let Some(text) = message {
                let _ = finish(&app, &id, false, text).await;
                return;
            }
        }
    }
}

fn alert(app: &App, text: String) {
    let _ = app.events.send(Event::Notice { text: text.clone(), problem: true });
    if app.settings.get().notifications {
        crate::notify::send("ocdeck", &text);
    }
}

/// Holt einen Workload zurück in den Cluster (siehe `takeover::restore`) und meldet, was danach
/// noch fehlt.
pub async fn restore_workload(app: &App, context: &str, namespace: &str, target: &str, expected: Option<(&str, u64)>) -> Result<(), OcError> {
    if let Some(problem) = takeover::restore(&app.oc, context, namespace, target, expected).await? {
        alert(app, problem);
    }
    Ok(())
}

/// Holt den Workload aus der eigenen Umleitung zurück in den Cluster.
async fn restore_own(app: &App, context: &str, namespace: &str, target: &str, r: &Redirect) -> Result<(), String> {
    match restore_workload(app, context, namespace, target, Some((&r.user, r.since_ms))).await {
        // Den Workload gibt es nicht mehr: nichts zurückzuholen.
        Err(e) if e.kind == OcErrorKind::NotFound => Ok(()),
        other => other.map_err(|e| e.message),
    }
}

/// Beendet die Umleitung in diesem ocdeck; mit `restore` holt es den Workload vorher zurück. Das
/// geschieht, solange der Tunnel noch steht: Bis die Pods der App bereit sind, kommt weiter alles an.
/// Scheitert das Zurückholen, bleibt die Umleitung bestehen.
async fn finish(app: &Arc<App>, id: &str, restore: bool, notice: String) -> Result<(), String> {
    let Some(run) = app.local.get(id) else { return Ok(()) };
    let Some(r) = run.redirect.clone() else { return Ok(()) };
    if restore {
        restore_own(app, &run.context, &run.namespace, &run.target, &r).await?;
    }
    detach(app, id, true).await;
    alert(app, notice);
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
pub async fn back(app: &Arc<App>, id: &str) -> Result<(), String> {
    let run = app.local.get(id).ok_or_else(|| format!("Der lokale Start „{id}“ läuft nicht."))?;
    let Some(r) = run.redirect.clone() else { return Ok(()) };
    if r.returning_ms.is_some() {
        return Ok(());
    }
    restore_own(app, &run.context, &run.namespace, &run.target, &r).await?;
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
pub async fn stop(app: &Arc<App>, id: &str) -> Result<(), String> {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn setup(context: &str, namespace: &str, target: &str) -> LocalSetup {
        LocalSetup { context: context.into(), namespace: namespace.into(), target: target.into(), ..LocalSetup::default() }
    }

    #[test]
    fn ids_are_short_and_unique() {
        let mut setups = BTreeMap::new();
        assert_eq!(new_id(&setups, "dev", "orders", "deployment/orders-api"), "orders-api");
        setups.insert("orders-api".to_string(), setup("dev", "orders", "deployment/orders-api"));
        assert_eq!(new_id(&setups, "dev", "orders", "deployment/orders-api"), "orders-api", "derselbe Workload behält seine Kennung");
        assert_eq!(new_id(&setups, "test", "orders", "deployment/orders-api"), "orders-api-orders");
        setups.insert("orders-api-orders".to_string(), setup("test", "orders", "deployment/orders-api"));
        assert_eq!(new_id(&setups, "prod", "orders", "deployment/orders-api"), "orders-api-2");
        assert!(valid_id("orders-api-2") && !valid_id("../x") && !valid_id(""));
    }

    #[cfg(unix)]
    #[test]
    fn a_given_program_keeps_its_links() {
        let dir = std::env::temp_dir().join(format!("ocdeck-program-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(dir.join("Cellar/1.0")).unwrap();
        std::fs::write(dir.join("Cellar/1.0/oc"), "").unwrap();
        std::os::unix::fs::symlink(dir.join("Cellar/1.0/oc"), dir.join("oc")).unwrap();
        let linked = dir.join("oc");
        let found = resolve_program(&linked.display().to_string());
        let missing = resolve_program(&dir.join("kein-oc").display().to_string());
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(found, Some(linked));
        assert_eq!(missing, None);
    }
}
