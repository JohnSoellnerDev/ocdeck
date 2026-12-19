//! Run a service on your own machine, with the same configuration as in the cluster.
//!
//! For this, ocdeck reads the Deployment's container. That covers `env` and `envFrom` with the values
//! from ConfigMaps and Secrets, facts from the pod (`fieldRef`, `resourceFieldRef`), the `-D` options
//! from `JAVA_TOOL_OPTIONS` and similar, and Spring arguments like `--spring.profiles.active=dev`.
//! It writes the files that ConfigMaps and Secrets put into the pod to a folder of its own.
//!
//! ocdeck rewrites what points to other services in the cluster (`http://payment-api:8080`,
//! `redis.ns.svc:6379` …) to `localhost` with a forward. Paths to the mounted files then point to
//! the copies. The result goes into an env file that IntelliJ reads at start.
//!
//! `localrun::setup::compute` fetches the values from the cluster. This module turns them into the
//! plan (`plan`). `RunPaths` says where it lands on the machine.

mod addresses;
mod jvm;
mod paths;
mod pod;

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{disk, intellij};
use addresses::Forwards;
use paths::Copies;

pub use jvm::JVM_VARS;
pub use paths::RunPaths;

/// Variables that mean something else on the machine than in the pod. ocdeck doesn't take them over.
/// `jvm_options` handles the JVM variables.
const MACHINE_VARS: &[&str] = &["PATH", "HOME", "HOSTNAME", "USER", "SHELL", "TMPDIR", "JAVA_HOME", "LD_PRELOAD", "LD_LIBRARY_PATH"];
/// The default port of Spring Boot. If it is somewhere else locally and no variable names it,
/// ocdeck creates `SERVER_PORT`.
const SPRING_BOOT_PORT: u16 = 8080;

/// An environment variable for the local run.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Var {
    pub name: String,
    pub value: String,
    pub origin: Origin,
    /// The value or the value in the pod contains a value from a secret, also through `$(NAME)`, a JVM
    /// option or a Spring argument. The preview hides both.
    pub secret: bool,
    /// ocdeck adapted the value for the machine (addresses, paths, ports, options) or created the
    /// variable itself. In the second case `pod_value` is missing.
    pub changed: bool,
    /// The value in the pod, if ocdeck adapted it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pod_value: Option<String>,
}

impl Var {
    /// A variable as a step creates it. It is secret if it comes from a secret. If its value takes
    /// something from a secret in another way, the step marks that later. Only `Draft::finish` sets
    /// `changed` and `pod_value`.
    fn new(name: impl Into<String>, value: impl Into<String>, origin: Origin) -> Self {
        let secret = matches!(origin, Origin::Secret { .. });
        Var { name: name.into(), value: value.into(), origin, secret, changed: false, pod_value: None }
    }
}

/// Where a variable comes from.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Origin {
    /// `env` of the container in the workload.
    Workload,
    ConfigMap {
        name: String,
    },
    Secret {
        name: String,
    },
    /// Facts about the pod, from `fieldRef` or `resourceFieldRef`.
    Pod,
    /// ocdeck creates the variable. `why` says what for, to show in the UI.
    Ocdeck {
        why: &'static str,
    },
}

/// A file that comes from a ConfigMap or a Secret in the pod.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct LocalFile {
    /// Path in the pod, for example `/config/application.yml`.
    pub pod_path: String,
    pub secret: bool,
    #[serde(skip)]
    pub content: Vec<u8>,
}

/// A service in the cluster that the app talks to, and the local port of its forward.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Link {
    pub namespace: String,
    pub service: String,
    pub port: u16,
    pub local_port: u16,
    /// A single pod instead of the service, like a Kafka broker. `service` is then the headless
    /// service that gives the pod its name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pod: Option<String>,
}

impl Link {
    /// The target for `oc port-forward`.
    pub fn target(&self) -> String {
        Link::target_of(&self.service, self.pod.as_deref())
    }

    /// The target for `oc port-forward` to `service` or, with `pod`, to a single pod behind it.
    fn target_of(service: &str, pod: Option<&str>) -> String {
        match pod {
            Some(pod) => format!("pod/{pod}"),
            None => format!("service/{service}"),
        }
    }
}

/// A name from the cluster that the local app keeps (Kafka). Its JVM resolves it through ocdeck's
/// agent to an address on the machine. ocdeck accepts on `port` there and passes the connection on
/// to the forward of `link` (see `hosts.rs`).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct HostRoute {
    pub host: String,
    pub port: u16,
    pub link: Link,
}

/// A variable, a `-D` option or a Spring property from the pod that ocdeck doesn't take over.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Skipped {
    pub name: String,
    pub reason: String,
}

/// A note. `about` names what it is about. That is a variable, a file in the pod or a source
/// like `ConfigMap app-env`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Note {
    pub about: String,
    pub text: String,
}

/// What ocdeck needs from the cluster to work out the local run.
pub struct Inputs<'a> {
    pub namespace: &'a str,
    pub workload: &'a Value,
    /// The container as it looks without the redirect (command and arguments of the app).
    pub container: &'a Value,
    /// ConfigMaps and Secrets found, by name (JSON from `oc get`). `Plan::missing` names
    /// what is missing.
    pub configmaps: &'a HashMap<String, Value>,
    pub secrets: &'a HashMap<String, Value>,
    /// Known services as (namespace, name).
    pub services: &'a HashMap<(String, String), Value>,
    /// Pods behind a service (namespace, name), for the Kafka brokers.
    pub pods: &'a HashMap<(String, String), Vec<Value>>,
}

impl Inputs<'_> {
    /// The ConfigMap `name`. If it is missing, `missing` notes it so it can be fetched later.
    fn configmap(&self, name: &str, missing: &mut Missing) -> Option<&Value> {
        lookup(self.configmaps, name, &mut missing.configmaps)
    }

    /// The Secret `name`. If it is missing, `missing` notes it so it can be fetched later.
    fn secret(&self, name: &str, missing: &mut Missing) -> Option<&Value> {
        lookup(self.secrets, name, &mut missing.secrets)
    }
}

/// `name` from `objects`. If it is missing there, it goes into `missing`.
fn lookup<'v>(objects: &'v HashMap<String, Value>, name: &str, missing: &mut BTreeSet<String>) -> Option<&'v Value> {
    let object = objects.get(name);
    if object.is_none() {
        missing.insert(name.to_string());
    }
    object
}

/// The local run as `plan` works it out.
#[derive(Debug)]
pub struct Plan {
    /// Sorted by name.
    pub vars: Vec<Var>,
    pub files: Vec<LocalFile>,
    /// The forwards, each with the variables whose addresses go through it.
    pub links: BTreeMap<Link, BTreeSet<String>>,
    /// Names from the cluster that the app keeps (Kafka), with their target.
    pub hosts: Vec<HostRoute>,
    /// What ocdeck doesn't take over from the pod, with the reason.
    pub skipped: Vec<Skipped>,
    /// Notes about a variable, a file or a source.
    pub notes: Vec<Note>,
    pub missing: Missing,
}

/// What ocdeck can still fetch from the cluster for the plan, to work it out again.
#[derive(Debug, Default)]
pub struct Missing {
    /// ConfigMaps and Secrets in the workload's namespace that `Inputs` lacks.
    pub configmaps: BTreeSet<String>,
    pub secrets: BTreeSet<String>,
    /// Services in other namespaces that something points to and that `Inputs::services` lacks.
    pub services: BTreeSet<(String, String)>,
    /// Kafka services whose pods `Inputs::pods` lacks.
    pub pods: BTreeSet<(String, String)>,
}

/// What ocdeck reports about the plan, along with what it can still fetch from the cluster for it.
#[derive(Default)]
struct Report {
    skipped: Vec<Skipped>,
    notes: Vec<Note>,
    missing: Missing,
}

impl Report {
    fn skip(&mut self, name: impl Into<String>, reason: impl Into<String>) {
        self.skipped.push(Skipped { name: name.into(), reason: reason.into() });
    }

    fn note(&mut self, about: impl Into<String>, text: impl Into<String>) {
        self.notes.push(Note { about: about.into(), text: text.into() });
    }
}

/// The plan while it is built. The steps of `plan` are methods on it, each in the module of its
/// topic (`jvm`, `paths`, `addresses`).
struct Draft<'a> {
    inputs: &'a Inputs<'a>,
    /// The variables as in the pod. They serve `$(NAME)` in command and arguments, showing adapted
    /// values next to the original, and a variable that `set` sets again after it was removed.
    in_pod: BTreeMap<String, Var>,
    vars: BTreeMap<String, Var>,
    files: Vec<LocalFile>,
    copies: Copies,
    forwards: Forwards<'a>,
    report: Report,
}

/// Works out the local run whose files are under `run_paths`. `ports` moves ports of the app to
/// other local ports. `local_port` returns the local port of a forward (namespace, target like
/// `Link::target`, port).
pub fn plan(inputs: &Inputs, run_paths: &RunPaths, ports: &BTreeMap<u16, u16>, local_port: &mut dyn FnMut(&str, &str, u16) -> u16) -> Plan {
    let mut d = Draft::read(inputs, &disk::slash_path(&run_paths.files()), local_port);
    // Before `var_paths`, because what only applies in the pod (`PATH`, `HOME` …) is not a path of
    // the app. JVM options and Spring properties rewrite their paths one by one, so a missing path
    // only costs its own option and not the whole variable.
    d.drop_machine_vars();
    let words = d.option_words();
    d.jvm_options(&words);
    d.spring_json(&words);
    d.var_paths();
    d.addresses();
    d.file_paths();
    // Only once all paths are rewritten is it clear which mounts nothing points to.
    d.spring_locations();
    // After the addresses, because a port that already points to a forward is not one of the app.
    d.app_ports(ports);
    d.drop_unwritable();
    // Last, because if `JAVA_TOOL_OPTIONS` were dropped after this, the agent would go with it.
    d.kafka_agent(run_paths);
    d.finish()
}

impl<'a> Draft<'a> {
    /// The container as in the pod. That is its variables and the files from its volumes, whose
    /// copies are under `files_dir`.
    fn read(inputs: &'a Inputs<'a>, files_dir: &str, local_port: &'a mut dyn FnMut(&str, &str, u16) -> u16) -> Self {
        let mut report = Report::default();
        let vars = pod::env_vars(inputs, &mut report);
        let in_pod = vars.clone();
        let (files, mounts) = pod::mounted_files(inputs, &mut report);
        let copies = Copies::new(files_dir, mounts, &files);
        let forwards = Forwards::new(inputs, local_port);
        Draft { inputs, in_pod, vars, files, copies, forwards, report }
    }

    /// Sets a variable. If a step removed it, it comes back as it was in the pod (origin, secret),
    /// because its value in the pod is shown next to it. If the pod didn't have it, ocdeck creates it.
    /// `why` says what for.
    fn set(&mut self, name: &str, value: String, why: &'static str) -> &mut Var {
        let in_pod = &self.in_pod;
        let var = self.vars.entry(name.to_string()).or_insert_with(|| match in_pod.get(name) {
            Some(before) => before.clone(),
            None => Var::new(name, "", Origin::Ocdeck { why }),
        });
        var.value = value;
        var
    }

    fn drop_machine_vars(&mut self) {
        for name in MACHINE_VARS {
            if self.vars.remove(*name).is_some() {
                self.report.skip(*name, "only applies in the pod");
            }
        }
    }

    /// Ports of the app that are different locally.
    fn app_ports(&mut self, ports: &BTreeMap<u16, u16>) {
        for (&pod, &here) in ports.iter().filter(|(p, l)| p != l) {
            let mut hit = false;
            for v in self.vars.values_mut().filter(|v| v.name.ends_with("PORT") && v.value.trim() == pod.to_string()) {
                v.value = here.to_string();
                hit = true;
            }
            if !hit && pod == SPRING_BOOT_PORT && !self.vars.contains_key("SERVER_PORT") {
                self.set("SERVER_PORT", here.to_string(), "Port on this machine");
            }
        }
    }

    /// What doesn't fit into the env file is dropped (see `intellij::env_problem`).
    fn drop_unwritable(&mut self) {
        let report = &mut self.report;
        self.vars.retain(|name, v| match intellij::env_problem(name, &v.value) {
            Some(reason) => {
                report.skip(name.clone(), reason);
                false
            }
            None => true,
        });
    }

    /// The finished plan. Only here is it decided what counts as adapted. What the pod didn't have,
    /// ocdeck created (“new”). Otherwise, what ends up different from the pod is adapted.
    fn finish(self) -> Plan {
        let Draft { in_pod, vars, files, mut forwards, report, .. } = self;
        // What was dropped after the rewriting uses no forward.
        for users in forwards.links.values_mut() {
            users.retain(|name| vars.contains_key(name));
        }
        let vars = vars
            .into_values()
            .map(|mut v| {
                v.pod_value = in_pod.get(&v.name).map(|before| &before.value).filter(|before| **before != v.value).cloned();
                v.changed = v.pod_value.is_some() || !in_pod.contains_key(&v.name);
                v
            })
            .collect();
        Plan {
            vars,
            files,
            links: forwards.links,
            hosts: forwards.hosts,
            skipped: report.skipped,
            notes: report.notes,
            missing: report.missing,
        }
    }
}

/// The tests of `plan` and what the tests of the steps share with them.
#[cfg(test)]
#[path = "../../tests/unit/local/local.tests.rs"]
mod tests;
