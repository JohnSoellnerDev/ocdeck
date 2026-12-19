//! Set up a local run. This covers the id, the state from the cluster, the env file and files,
//! the preview for the UI and the run configurations for IntelliJ.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    net::TcpListener,
    path::{Path, PathBuf},
    sync::Arc,
};

use futures_util::future::join_all;
use serde::Serialize;
use serde_json::Value;

use crate::{
    app::App,
    debug, disk, hosts, intellij,
    kube::{self, WorkloadRef},
    local::{self, HostRoute, Link, LocalFile, Missing, Note, RunPaths, Skipped, Var},
    settings::LocalSetup,
    takeover, Error,
};

/// First local port for forwards to services.
const FIRST_LINK_PORT: u16 = 15000;
/// How often `compute` works out the plan at most. ocdeck fetches what the plan still needs and
/// works it out again. Only with the ConfigMaps and Secrets are all values there. Only with the
/// services from other namespaces does the plan see Kafka there. Only with Kafka's pods are the
/// routes to the single brokers there.
const PLAN_ROUNDS: u32 = 4;
/// How values from secrets look in the preview.
const HIDDEN: &str = "••••••";

/// The longest id of a local run.
const MAX_ID: usize = 120;

/// An id for a new local run. It is the name of the workload, with the namespace if needed. A long
/// name is cut so the id still fits in `MAX_ID`.
pub fn new_id(setups: &BTreeMap<String, LocalSetup>, w: &WorkloadRef) -> String {
    if let Some((id, _)) = setups.iter().find(|(_, s)| s.workload == *w) {
        return id.clone();
    }
    let clean = |s: &str| s.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' }).collect::<String>();
    let with = |suffix: &str| {
        let mut base = clean(w.name());
        base.truncate(MAX_ID - suffix.len());
        format!("{}{suffix}", base.trim_end_matches('-'))
    };
    let mut candidates = vec![with(""), with(&format!("-{}", clean(w.namespace())))];
    candidates.extend((2..100).map(|n| with(&format!("-{n}"))));
    candidates.into_iter().find(|c| !setups.contains_key(c)).unwrap_or_else(|| with(""))
}

/// The id ends up in file names (env file, own folder) and in run configurations.
pub fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= MAX_ID && id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// The result of the computation, with the paths where it lands.
pub struct Computed {
    pub plan: local::Plan,
    pub workload: Value,
    /// The container as it looks without the redirect (see `takeover::original_container`).
    pub container: Value,
    pub paths: RunPaths,
}

/// Fetches everything from the cluster and works out the local run. New local ports for services
/// are stored, so the addresses stay the same from one start to the next.
pub async fn compute(app: &App, id: &str, w: &WorkloadRef, ports: &BTreeMap<u16, u16>) -> Result<Computed, Error> {
    let workload = w.get(&app.oc).await?;
    let container = takeover::original_container(&workload)?;
    let mut fetched = Fetched::new(app, w).await;
    let paths = RunPaths::new(&app.config_dir, id);
    let mut book = PortBook::new(app, w.context(), ports);
    let mut round = 0;
    let plan = loop {
        let inputs = local::Inputs {
            namespace: w.namespace(),
            workload: &workload,
            container: &container,
            configmaps: &fetched.configmaps,
            secrets: &fetched.secrets,
            services: &fetched.services,
            pods: &fetched.pods,
        };
        let plan = local::plan(&inputs, &paths, ports, &mut |ns: &str, target: &str, port: u16| book.port(ns, target, port));
        round += 1;
        if round >= PLAN_ROUNDS || !fetched.fetch(app, w, &plan.missing).await {
            break plan;
        }
    };
    book.save(app, plan.links.keys());
    Ok(Computed { plan, workload, container, paths })
}

/// What `compute` fetched from the cluster for the plan (see `local::Inputs`).
struct Fetched {
    configmaps: HashMap<String, Value>,
    secrets: HashMap<String, Value>,
    services: HashMap<(String, String), Value>,
    pods: HashMap<(String, String), Vec<Value>>,
    /// What ocdeck already asked for. It doesn't ask a second time for what it could not fetch.
    asked: Missing,
}

impl Fetched {
    /// At first only the services in the workload's namespace.
    async fn new(app: &App, w: &WorkloadRef) -> Self {
        let namespace = w.namespace();
        let mut services = HashMap::new();
        if let Ok(list) = kube::get_json(&app.oc, w.context(), namespace, &["services"]).await {
            for svc in kube::items(&list) {
                if let Some(name) = kube::text(svc, "/metadata/name") {
                    services.insert((namespace.to_string(), name), svc.clone());
                }
            }
        }
        Fetched { configmaps: HashMap::new(), secrets: HashMap::new(), services, pods: HashMap::new(), asked: Missing::default() }
    }

    /// Fetches at once everything the plan lacks that was not asked for yet. `false` means there
    /// was nothing new to fetch.
    async fn fetch(&mut self, app: &App, w: &WorkloadRef, missing: &Missing) -> bool {
        let configmaps = not_asked(&missing.configmaps, &mut self.asked.configmaps);
        let secrets = not_asked(&missing.secrets, &mut self.asked.secrets);
        let services = not_asked(&missing.services, &mut self.asked.services);
        let pods = not_asked(&missing.pods, &mut self.asked.pods);
        if configmaps.is_empty() && secrets.is_empty() && services.is_empty() && pods.is_empty() {
            return false;
        }
        let (oc, context, namespace) = (&app.oc, w.context(), w.namespace());
        let in_namespace = |kind: &'static str, name: String| async move {
            let object = kube::get_json(oc, context, namespace, &[kind, &name]).await.ok()?;
            Some((name, object))
        };
        let service = |(ns, name): (String, String)| async move {
            let object = kube::get_json(oc, context, &ns, &["service", &name]).await.ok()?;
            Some(((ns, name), object))
        };
        let known = &self.services;
        let pods_behind = |key: (String, String)| async move {
            // Without the pods only the routes to the single brokers are missing. The plan works without them.
            let found = match known.get(&key) {
                Some(service) => kube::pods_of(oc, context, &key.0, service).await.unwrap_or_default(),
                None => Vec::new(),
            };
            (key, found)
        };
        let (configmaps, secrets, services, pods) = tokio::join!(
            join_all(configmaps.into_iter().map(|name| in_namespace("configmap", name))),
            join_all(secrets.into_iter().map(|name| in_namespace("secret", name))),
            join_all(services.into_iter().map(service)),
            join_all(pods.into_iter().map(pods_behind)),
        );
        self.configmaps.extend(configmaps.into_iter().flatten());
        self.secrets.extend(secrets.into_iter().flatten());
        self.services.extend(services.into_iter().flatten());
        self.pods.extend(pods);
        true
    }
}

/// What from `missing` is not in `asked` yet. It is added there.
fn not_asked<T: Ord + Clone>(missing: &BTreeSet<T>, asked: &mut BTreeSet<T>) -> Vec<T> {
    let new: Vec<T> = missing.difference(asked).cloned().collect();
    asked.extend(new.iter().cloned());
    new
}

/// The id of the forward to a service, unique across clusters and namespaces. `target` is like
/// `Link::target`. ocdeck also stores the local port under this id.
pub(super) fn link_key(context: &str, namespace: &str, target: &str, port: u16) -> String {
    format!("{context}|{namespace}|{target}:{port}")
}

/// The local ports of the forwards. A service keeps its port from one start to the next (stored in
/// the settings), so the addresses in the env file stay the same.
struct PortBook<'a> {
    context: &'a str,
    /// By `link_key`.
    known: BTreeMap<String, u16>,
    /// Ports already in use. These are the stored ones, the app's and those of the forwards in the profiles.
    taken: Vec<u16>,
    /// What still goes into the settings.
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

    /// The local port for `port` of `target` in `namespace`.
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

    /// Stores the new ports that the finished plan uses. A port that only an earlier round needed,
    /// while values were still missing, is handed out again next time.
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

/// Writes the env file and the files from the pod.
pub fn write(computed: &Computed, w: &WorkloadRef) -> Result<(), Error> {
    let (target, namespace, context) = (w.target(), w.namespace(), w.context());
    let header = format!(
        "ocdeck: {target} in {namespace} ({context})\nWritten by ocdeck and created again at every start. Changes are lost.\nOnly you can read it. It contains values from secrets."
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

/// What a local run would take over, for the UI. Values from secrets are hidden. The targets of the
/// forwards and the Kafka names are shown, even if a secret names them.
#[derive(Serialize)]
pub struct Preview {
    id: String,
    /// The stored local run of this workload.
    setup: Option<LocalSetup>,
    vars: Vec<Var>,
    files: Vec<LocalFile>,
    links: Vec<UsedLink>,
    hosts: Vec<HostRoute>,
    skipped: Vec<Skipped>,
    notes: Vec<Note>,
    ports: Vec<AppPort>,
    /// Who has redirected the workload right now.
    redirected: Option<takeover::Mark>,
    /// The debugger is running in the workload right now.
    debug: bool,
    protected: bool,
    /// Projects recently opened in IntelliJ.
    projects: Vec<String>,
    env_file: String,
    /// The folder of the local run.
    dir: Folder,
    /// The folder in it with the copies of the files from the pod.
    files_dir: Folder,
}

/// A forward and the variables whose addresses go through it.
#[derive(Serialize)]
struct UsedLink {
    #[serde(flatten)]
    link: Link,
    vars: BTreeSet<String>,
}

/// A folder on the machine. `short` is for display, with `~` for the home folder.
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

/// A port of the app. `local` is the port on the machine.
#[derive(Serialize)]
struct AppPort {
    port: u16,
    name: Option<String>,
    local: u16,
}

/// What a local run of the workload would take over. `ports` moves ports of the app on the machine.
/// Without it, the ports of the stored run apply.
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

/// What the user picks for a local run.
pub struct Choice {
    /// Folder of the IntelliJ project. Empty if only the env file is needed.
    pub project: String,
    /// Main class and module. ocdeck looks in the project for what is missing.
    pub main_class: String,
    pub module: String,
    pub intercept: bool,
    /// Ports of the app in the pod and on the machine.
    pub ports: BTreeMap<u16, u16>,
}

/// A local run that was set up and what ocdeck wrote for it.
#[derive(Serialize)]
pub struct Saved {
    id: String,
    setup: LocalSetup,
    /// The run configurations in the project.
    written: Vec<String>,
    env_file: String,
    /// The name of the run configuration in IntelliJ.
    run_config: String,
}

/// Sets up a local run. It stores the run, writes the env file and files and, with a project, the
/// run configurations for IntelliJ.
pub async fn save(app: &App, w: &WorkloadRef, choice: Choice) -> Result<Saved, Error> {
    if choice.intercept {
        app.settings.ensure_writable(w.context())?;
    }
    if choice.ports.iter().any(|(p, l)| *p == 0 || *l == 0) {
        return Err(Error::invalid("Invalid port."));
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
            return Err(Error::invalid("The project folder doesn't exist."));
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
        let config =
            intellij::RunConfig { id: &id, main_class: &setup.main_class, module: &setup.module, env_file: &env_file, prepare: &prepare };
        let paths = intellij::write(&project, &config).map_err(|e| Error::io(format!("The run configuration can't be written: {e}")))?;
        written = paths.iter().map(|p| disk::slash_path(p)).collect();
    }
    app.local.save_setup(&app.settings, id.clone(), setup.clone())?;
    Ok(Saved { run_config: intellij::app_name(&id), id, setup, written, env_file })
}

/// Forgets a local run along with its run configurations and files.
pub async fn remove(app: &Arc<App>, id: &str) -> Result<(), Error> {
    super::stop(app, id).await?;
    let removed = app.local.remove_setup(&app.settings, id)?;
    if let Some(setup) = removed.filter(|s| !s.project.is_empty()) {
        intellij::remove(Path::new(&setup.project), id);
    }
    RunPaths::new(&app.config_dir, id).remove();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn setup(workload: WorkloadRef) -> LocalSetup {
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
        assert_eq!(new_id(&setups, &orders_api("dev")), "orders-api", "the same workload keeps its id");
        assert_eq!(new_id(&setups, &orders_api("test")), "orders-api-orders");
        setups.insert("orders-api-orders".to_string(), setup(orders_api("test")));
        assert_eq!(new_id(&setups, &orders_api("prod")), "orders-api-2");
        assert!(valid_id("orders-api-2") && !valid_id("../x") && !valid_id(""));
    }

    /// Found by the property test. A long name with the namespace gave an id that `valid_id` refused.
    #[test]
    fn ids_of_long_names_are_cut_to_fit() {
        let name = format!("a{}", "b".repeat(200));
        let w = WorkloadRef::new("dev", "orders", &format!("deployment/{name}")).unwrap();
        let first = new_id(&BTreeMap::new(), &w);
        assert_eq!(first, name[..120]);
        let setups = BTreeMap::from([(first.clone(), setup(WorkloadRef::new("test", "orders", &format!("deployment/{name}")).unwrap()))]);
        let second = new_id(&setups, &w);
        assert_eq!(second, format!("{}-orders", &name[..113]));
        assert!(valid_id(&second));
    }
}

#[cfg(test)]
mod proptests {
    use std::path::{Component, Path};

    use proptest::prelude::*;

    use super::*;
    use crate::strategies::{text, SHELL_SPECIAL};

    proptest! {
        /// The ID becomes a file name, a folder name and part of a run configuration. An accepted ID
        /// is one plain name.
        #[test]
        fn accepted_ids_are_one_file_name(id in text()) {
            if valid_id(&id) {
                let mut parts = Path::new(&id).components();
                prop_assert!(matches!(parts.next(), Some(Component::Normal(n)) if n == id.as_str()), "{id:?}");
                prop_assert!(parts.next().is_none(), "{id:?}");
                prop_assert!(!id.contains(|c: char| SHELL_SPECIAL.contains(c) || "<>&\"".contains(c)), "{id:?}");
            }
        }

        /// Every workload gets an ID that ocdeck accepts, however long its name is.
        #[test]
        fn every_workload_gets_a_valid_id(
            name in "[a-z0-9]([a-z0-9.-]{0,250}[a-z0-9])?",
            namespace in "[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?",
            taken in prop::collection::vec(0..3usize, 0..3),
        ) {
            let w = WorkloadRef::new("dev", &namespace, &format!("deployment/{name}")).unwrap();
            let mut setups = BTreeMap::new();
            for _ in taken {
                let id = new_id(&setups, &w);
                prop_assert!(valid_id(&id), "{id:?} for {name:?}");
                let other = WorkloadRef::new("other", &namespace, &format!("deployment/{name}")).unwrap();
                setups.insert(id, tests::setup(other));
            }
            let id = new_id(&setups, &w);
            prop_assert!(valid_id(&id), "{id:?} for {name:?}");
            prop_assert!(!setups.contains_key(&id), "{id:?} is taken");
        }
    }
}
