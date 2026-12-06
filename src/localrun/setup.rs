//! Einen lokalen Start einrichten: die Kennung, der Stand aus dem Cluster, Env-Datei und Dateien,
//! die Vorschau für die Oberfläche und die Run-Konfigurationen für IntelliJ.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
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
    local::{self, HostRoute, Link, LocalFile, Note, RunPaths, Skipped, Var},
    settings::LocalSetup,
    takeover, Error,
};

/// Erster lokaler Port für Forwards zu Diensten.
const FIRST_LINK_PORT: u16 = 15000;
/// So oft rechnet `compute` den Plan höchstens: Was er noch braucht, holt ocdeck nach und rechnet neu.
/// Erst mit den Services aus anderen Namespaces erkennt der Plan Kafka dort, erst mit dessen Pods
/// stehen die Wege zu den einzelnen Brokern.
const PLAN_ROUNDS: u32 = 3;
/// So stehen Werte aus Secrets in der Vorschau.
const HIDDEN: &str = "••••••";

/// Eine Kennung für einen neuen lokalen Start: der Name des Workloads, bei Bedarf mit Namespace.
pub fn new_id(setups: &BTreeMap<String, LocalSetup>, w: &WorkloadRef) -> String {
    if let Some((id, _)) = setups.iter().find(|(_, s)| s.workload == *w) {
        return id.clone();
    }
    let clean = |s: &str| s.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' }).collect::<String>();
    let base = clean(w.name());
    let mut candidates = vec![base.clone(), format!("{base}-{}", clean(w.namespace()))];
    candidates.extend((2..100).map(|n| format!("{base}-{n}")));
    candidates.into_iter().find(|c| !setups.contains_key(c)).unwrap_or(base)
}

/// Die Kennung landet in Dateinamen (Env-Datei, eigener Ordner) und in Run-Konfigurationen.
pub fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 120 && id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// Ergebnis der Berechnung mit den Pfaden, unter denen es landet.
pub struct Computed {
    pub plan: local::Plan,
    pub workload: Value,
    /// Der Container, wie er ohne Umleitung aussieht (siehe `takeover::original_container`).
    pub container: Value,
    pub paths: RunPaths,
}

/// Holt alles aus dem Cluster und rechnet den lokalen Start aus. Neue lokale Ports für Dienste
/// werden gemerkt, damit die Adressen über die Starts hinweg gleich bleiben.
pub async fn compute(app: &App, id: &str, w: &WorkloadRef, ports: &BTreeMap<u16, u16>) -> Result<Computed, Error> {
    let (oc, context, namespace) = (&app.oc, w.context(), w.namespace());
    let workload = w.get(oc).await?;
    let container = takeover::original_container(&workload)?;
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

    let paths = RunPaths::new(&app.config_dir, id);
    let mut book = PortBook::new(app, context, ports);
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
        plan = local::plan(&inputs, &paths, ports, &mut |ns: &str, target: &str, port: u16| book.port(ns, target, port));
        round += 1;
        let missing: Vec<(String, String)> = plan.missing.services.iter().filter(|k| !tried.contains(*k)).cloned().collect();
        let want_pods: Vec<(String, String)> = plan.missing.pods.iter().filter(|k| !pods.contains_key(*k)).cloned().collect();
        if round >= PLAN_ROUNDS || (missing.is_empty() && want_pods.is_empty()) {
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
    book.save(app, plan.links.keys());
    Ok(Computed { plan, workload, container, paths })
}

/// Die Kennung des Forwards zu einem Dienst über Cluster und Namespace hinweg; `target` wie
/// `Link::target`. Unter ihr merkt sich ocdeck auch den lokalen Port.
pub(super) fn link_key(context: &str, namespace: &str, target: &str, port: u16) -> String {
    format!("{context}|{namespace}|{target}:{port}")
}

/// Die lokalen Ports der Forwards. Ein Dienst behält seinen Port über die Starts hinweg (gemerkt in
/// den Einstellungen), damit die Adressen in der Env-Datei gleich bleiben.
struct PortBook<'a> {
    context: &'a str,
    /// Nach `link_key`.
    known: BTreeMap<String, u16>,
    /// Ports, die schon vergeben sind: die gemerkten, die der App und die der Forwards in den Profilen.
    taken: Vec<u16>,
    /// Was noch in die Einstellungen kommt.
    added: BTreeMap<String, u16>,
}

impl<'a> PortBook<'a> {
    fn new(app: &App, context: &'a str, app_ports: &BTreeMap<u16, u16>) -> Self {
        let known = app.settings.get().local_ports;
        let mut taken: Vec<u16> = known.values().copied().collect();
        taken.extend(app_ports.values().copied());
        taken.extend(app.store.list().iter().flat_map(|p| p.forwards.iter().map(|f| f.local_port)));
        PortBook { context, known, taken, added: BTreeMap::new() }
    }

    /// Der lokale Port für `port` von `target` in `namespace`.
    fn port(&mut self, namespace: &str, target: &str, port: u16) -> u16 {
        let key = link_key(self.context, namespace, target, port);
        if let Some(p) = self.known.get(&key) {
            return *p;
        }
        let p = (FIRST_LINK_PORT..u16::MAX)
            .find(|p| !self.taken.contains(p) && TcpListener::bind(("127.0.0.1", *p)).is_ok())
            .unwrap_or(FIRST_LINK_PORT);
        self.taken.push(p);
        self.known.insert(key.clone(), p);
        self.added.insert(key, p);
        p
    }

    /// Merkt die neuen Ports, die der fertige Plan nutzt. Was nur eine frühere Runde brauchte, der
    /// noch Werte fehlten, vergibt ocdeck beim nächsten Mal neu.
    fn save<'l>(self, app: &App, links: impl Iterator<Item = &'l Link>) {
        let used: BTreeMap<String, u16> = links
            .filter_map(|l| {
                let key = link_key(self.context, &l.namespace, &l.target(), l.port);
                let port = *self.added.get(&key)?;
                Some((key, port))
            })
            .collect();
        if !used.is_empty() {
            let _ = app.settings.update(|s| s.local_ports.extend(used));
        }
    }
}

/// Schreibt Env-Datei und Dateien aus dem Pod.
pub fn write(computed: &Computed, w: &WorkloadRef) -> Result<(), Error> {
    let (target, namespace, context) = (w.target(), w.namespace(), w.context());
    let header = format!(
        "ocdeck: {target} in {namespace} ({context})\nVon ocdeck geschrieben und bei jedem Start neu erzeugt. Änderungen gehen verloren.\nNur für dich lesbar: Sie enthält Werte aus Secrets."
    );
    let (plan, paths) = (&computed.plan, &computed.paths);
    let env_file = intellij::env_file(&header, plan.vars.iter().map(|v| (v.name.as_str(), v.value.as_str())));
    disk::write_private(&paths.env_file, env_file.as_bytes())?;
    if !plan.hosts.is_empty() {
        disk::write_private(&paths.agent_jar(), &hosts::agent_jar())?;
        disk::write_private(&paths.hosts_list(), hosts::hosts_file(&plan.hosts, hosts::distinct_loopback()).as_bytes())?;
    }
    paths.write_files(&plan.files)
}

/// Was ein lokaler Start übernähme, für die Oberfläche. Werte aus Secrets sind verdeckt.
#[derive(Serialize)]
pub struct Preview {
    id: String,
    /// Der gemerkte lokale Start dieses Workloads.
    setup: Option<LocalSetup>,
    vars: Vec<Var>,
    files: Vec<LocalFile>,
    links: Vec<UsedLink>,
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
    /// Der Ordner des lokalen Starts.
    dir: Folder,
    /// Darin die Kopien der Dateien aus dem Pod.
    files_dir: Folder,
}

/// Ein Forward und die Variablen, deren Adressen über ihn gehen.
#[derive(Serialize)]
struct UsedLink {
    #[serde(flatten)]
    link: Link,
    vars: BTreeSet<String>,
}

/// Ein Ordner auf dem Rechner; `short` zum Anzeigen, mit `~` für den Benutzerordner.
#[derive(Serialize)]
struct Folder {
    path: String,
    short: String,
}

impl Folder {
    fn new(path: &Path) -> Self {
        Folder { path: disk::slash_path(path), short: disk::short_path(path, dirs::home_dir().as_deref()) }
    }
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
    let setup = settings.local.get(&id).filter(|s| s.workload == *w).cloned();
    let ports = if ports.is_empty() { setup.as_ref().map(|s| s.ports.clone()).unwrap_or_default() } else { ports };
    let Computed { mut plan, workload, container, paths } = compute(app, &id, w, &ports).await?;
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
        links: plan.links.into_iter().map(|(link, vars)| UsedLink { link, vars }).collect(),
        hosts: plan.hosts,
        skipped: plan.skipped,
        notes: plan.notes,
        ports: app_ports,
        redirected: takeover::mark(&workload),
        debug: debug::is_active(&workload),
        protected: app.settings.is_protected(w.context()),
        projects: intellij::recent_projects(),
        env_file: disk::slash_path(&paths.env_file),
        dir: Folder::new(&paths.dir),
        files_dir: Folder::new(&paths.files()),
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
        app.settings.ensure_writable(w.context())?;
    }
    if choice.ports.iter().any(|(p, l)| *p == 0 || *l == 0) {
        return Err(Error::invalid("Ungültiger Port."));
    }
    let id = new_id(&app.settings.get().local, w);
    let mut setup = LocalSetup {
        workload: w.clone(),
        project: choice.project.trim().to_string(),
        main_class: choice.main_class.trim().to_string(),
        module: choice.module.trim().to_string(),
        intercept: choice.intercept,
        ports: choice.ports.into_iter().filter(|(p, l)| p != l).collect(),
    };
    let computed = compute(app, &id, w, &setup.ports).await?;
    write(&computed, w)?;
    let env_file = disk::slash_path(&computed.paths.env_file);
    let mut written = Vec::new();
    if !setup.project.is_empty() {
        let project = PathBuf::from(&setup.project);
        if !project.is_absolute() || !project.is_dir() {
            return Err(Error::invalid("Den Projektordner gibt es nicht."));
        }
        if setup.main_class.is_empty() || setup.module.is_empty() {
            let found = intellij::detect(project.clone(), w.name().to_string()).await?;
            if setup.main_class.is_empty() {
                setup.main_class = found.main_class;
            }
            if setup.module.is_empty() {
                setup.module = found.module;
            }
        }
        let prepare = intellij::prepare_command(&app.config_dir, app.oc.bin(), &id)?;
        let config = intellij::RunConfig { id: &id, main_class: &setup.main_class, module: &setup.module, env_file: &env_file, prepare: &prepare };
        let paths = intellij::write(&project, &config).map_err(|e| Error::io(format!("Die Run-Konfiguration lässt sich nicht schreiben: {e}")))?;
        written = paths.iter().map(|p| disk::slash_path(p)).collect();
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
    RunPaths::new(&app.config_dir, id).remove();
    let _ = app.events.send(Event::Local);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup(workload: WorkloadRef) -> LocalSetup {
        LocalSetup {
            workload,
            project: String::new(),
            main_class: String::new(),
            module: String::new(),
            intercept: false,
            ports: BTreeMap::new(),
        }
    }

    #[test]
    fn ids_are_short_and_unique() {
        let orders_api = |context: &str| WorkloadRef::new(context, "orders", "deployment/orders-api").unwrap();
        let mut setups = BTreeMap::new();
        assert_eq!(new_id(&setups, &orders_api("dev")), "orders-api");
        setups.insert("orders-api".to_string(), setup(orders_api("dev")));
        assert_eq!(new_id(&setups, &orders_api("dev")), "orders-api", "derselbe Workload behält seine Kennung");
        assert_eq!(new_id(&setups, &orders_api("test")), "orders-api-orders");
        setups.insert("orders-api-orders".to_string(), setup(orders_api("test")));
        assert_eq!(new_id(&setups, &orders_api("prod")), "orders-api-2");
        assert!(valid_id("orders-api-2") && !valid_id("../x") && !valid_id(""));
    }
}
