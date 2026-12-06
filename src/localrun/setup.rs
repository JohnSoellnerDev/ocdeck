//! Einen lokalen Start einrichten: die Kennung, der Stand aus dem Cluster, Env-Datei und Dateien,
//! die Vorschau für die Oberfläche und die Run-Konfigurationen für IntelliJ.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    net::TcpListener,
    path::{Path, PathBuf},
    sync::Arc,
};

use serde::Serialize;
use serde_json::Value;

use crate::{
    app::App,
    debug, disk,
    events::Event,
    hosts, intellij,
    kube::{self, WorkloadRef},
    local::{self, HostRoute, Link, LocalFile, Note, Skipped, Var},
    settings::LocalSetup,
    takeover, Error,
};

/// Erster lokaler Port für Forwards zu Diensten.
const FIRST_LINK_PORT: u16 = 15000;
/// So stehen Werte aus Secrets in der Vorschau.
const HIDDEN: &str = "••••••";

/// Eine Kennung für einen neuen lokalen Start: der Name des Workloads, bei Bedarf mit Namespace.
pub fn new_id(setups: &BTreeMap<String, LocalSetup>, w: &WorkloadRef) -> String {
    if let Some((id, _)) = setups.iter().find(|(_, s)| s.workload().as_ref() == Some(w)) {
        return id.clone();
    }
    let clean = |s: &str| s.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' }).collect::<String>();
    let base = clean(&w.name);
    let mut candidates = vec![base.clone(), format!("{base}-{}", clean(&w.namespace))];
    candidates.extend((2..100).map(|n| format!("{base}-{n}")));
    candidates.into_iter().find(|c| !setups.contains_key(c)).unwrap_or(base)
}

/// Die Kennung landet in Dateinamen (Env-Datei, eigener Ordner) und in Run-Konfigurationen.
pub fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 120 && id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// Pfad der Env-Datei eines lokalen Starts.
fn env_path(config_dir: &Path, id: &str) -> PathBuf {
    config_dir.join("local").join(format!("{id}.env"))
}

/// Ergebnis der Berechnung mit den Pfaden, unter denen es landet.
pub struct Computed {
    pub plan: local::Plan,
    pub workload: Value,
    /// Der Container, wie er ohne Umleitung aussieht (siehe `takeover::original_container`).
    pub container: Value,
    pub env_file: PathBuf,
    pub files_dir: PathBuf,
}

/// Holt alles aus dem Cluster und rechnet den lokalen Start aus. Neue lokale Ports für Dienste
/// werden gemerkt, damit die Adressen über die Starts hinweg gleich bleiben.
pub async fn compute(app: &App, id: &str, w: &WorkloadRef, ports: &BTreeMap<u16, u16>) -> Result<Computed, Error> {
    let (oc, context, namespace) = (&app.oc, w.context.as_str(), w.namespace.as_str());
    let workload = w.get(oc).await?;
    let container = takeover::original_container(&workload).ok_or_else(|| Error::other("Der Workload hat keinen Container."))?;
    let (configmap_names, secret_names) = local::sources(&workload, &container);
    let get = |kind: &'static str, name: String| async move {
        let object = kube::get_json(oc, context, namespace, &[kind, &name]).await.ok()?;
        Some((name, object))
    };
    let configmaps: HashMap<String, Value> =
        futures_util::future::join_all(configmap_names.into_iter().map(|n| get("configmap", n))).await.into_iter().flatten().collect();
    let secrets: HashMap<String, Value> =
        futures_util::future::join_all(secret_names.into_iter().map(|n| get("secret", n))).await.into_iter().flatten().collect();
    let mut services: HashMap<(String, String), Value> = HashMap::new();
    if let Ok(list) = kube::get_json(oc, context, namespace, &["services"]).await {
        for svc in kube::items(&list) {
            if let Some(name) = kube::text(svc, "/metadata/name") {
                services.insert((namespace.to_string(), name), svc.clone());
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
            if let Ok(service) = kube::get_json(oc, context, &svc_ns, &["service", &name]).await {
                services.insert((svc_ns, name), service);
            }
        }
        for key in want_pods {
            // Ohne die Pods fehlen nur die Wege zu den einzelnen Brokern; der Plan kommt ohne sie aus.
            let found = match services.get(&key) {
                Some(service) => kube::pods_of(oc, context, &key.0, service).await.unwrap_or_default(),
                None => Vec::new(),
            };
            pods.insert(key, found);
        }
    }
    if !added.is_empty() {
        let _ = app.settings.update(|s| s.local_ports.extend(added));
    }
    Ok(Computed { plan, workload, container, env_file: env_path(&app.config_dir, id), files_dir })
}

/// Schreibt Env-Datei und Dateien aus dem Pod.
pub fn write(computed: &Computed, w: &WorkloadRef) -> Result<(), Error> {
    let (target, namespace, context) = (w.target(), &w.namespace, &w.context);
    let header = format!(
        "ocdeck: {target} in {namespace} ({context})\nVon ocdeck geschrieben und bei jedem Start neu erzeugt. Änderungen gehen verloren.\nNur für dich lesbar: Sie enthält Werte aus Secrets."
    );
    let err = |e: std::io::Error| Error::io(format!("Die Dateien für den lokalen Start lassen sich nicht schreiben: {e}"));
    disk::write_private(&computed.env_file, local::env_file(&header, &computed.plan.vars).as_bytes()).map_err(err)?;
    if !computed.plan.hosts.is_empty() {
        let (jar, list) = local::agent_paths(&local::slash_path(&computed.files_dir));
        disk::write_private(Path::new(&jar), &hosts::agent_jar()).map_err(err)?;
        disk::write_private(Path::new(&list), hosts::hosts_file(&computed.plan.hosts, hosts::distinct_loopback()).as_bytes()).map_err(err)?;
    }
    local::write_files(&computed.files_dir, &computed.plan.files).map_err(err)
}

/// Was ein lokaler Start übernähme, für die Oberfläche. Werte aus Secrets sind verdeckt.
#[derive(Serialize)]
pub struct Preview {
    id: String,
    /// Der gemerkte lokale Start dieses Workloads.
    setup: Option<LocalSetup>,
    vars: Vec<Var>,
    files: Vec<LocalFile>,
    links: Vec<Link>,
    hosts: Vec<HostRoute>,
    skipped: Vec<Skipped>,
    notes: Vec<Note>,
    ports: Vec<AppPort>,
    /// Wer den Workload gerade umgeleitet hat.
    redirected: Option<takeover::Mark>,
    /// Im Workload läuft gerade der Debugger.
    debug: bool,
    protected: bool,
    /// Zuletzt in IntelliJ geöffnete Projekte.
    projects: Vec<String>,
    env_file: String,
    /// Hier liegen die Kopien der Dateien aus dem Pod.
    files_dir: String,
    /// Derselbe Ordner zum Anzeigen, der Benutzerordner als `~`.
    files_dir_short: String,
}

/// Ein Port der App; `local` ist der Port auf dem Rechner.
#[derive(Serialize)]
struct AppPort {
    port: u16,
    name: Option<String>,
    local: u16,
}

/// Was ein lokaler Start des Workloads übernähme. `ports` legt Ports der App auf dem Rechner
/// anders; ohne gelten die des gemerkten Starts.
pub async fn preview(app: &App, w: &WorkloadRef, ports: BTreeMap<u16, u16>) -> Result<Preview, Error> {
    let settings = app.settings.get();
    let id = new_id(&settings.local, w);
    let setup = settings.local.get(&id).filter(|s| s.workload().as_ref() == Some(w)).cloned();
    let ports = if ports.is_empty() { setup.as_ref().map(|s| s.ports.clone()).unwrap_or_default() } else { ports };
    let Computed { mut plan, workload, container, env_file, files_dir } = compute(app, &id, w, &ports).await?;
    for var in plan.vars.iter_mut().filter(|v| v.secret) {
        var.value = HIDDEN.into();
        if let Some(pod_value) = &mut var.pod_value {
            *pod_value = HIDDEN.into();
        }
    }
    let named: HashMap<u16, String> =
        kube::list(&container, "/ports").filter_map(|p| Some((kube::port_at(p, "/containerPort")?, kube::text(p, "/name")?))).collect();
    let app_ports = takeover::app_ports(&container)
        .into_iter()
        .map(|port| AppPort { port, name: named.get(&port).cloned(), local: ports.get(&port).copied().unwrap_or(port) })
        .collect();
    Ok(Preview {
        id,
        setup,
        vars: plan.vars,
        files: plan.files,
        links: plan.links,
        hosts: plan.hosts,
        skipped: plan.skipped,
        notes: plan.notes,
        ports: app_ports,
        redirected: takeover::mark(&workload),
        debug: debug::is_active(&workload),
        protected: app.settings.is_protected(&w.context),
        projects: intellij::recent_projects(),
        env_file: local::slash_path(&env_file),
        files_dir: local::slash_path(&files_dir),
        files_dir_short: local::short_path(&files_dir, dirs::home_dir().as_deref()),
    })
}

/// Was der Nutzer für einen lokalen Start wählt.
pub struct Choice {
    /// Ordner des IntelliJ-Projekts; leer, wenn nur die Env-Datei gebraucht wird.
    pub project: String,
    /// Hauptklasse und Modul; was fehlt, sucht ocdeck im Projekt.
    pub main_class: String,
    pub module: String,
    pub intercept: bool,
    /// Ports der App im Pod und auf dem Rechner.
    pub ports: BTreeMap<u16, u16>,
}

/// Ein eingerichteter lokaler Start und was ocdeck dafür geschrieben hat.
#[derive(Serialize)]
pub struct Saved {
    id: String,
    setup: LocalSetup,
    /// Die Run-Konfigurationen im Projekt.
    written: Vec<String>,
    env_file: String,
    /// So heißt die Run-Konfiguration in IntelliJ.
    run_config: String,
}

/// Richtet einen lokalen Start ein: merkt ihn, schreibt Env-Datei und Dateien und, mit Projekt, die
/// Run-Konfigurationen für IntelliJ.
pub async fn save(app: &App, w: &WorkloadRef, choice: Choice) -> Result<Saved, Error> {
    if choice.intercept {
        app.settings.ensure_writable(&w.context)?;
    }
    if choice.ports.iter().any(|(p, l)| *p == 0 || *l == 0) {
        return Err(Error::invalid("Ungültiger Port."));
    }
    let id = new_id(&app.settings.get().local, w);
    let mut setup = LocalSetup {
        context: w.context.clone(),
        namespace: w.namespace.clone(),
        target: w.target(),
        project: choice.project.trim().to_string(),
        main_class: choice.main_class.trim().to_string(),
        module: choice.module.trim().to_string(),
        intercept: choice.intercept,
        ports: choice.ports.into_iter().filter(|(p, l)| p != l).collect(),
    };
    let computed = compute(app, &id, w, &setup.ports).await?;
    write(&computed, w)?;
    let env_file = local::slash_path(&computed.env_file);
    let mut written = Vec::new();
    if !setup.project.is_empty() {
        let project = PathBuf::from(&setup.project);
        if !project.is_absolute() || !project.is_dir() {
            return Err(Error::invalid("Den Projektordner gibt es nicht."));
        }
        if setup.main_class.is_empty() || setup.module.is_empty() {
            let found = intellij::detect(project.clone(), w.name.clone()).await?;
            if setup.main_class.is_empty() {
                setup.main_class = found.main_class;
            }
            if setup.module.is_empty() {
                setup.module = found.module;
            }
        }
        let prepare = prepare_command(app, &id)?;
        let config = intellij::RunConfig { id: &id, main_class: &setup.main_class, module: &setup.module, env_file: &env_file, prepare: &prepare };
        let paths = intellij::write(&project, &config).map_err(|e| Error::io(format!("Die Run-Konfiguration lässt sich nicht schreiben: {e}")))?;
        written = paths.iter().map(|p| local::slash_path(p)).collect();
    }
    app.settings.update(|s| {
        s.local.insert(id.clone(), setup.clone());
    })?;
    let _ = app.events.send(Event::Local);
    Ok(Saved { run_config: intellij::app_name(&id), id, setup, written, env_file })
}

/// Vergisst einen lokalen Start samt Run-Konfigurationen und Dateien.
pub async fn remove(app: &Arc<App>, id: &str) -> Result<(), Error> {
    super::stop(app, id).await?;
    let mut removed = None;
    app.settings.update(|s| removed = s.local.remove(id))?;
    if let Some(setup) = removed.filter(|s| !s.project.is_empty()) {
        intellij::remove(Path::new(&setup.project), id);
    }
    let _ = std::fs::remove_file(env_path(&app.config_dir, id));
    let _ = std::fs::remove_dir_all(local::dir_of(&app.config_dir, id));
    let _ = app.events.send(Event::Local);
    Ok(())
}

/// Der Befehl, den IntelliJ vor dem Start ausführt.
fn prepare_command(app: &App, id: &str) -> Result<String, Error> {
    let exe = cli_path().ok_or_else(|| Error::invalid("Für IntelliJ braucht es den Befehl ocdeck (cargo install …); er ist nicht zu finden."))?;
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

#[cfg(test)]
mod tests {
    use super::*;

    fn setup(context: &str, namespace: &str, target: &str) -> LocalSetup {
        LocalSetup { context: context.into(), namespace: namespace.into(), target: target.into(), ..LocalSetup::default() }
    }

    #[test]
    fn ids_are_short_and_unique() {
        let orders_api = |context: &str| WorkloadRef::parse(context, "orders", "deployment/orders-api").unwrap();
        let mut setups = BTreeMap::new();
        assert_eq!(new_id(&setups, &orders_api("dev")), "orders-api");
        setups.insert("orders-api".to_string(), setup("dev", "orders", "deployment/orders-api"));
        assert_eq!(new_id(&setups, &orders_api("dev")), "orders-api", "derselbe Workload behält seine Kennung");
        assert_eq!(new_id(&setups, &orders_api("test")), "orders-api-orders");
        setups.insert("orders-api-orders".to_string(), setup("test", "orders", "deployment/orders-api"));
        assert_eq!(new_id(&setups, &orders_api("prod")), "orders-api-2");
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
