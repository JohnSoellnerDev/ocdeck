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
mod tests {
    use std::path::{Path, PathBuf};

    use base64::Engine;
    use serde_json::json;

    use super::*;

    pub(super) fn b64(s: &str) -> String {
        base64::engine::general_purpose::STANDARD.encode(s)
    }

    /// A workload with everything `plan` knows.
    pub(super) struct Fixture {
        pub(super) workload: Value,
        configmaps: HashMap<String, Value>,
        secrets: HashMap<String, Value>,
        services: HashMap<(String, String), Value>,
    }

    impl Fixture {
        pub(super) fn container(&self) -> &Value {
            &self.workload["spec"]["template"]["spec"]["containers"][0]
        }
    }

    fn service(ports: &[u16]) -> Value {
        json!({"spec": {"ports": ports.iter().map(|p| json!({"port": p})).collect::<Vec<_>>()}})
    }

    pub(super) fn fixture() -> Fixture {
        let workload = json!({
            "metadata": {"name": "checkout-api"},
            "spec": {"template": {
                "metadata": {"labels": {"app": "checkout-api", "team": "orders"}},
                "spec": {
                    "serviceAccountName": "checkout",
                    "containers": [{
                        "name": "app",
                        "command": ["java", "-Dfrom.command=1", "-jar", "/app/app.jar"],
                        "args": ["--spring.profiles.active=$(PROFILE)", "--add-opens=java.base/java.lang=ALL-UNNAMED"],
                        "resources": {"limits": {"memory": "512Mi", "cpu": "1500m"}},
                        "envFrom": [
                            {"configMapRef": {"name": "checkout-config"}, "prefix": "CFG_"},
                            {"secretRef": {"name": "checkout-secrets"}},
                            {"configMapRef": {"name": "missing-optional", "optional": true}}
                        ],
                        "env": [
                            {"name": "PROFILE", "value": "dev"},
                            {"name": "GREETING", "value": "Hello $(CFG_NAME), $$(PROFILE) stays"},
                            {"name": "DB_PASSWORD", "valueFrom": {"secretKeyRef": {"name": "db", "key": "password"}}},
                            {"name": "LEVEL", "valueFrom": {"configMapKeyRef": {"name": "checkout-config", "key": "LEVEL"}}},
                            {"name": "POD_NAMESPACE", "valueFrom": {"fieldRef": {"fieldPath": "metadata.namespace"}}},
                            {"name": "POD_IP", "valueFrom": {"fieldRef": {"fieldPath": "status.podIP"}}},
                            {"name": "TEAM", "valueFrom": {"fieldRef": {"fieldPath": "metadata.labels['team']"}}},
                            {"name": "MEMORY_MB", "valueFrom": {"resourceFieldRef": {"resource": "limits.memory", "divisor": "1Mi"}}},
                            {"name": "CPUS", "valueFrom": {"resourceFieldRef": {"resource": "limits.cpu"}}},
                            {"name": "JAVA_TOOL_OPTIONS", "value": "-Xmx400m -Dfrom.tool=\"a b\" -javaagent:/agent.jar"},
                            {"name": "SHIPPING_URL", "value": "http://shipping-api/api"},
                            {"name": "LEDGER_URL", "value": "http://ledger.payments.svc.cluster.local:8080/v1"},
                            {"name": "UNKNOWN_URL", "value": "http://nowhere.other.svc:9000"},
                            {"name": "APP_NAME", "value": "shipping-api"},
                            {"name": "REDIS_HOST", "value": "redis"},
                            {"name": "REDIS_PORT", "value": "6379"},
                            {"name": "DOCS", "value": "https://shipping-api.example.com/docs"},
                            {"name": "TRUSTSTORE", "value": "/etc/certs/truststore.jks"},
                            {"name": "PATH", "value": "/opt/bin"},
                            {"name": "MANAGEMENT_SERVER_PORT", "value": "8081"}
                        ],
                        "volumeMounts": [
                            {"name": "config", "mountPath": "/config"},
                            {"name": "certs", "mountPath": "/etc/certs/"},
                            {"name": "single", "mountPath": "/app/extra.properties", "subPath": "extra.properties"}
                        ]
                    }],
                    "volumes": [
                        {"name": "config", "configMap": {"name": "checkout-files"}},
                        {"name": "certs", "secret": {"secretName": "certs", "items": [{"key": "trust", "path": "truststore.jks"}]}},
                        {"name": "single", "configMap": {"name": "checkout-files"}}
                    ]
                }
            }}
        });
        let configmaps = HashMap::from([
            ("checkout-config".to_string(), json!({"data": {"NAME": "Checkout", "LEVEL": "debug"}})),
            (
                "checkout-files".to_string(),
                json!({"data": {
                    "application.yml": "shipping:\n  url: http://shipping-api:80\nstore: /etc/certs/truststore.jks\n",
                    "extra.properties": "x=1\n"
                }}),
            ),
        ]);
        let secrets = HashMap::from([
            ("checkout-secrets".to_string(), json!({"data": {"API_KEY": b64("s3cret"), "BLOB": "/w=="}})),
            ("db".to_string(), json!({"data": {"password": b64("pw#1\"x")}})),
            ("certs".to_string(), json!({"data": {"trust": b64("TRUST"), "other": b64("not mounted")}})),
        ]);
        let services = HashMap::from([
            (("orders-dev".to_string(), "shipping-api".to_string()), service(&[80])),
            (("payments".to_string(), "ledger".to_string()), service(&[8080])),
            (("orders-dev".to_string(), "redis".to_string()), service(&[6379])),
        ]);
        Fixture { workload, configmaps, secrets, services }
    }

    /// The plan for `fixture()`. The copies are under `FILES`.
    pub(super) fn run(f: &Fixture, ports: &BTreeMap<u16, u16>) -> Plan {
        let inputs = Inputs {
            namespace: "orders-dev",
            workload: &f.workload,
            container: f.container(),
            configmaps: &f.configmaps,
            secrets: &f.secrets,
            services: &f.services,
            pods: &HashMap::new(),
        };
        let mut next = 15000;
        let mut given: HashMap<(String, String, u16), u16> = HashMap::new();
        let mut alloc = |ns: &str, name: &str, port: u16| {
            *given.entry((ns.to_string(), name.to_string(), port)).or_insert_with(|| {
                next += 1;
                next
            })
        };
        plan(&inputs, &RunPaths::new(Path::new("/home/me/ocdeck"), "checkout-api"), ports, &mut alloc)
    }

    /// Where `run` puts the copies.
    pub(super) const FILES: &str = "/home/me/ocdeck/local/checkout-api/files";

    /// The plan for a workload with one container in the namespace `shop` and `secrets`. Every
    /// forward gets port 1, and the files are under `/l`.
    pub(super) fn plan_of(workload: &Value, secrets: &HashMap<String, Value>) -> Plan {
        let (configmaps, services) = (HashMap::new(), HashMap::new());
        let container = &workload["spec"]["template"]["spec"]["containers"][0];
        let inputs =
            Inputs { namespace: "shop", workload, container, configmaps: &configmaps, secrets, services: &services, pods: &HashMap::new() };
        plan(&inputs, &at_l(), &BTreeMap::new(), &mut |_: &str, _: &str, _: u16| 1)
    }

    /// A local run in the folder `/l`.
    pub(super) fn at_l() -> RunPaths {
        RunPaths { env_file: PathBuf::from("/l.env"), dir: PathBuf::from("/l") }
    }

    /// A workload with one container and these variables.
    pub(super) fn with_env(env: Value) -> Value {
        json!({
            "metadata": {"name": "app"},
            "spec": {"template": {"spec": {"containers": [{"name": "app", "env": env}]}}}
        })
    }

    pub(super) fn var<'a>(p: &'a Plan, name: &str) -> Option<&'a Var> {
        p.vars.iter().find(|v| v.name == name)
    }

    pub(super) fn value<'a>(p: &'a Plan, name: &str) -> &'a str {
        var(p, name).map(|v| v.value.as_str()).unwrap_or("<missing>")
    }

    pub(super) fn skipped<'a>(p: &'a Plan, name: &str) -> Option<&'a str> {
        p.skipped.iter().find(|s| s.name == name).map(|s| s.reason.as_str())
    }

    /// No value from `secrets` shows openly in the plan. Not in the value or the pod value of a variable
    /// that doesn't count as secret, not in what ocdeck leaves out, and not in a note. The search is for
    /// the whole value. A test checks a part of it, or what ocdeck rewrites from it (like a path), on
    /// its own.
    pub(super) fn assert_secrets_hidden(p: &Plan, secrets: &HashMap<String, Value>) {
        let from_secrets: Vec<String> = secrets
            .values()
            .flat_map(|s| crate::kube::secret_data(s).into_values())
            .filter_map(|bytes| String::from_utf8(bytes).ok())
            .filter(|v| !v.is_empty())
            .collect();
        assert!(!from_secrets.is_empty(), "without text from a secret this would check nothing");
        let open = p.vars.iter().filter(|v| !v.secret).flat_map(|v| [Some(&v.value), v.pod_value.as_ref()]).flatten();
        let reported = p.skipped.iter().flat_map(|s| [&s.name, &s.reason]).chain(p.notes.iter().flat_map(|n| [&n.about, &n.text]));
        for shown in open.chain(reported) {
            for value in &from_secrets {
                assert!(!shown.contains(value.as_str()), "“{value}” from a secret shows openly in “{shown}”");
            }
        }
    }

    #[test]
    fn values_come_from_configmaps_secrets_and_the_pod() {
        let f = fixture();
        let p = run(&f, &BTreeMap::new());
        assert_secrets_hidden(&p, &f.secrets);
        assert_eq!(value(&p, "CFG_NAME"), "Checkout");
        assert_eq!(value(&p, "API_KEY"), "s3cret");
        assert_eq!(value(&p, "DB_PASSWORD"), "pw#1\"x");
        assert_eq!(var(&p, "DB_PASSWORD").unwrap().origin, Origin::Secret { name: "db".into() });
        assert_eq!(var(&p, "TEAM").unwrap().origin, Origin::Pod);
        assert_eq!(value(&p, "LEVEL"), "debug");
        assert_eq!(value(&p, "GREETING"), "Hello Checkout, $(PROFILE) stays");
        assert_eq!(value(&p, "POD_NAMESPACE"), "orders-dev");
        assert_eq!(value(&p, "POD_IP"), "127.0.0.1");
        assert_eq!(value(&p, "TEAM"), "orders");
        assert_eq!(value(&p, "MEMORY_MB"), "512");
        assert_eq!(value(&p, "CPUS"), "2");
        assert!(var(&p, "PATH").is_none());
        assert!(var(&p, "BLOB").is_none());
        assert!(skipped(&p, "BLOB").is_some_and(|r| r.contains("binary")), "{:?}", p.skipped);
        assert_eq!(skipped(&p, "PATH"), Some("only applies in the pod"));
        assert!(!p.notes.iter().any(|n| n.about.contains("missing-optional") || n.text.contains("missing-optional")));
        assert!(!p.skipped.iter().any(|s| s.reason.contains("missing-optional")));
        let names: Vec<&str> = p.vars.iter().map(|v| v.name.as_str()).collect();
        assert!(names.is_sorted(), "{names:?}");
    }

    #[test]
    fn values_from_secrets_stay_secret_wherever_they_go() {
        let secrets = HashMap::from([
            ("db".to_string(), json!({"data": {"password": b64("s3cret"), "java-opts": b64("-Xmx1g -Dtrust=/etc/certs/trust.jks")}})),
            ("certs".to_string(), json!({"data": {"trust.jks": b64("TRUST")}})),
        ]);
        let plan_for = |env: Value, command: Value, args: Value| {
            let mut workload = with_env(env);
            let spec = &mut workload["spec"]["template"]["spec"];
            spec["containers"][0]["command"] = command;
            spec["containers"][0]["args"] = args;
            spec["containers"][0]["volumeMounts"] = json!([{"name": "certs", "mountPath": "/etc/certs"}]);
            spec["volumes"] = json!([{"name": "certs", "secret": {"secretName": "certs"}}]);
            let p = plan_of(&workload, &secrets);
            assert_secrets_hidden(&p, &secrets);
            p
        };
        let secret = |p: &Plan, name: &str| var(p, name).unwrap_or_else(|| panic!("{name} is missing")).secret;
        let password = json!({"name": "DB_PASSWORD", "valueFrom": {"secretKeyRef": {"name": "db", "key": "password"}}});
        let java = json!(["java", "-Dplain=1", "-jar", "app.jar"]);

        // Through `$(NAME)`, also across several variables. `$$(NAME)` puts in nothing.
        let env = json!([password, {"name": "URL", "value": "postgres://app:$(DB_PASSWORD)@db/app"},
            {"name": "COPY", "value": "$(URL)"}, {"name": "PLAIN", "value": "$$(DB_PASSWORD)"}]);
        let p = plan_for(env, json!([]), json!([]));
        assert!(secret(&p, "URL") && secret(&p, "COPY") && !secret(&p, "PLAIN"));

        // A -D option from a secret whose path ocdeck rewrote.
        let p = plan_for(
            json!([{"name": "JAVA_OPTS", "valueFrom": {"secretKeyRef": {"name": "db", "key": "java-opts"}}}]),
            java.clone(),
            json!([]),
        );
        assert_eq!(value(&p, "JAVA_TOOL_OPTIONS"), "-Dtrust=/l/files/etc/certs/trust.jks -Dplain=1");
        assert!(secret(&p, "JAVA_TOOL_OPTIONS"));

        // A -D option in the script of `sh -c`.
        let p = plan_for(json!([password]), json!(["sh", "-c"]), json!(["exec java -Dpw=$(DB_PASSWORD) -jar app.jar"]));
        assert!(secret(&p, "JAVA_TOOL_OPTIONS"));

        // A Spring argument. The -D option next to it comes from no secret.
        let p = plan_for(json!([password]), java, json!(["--spring.datasource.password=$(DB_PASSWORD)"]));
        assert!(secret(&p, "SPRING_APPLICATION_JSON") && !secret(&p, "JAVA_TOOL_OPTIONS"));
    }

    #[test]
    fn paths_from_secrets_stay_out_of_reasons_and_notes() {
        let mut workload = with_env(json!([
            {"name": "STORE", "valueFrom": {"secretKeyRef": {"name": "env", "key": "store"}}},
            {"name": "PLAIN_STORE", "value": "/etc/tls/open.jks"},
            {"name": "JAVA_OPTS", "valueFrom": {"secretKeyRef": {"name": "env", "key": "opts"}}}
        ]));
        let spec = &mut workload["spec"]["template"]["spec"];
        spec["containers"][0]["args"] = json!(["--server.ssl.key-store=$(STORE)"]);
        spec["containers"][0]["volumeMounts"] =
            json!([{"name": "config", "mountPath": "/config"}, {"name": "tls", "mountPath": "/etc/tls"}]);
        spec["volumes"] =
            json!([{"name": "config", "secret": {"secretName": "files"}}, {"name": "tls", "secret": {"secretName": "unreadable"}}]);
        let secrets = HashMap::from([
            ("env".to_string(), json!({"data": {"store": b64("/etc/tls/hidden.jks"), "opts": b64("-Dtrust=/etc/tls/hidden.jks")}})),
            ("files".to_string(), json!({"data": {"application.yml": b64("store: /etc/tls/hidden.jks\n")}})),
        ]);
        let p = plan_of(&workload, &secrets);
        assert_secrets_hidden(&p, &secrets);
        // Not even a part of it, like the path from the file in the secret.
        let shown = format!("{:?} {:?}", p.skipped, p.notes);
        assert!(!shown.contains("hidden"), "{shown}");
        for name in ["STORE", "-Dtrust", "server.ssl.key-store"] {
            assert_eq!(skipped(&p, name), Some("a file it points to is missing on this machine"), "{name}");
        }
        assert_eq!(skipped(&p, "PLAIN_STORE"), Some("file /etc/tls/open.jks is missing on this machine"));
        let note = p.notes.iter().find(|n| n.about == "/config/application.yml").unwrap();
        assert_eq!(note.text, "lines with files missing on this machine are commented out");
    }

    #[test]
    fn a_variable_ocdeck_sets_again_stays_the_one_from_the_pod() {
        // `var_paths` leaves out the variable from the secret (its file can't be read).
        // `spring_locations` sets it again.
        let mut workload = with_env(json!([]));
        let spec = &mut workload["spec"]["template"]["spec"];
        spec["containers"][0]["envFrom"] = json!([{"secretRef": {"name": "env"}}]);
        spec["containers"][0]["volumeMounts"] =
            json!([{"name": "config", "mountPath": "/config"}, {"name": "tls", "mountPath": "/etc/tls"}]);
        spec["volumes"] =
            json!([{"name": "config", "secret": {"secretName": "files"}}, {"name": "tls", "secret": {"secretName": "unreadable"}}]);
        let secrets = HashMap::from([
            ("env".to_string(), json!({"data": {"SPRING_CONFIG_ADDITIONAL_LOCATION": b64("file:/etc/tls/extra.yml")}})),
            ("files".to_string(), json!({"data": {"application.yml": b64("x: 1")}})),
        ]);
        let p = plan_of(&workload, &secrets);
        let v = var(&p, "SPRING_CONFIG_ADDITIONAL_LOCATION").unwrap();
        assert_eq!(v.value, "optional:file:/l/files/config/");
        assert_eq!(v.pod_value.as_deref(), Some("file:/etc/tls/extra.yml"));
        assert_eq!(v.origin, Origin::Secret { name: "env".into() });
        assert_secrets_hidden(&p, &secrets);
    }

    #[test]
    fn adapted_values_show_the_value_in_the_pod() {
        let p = run(&fixture(), &BTreeMap::from([(8080, 18080)]));
        let changed: Vec<&Var> = p.vars.iter().filter(|v| v.changed).collect();
        assert!(!changed.is_empty());
        for v in &changed {
            // Newly added variables (like SERVER_PORT) have no value in the pod.
            if let Some(before) = &v.pod_value {
                assert_ne!(before, &v.value, "{}", v.name);
            }
        }
        assert!(p.vars.iter().filter(|v| !v.changed).all(|v| v.pod_value.is_none()));
        assert_eq!(serde_json::to_value(var(&p, "CFG_NAME").unwrap()).unwrap().get("pod_value"), None);
        // What ocdeck creates itself is new, no matter in which step.
        for name in ["SERVER_PORT", "SPRING_CONFIG_ADDITIONAL_LOCATION", "SPRING_APPLICATION_JSON"] {
            let v = var(&p, name).unwrap();
            assert!(v.changed && v.pod_value.is_none(), "{v:?}");
        }
    }

    #[test]
    fn values_like_in_the_pod_are_not_adapted() {
        // Written differently with the same content. Spaces and order in the JSON don't count.
        let p = plan_of(&with_env(json!([{"name": "SPRING_APPLICATION_JSON", "value": "{ \"b\": \"2\", \"a\": 1 }"}])), &HashMap::new());
        let json = var(&p, "SPRING_APPLICATION_JSON").unwrap();
        assert_eq!(json.value, "{ \"b\": \"2\", \"a\": 1 }");
        assert!(!json.changed && json.pod_value.is_none(), "{json:?}");
    }

    #[test]
    fn what_the_env_file_cannot_carry_is_listed_as_skipped() {
        let env = json!([
            {"name": "WITH SPACES", "value": "1"},
            {"name": "LINES", "value": "a\nb"},
            {"name": "GOOD", "value": "1"}
        ]);
        let p = plan_of(&with_env(env), &HashMap::new());
        assert_eq!(p.vars.iter().map(|v| v.name.as_str()).collect::<Vec<_>>(), vec!["GOOD"]);
        assert_eq!(skipped(&p, "WITH SPACES"), Some("the name doesn't fit into the env file"));
        assert_eq!(skipped(&p, "LINES"), Some("spans several lines, doesn't fit into the env file"));
    }

    #[test]
    fn ports_of_the_app_follow_the_local_mapping() {
        let p = run(&fixture(), &BTreeMap::from([(8080, 18380), (8081, 18381)]));
        assert_eq!(value(&p, "SERVER_PORT"), "18380");
        assert_eq!(value(&p, "MANAGEMENT_SERVER_PORT"), "18381");
        let same = run(&fixture(), &BTreeMap::from([(8080, 8080)]));
        assert!(var(&same, "SERVER_PORT").is_none());
    }
}
