//! Einen Dienst auf dem eigenen Rechner starten, mit derselben Konfiguration wie im Cluster.
//!
//! ocdeck liest dafür den Container des Deployments: `env` und `envFrom` samt den Werten aus
//! ConfigMaps und Secrets, Angaben aus dem Pod (`fieldRef`, `resourceFieldRef`), die `-D`-Optionen
//! aus `JAVA_TOOL_OPTIONS` & Co. und Spring-Argumente wie `--spring.profiles.active=dev`.
//! Dateien, die ConfigMaps und Secrets in den Pod legen, schreibt es in einen eigenen Ordner.
//!
//! Was im Cluster auf andere Dienste zeigt (`http://payment-api:8080`, `redis.ns.svc:6379` …),
//! schreibt ocdeck auf `localhost` mit einem Forward um. Pfade zu den eingebundenen Dateien zeigen
//! danach auf die Kopien. Das Ergebnis landet in einer Env-Datei, die IntelliJ beim Start liest.
//!
//! Die Werte aus dem Cluster holt `localrun::setup::compute`; hier wird daraus der Plan (`plan`).
//! Wo er auf dem Rechner landet, sagt `RunPaths`.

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
pub use pod::sources;

/// Variablen, die auf dem Rechner etwas anderes bedeuten als im Pod; ocdeck übernimmt sie nicht.
/// Die Variablen der JVM behandelt `jvm_options`.
const MACHINE_VARS: &[&str] = &["PATH", "HOME", "HOSTNAME", "USER", "SHELL", "TMPDIR", "JAVA_HOME", "LD_PRELOAD", "LD_LIBRARY_PATH"];
/// Der Standardport von Spring Boot: Liegt er lokal woanders und nennt ihn keine Variable, legt
/// ocdeck `SERVER_PORT` an.
const SPRING_BOOT_PORT: u16 = 8080;

/// Eine Umgebungsvariable für den lokalen Start.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Var {
    pub name: String,
    pub value: String,
    pub origin: Origin,
    pub secret: bool,
    /// ocdeck hat den Wert für den Rechner angepasst (Adressen, Pfade, Ports, Optionen) oder die
    /// Variable selbst angelegt; dann fehlt `pod_value`.
    pub changed: bool,
    /// Der Wert im Pod, wenn ocdeck ihn angepasst hat.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pod_value: Option<String>,
}

impl Var {
    /// Eine Variable, wie ein Schritt sie anlegt; `changed` und `pod_value` setzt erst `Draft::finish`.
    fn new(name: impl Into<String>, value: impl Into<String>, origin: Origin) -> Self {
        let secret = matches!(origin, Origin::Secret { .. });
        Var { name: name.into(), value: value.into(), origin, secret, changed: false, pod_value: None }
    }
}

/// Woher eine Variable kommt.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Origin {
    /// `env` des Containers im Workload.
    Workload,
    ConfigMap { name: String },
    Secret { name: String },
    /// Angaben zum Pod: `fieldRef` oder `resourceFieldRef`.
    Pod,
    /// ocdeck legt die Variable an; `why` sagt wofür, zum Anzeigen.
    Ocdeck { why: &'static str },
}

/// Eine Datei, die im Pod aus einer ConfigMap oder einem Secret kommt.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct LocalFile {
    /// Pfad im Pod, z. B. `/config/application.yml`.
    pub pod_path: String,
    pub secret: bool,
    #[serde(skip)]
    pub content: Vec<u8>,
}

/// Ein Dienst im Cluster, den die App anspricht, und der lokale Port seines Forwards.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Link {
    pub namespace: String,
    pub service: String,
    pub port: u16,
    pub local_port: u16,
    /// Ein einzelner Pod statt des Services, etwa ein Broker von Kafka; `service` ist dann der
    /// Headless-Service, über den der Pod seinen Namen hat.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pod: Option<String>,
}

impl Link {
    /// Das Ziel für `oc port-forward`.
    pub fn target(&self) -> String {
        Link::target_of(&self.service, self.pod.as_deref())
    }

    /// Das Ziel für `oc port-forward` zu `service` oder, mit `pod`, zu einem einzelnen Pod dahinter.
    fn target_of(service: &str, pod: Option<&str>) -> String {
        match pod {
            Some(pod) => format!("pod/{pod}"),
            None => format!("service/{service}"),
        }
    }
}

/// Ein Name aus dem Cluster, den die lokale App behält (Kafka): Ihre JVM löst ihn über den Agenten
/// von ocdeck auf eine Adresse auf dem Rechner auf; dort nimmt ocdeck an `port` an und reicht die
/// Verbindung an den Forward von `link` weiter (siehe `hosts.rs`).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct HostRoute {
    pub host: String,
    pub port: u16,
    pub link: Link,
}

/// Eine Variable, eine `-D`-Option oder eine Spring-Property aus dem Pod, die ocdeck nicht übernimmt.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Skipped {
    pub name: String,
    pub reason: String,
}

/// Ein Hinweis. `about` nennt, worum es geht: eine Variable, eine Datei im Pod oder eine Quelle
/// wie `ConfigMap app-env`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Note {
    pub about: String,
    pub text: String,
}

/// Was ocdeck aus dem Cluster braucht, um den lokalen Start zu berechnen.
pub struct Inputs<'a> {
    pub namespace: &'a str,
    pub workload: &'a Value,
    /// Der Container, wie er ohne Umleitung aussieht (Befehl und Argumente der App).
    pub container: &'a Value,
    /// Gefundene ConfigMaps und Secrets nach Name (JSON von `oc get`).
    pub configmaps: &'a HashMap<String, Value>,
    pub secrets: &'a HashMap<String, Value>,
    /// Bekannte Services als (Namespace, Name).
    pub services: &'a HashMap<(String, String), Value>,
    /// Pods hinter einem Service (Namespace, Name), für die Broker von Kafka.
    pub pods: &'a HashMap<(String, String), Vec<Value>>,
}

/// Der lokale Start, wie `plan` ihn ausrechnet.
#[derive(Debug)]
pub struct Plan {
    /// Nach Namen geordnet.
    pub vars: Vec<Var>,
    pub files: Vec<LocalFile>,
    /// Die Forwards, je mit den Variablen, deren Adressen über sie gehen.
    pub links: BTreeMap<Link, BTreeSet<String>>,
    /// Namen aus dem Cluster, die die App behält (Kafka), mit ihrem Ziel.
    pub hosts: Vec<HostRoute>,
    /// Was ocdeck aus dem Pod nicht übernimmt, mit dem Grund.
    pub skipped: Vec<Skipped>,
    /// Hinweise zu einer Variablen, einer Datei oder einer Quelle.
    pub notes: Vec<Note>,
    pub missing: Missing,
}

/// Was ocdeck für den Plan noch aus dem Cluster holen kann, um dann neu zu rechnen.
#[derive(Debug, Default)]
pub struct Missing {
    /// Services in anderen Namespaces, auf die etwas zeigt und die `Inputs::services` fehlen.
    pub services: BTreeSet<(String, String)>,
    /// Services von Kafka, deren Pods `Inputs::pods` fehlen.
    pub pods: BTreeSet<(String, String)>,
}

/// Was ocdeck zum Plan meldet.
#[derive(Default)]
struct Report {
    skipped: Vec<Skipped>,
    notes: Vec<Note>,
}

impl Report {
    fn skip(&mut self, name: impl Into<String>, reason: impl Into<String>) {
        self.skipped.push(Skipped { name: name.into(), reason: reason.into() });
    }

    fn note(&mut self, about: impl Into<String>, text: impl Into<String>) {
        self.notes.push(Note { about: about.into(), text: text.into() });
    }
}

/// Der Plan im Entstehen. Die Schritte von `plan` sind Methoden darauf, jeweils im Modul ihres
/// Themas (`jvm`, `paths`, `addresses`).
struct Draft<'a> {
    inputs: &'a Inputs<'a>,
    /// Die Werte wie im Pod: für `$(NAME)` in Befehl und Argumenten und um Angepasstes daneben zu zeigen.
    in_pod: HashMap<String, String>,
    vars: BTreeMap<String, Var>,
    files: Vec<LocalFile>,
    copies: Copies,
    forwards: Forwards<'a>,
    report: Report,
}

/// Rechnet den lokalen Start aus, dessen Dateien unter `run_paths` liegen. `ports` legt Ports der App
/// auf andere lokale Ports, `local_port` liefert den lokalen Port eines Forwards (Namespace, Ziel wie
/// `Link::target`, Port).
pub fn plan(inputs: &Inputs, run_paths: &RunPaths, ports: &BTreeMap<u16, u16>, local_port: &mut dyn FnMut(&str, &str, u16) -> u16) -> Plan {
    let mut d = Draft::read(inputs, &disk::slash_path(&run_paths.files()), local_port);
    // Vor `var_paths`: Was nur im Pod gilt (`PATH`, `HOME` …), ist kein Pfad der App. Optionen der
    // JVM und Spring-Properties schreiben ihre Pfade einzeln um, damit ein fehlender Pfad nur seine
    // Option kostet und nicht die ganze Variable.
    d.drop_machine_vars();
    let words = d.option_words();
    d.jvm_options(&words);
    d.spring_json(&words);
    d.var_paths();
    d.addresses();
    d.file_paths();
    // Erst wenn alle Pfade umgeschrieben sind, steht fest, auf welche Mounts nichts verweist.
    d.spring_locations();
    // Nach den Adressen: Ein Port, der schon auf einen Forward zeigt, ist keiner der App.
    d.app_ports(ports);
    d.drop_unwritable();
    // Zuletzt: Fiele `JAVA_TOOL_OPTIONS` danach noch weg, ginge der Agent mit.
    d.kafka_agent(run_paths);
    d.finish()
}

impl<'a> Draft<'a> {
    /// Der Container wie im Pod: seine Variablen und die Dateien aus seinen Volumes, deren Kopien
    /// unter `files_dir` liegen.
    fn read(inputs: &'a Inputs<'a>, files_dir: &str, local_port: &'a mut dyn FnMut(&str, &str, u16) -> u16) -> Self {
        let mut report = Report::default();
        let vars = pod::env_vars(inputs, &mut report);
        let in_pod = vars.values().map(|v| (v.name.clone(), v.value.clone())).collect();
        let (files, mounts) = pod::mounted_files(inputs, &mut report);
        let copies = Copies::new(files_dir, mounts, &files);
        let forwards = Forwards::new(inputs, local_port);
        Draft { inputs, in_pod, vars, files, copies, forwards, report }
    }

    /// Setzt eine Variable; gibt es sie noch nicht, legt ocdeck sie an, `why` sagt wofür.
    fn set(&mut self, name: &str, value: String, why: &'static str) {
        match self.vars.get_mut(name) {
            Some(v) => v.value = value,
            None => {
                self.vars.insert(name.to_string(), Var::new(name, value, Origin::Ocdeck { why }));
            }
        }
    }

    fn drop_machine_vars(&mut self) {
        for name in MACHINE_VARS {
            if self.vars.remove(*name).is_some() {
                self.report.skip(*name, "gilt nur im Pod");
            }
        }
    }

    /// Ports der App, die lokal anders liegen.
    fn app_ports(&mut self, ports: &BTreeMap<u16, u16>) {
        for (&pod, &here) in ports.iter().filter(|(p, l)| p != l) {
            let mut hit = false;
            for v in self.vars.values_mut().filter(|v| v.name.ends_with("PORT") && v.value.trim() == pod.to_string()) {
                v.value = here.to_string();
                hit = true;
            }
            if !hit && pod == SPRING_BOOT_PORT && !self.vars.contains_key("SERVER_PORT") {
                self.set("SERVER_PORT", here.to_string(), "Port auf dem Rechner");
            }
        }
    }

    /// Was nicht in die Env-Datei passt, fällt weg (siehe `intellij::env_problem`).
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

    /// Der fertige Plan. Nur hier entscheidet sich, was als angepasst gilt: Was es im Pod nicht gab,
    /// hat ocdeck angelegt („neu“); sonst ist angepasst, was am Ende anders dasteht als im Pod.
    fn finish(self) -> Plan {
        let Draft { in_pod, vars, files, mut forwards, report, .. } = self;
        // Was nach dem Umschreiben noch wegfiel, nutzt keinen Forward.
        for users in forwards.links.values_mut() {
            users.retain(|name| vars.contains_key(name));
        }
        let vars = vars
            .into_values()
            .map(|mut v| {
                v.pod_value = in_pod.get(&v.name).filter(|before| **before != v.value).cloned();
                v.changed = v.pod_value.is_some() || !in_pod.contains_key(&v.name);
                v
            })
            .collect();
        Plan { vars, files, links: forwards.links, hosts: forwards.hosts, skipped: report.skipped, notes: report.notes, missing: forwards.missing }
    }
}

/// Die Tests von `plan` und was die Tests der Schritte mit ihnen teilen.
#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use base64::Engine;
    use serde_json::json;

    use super::*;

    pub(super) fn b64(s: &str) -> String {
        base64::engine::general_purpose::STANDARD.encode(s)
    }

    /// Ein Workload mit allem, was `plan` kennt.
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
                            {"name": "GREETING", "value": "Hallo $(CFG_NAME), $$(PROFILE) bleibt"},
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
            ("checkout-config".to_string(), json!({"data": {"NAME": "Kasse", "LEVEL": "debug"}})),
            (
                "checkout-files".to_string(),
                json!({"data": {
                    "application.yml": "shipping:\n  url: http://shipping-api:80\nstore: /etc/certs/truststore.jks\n",
                    "extra.properties": "x=1\n"
                }}),
            ),
        ]);
        let secrets = HashMap::from([
            ("checkout-secrets".to_string(), json!({"data": {"API_KEY": b64("geheim"), "BLOB": "/w=="}})),
            ("db".to_string(), json!({"data": {"password": b64("pw#1\"x")}})),
            ("certs".to_string(), json!({"data": {"trust": b64("TRUST"), "other": b64("nicht eingebunden")}})),
        ]);
        let services = HashMap::from([
            (("orders-dev".to_string(), "shipping-api".to_string()), service(&[80])),
            (("payments".to_string(), "ledger".to_string()), service(&[8080])),
            (("orders-dev".to_string(), "redis".to_string()), service(&[6379])),
        ]);
        Fixture { workload, configmaps, secrets, services }
    }

    /// Der Plan für `fixture()`; die Kopien liegen unter `FILES`.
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

    /// Wo `run` die Kopien ablegt.
    pub(super) const FILES: &str = "/home/me/ocdeck/local/checkout-api/files";

    /// Der Plan für einen Workload mit einem Container im Namespace `shop` und `secrets`; jeder
    /// Forward bekommt Port 1, die Dateien liegen unter `/l`.
    pub(super) fn plan_of(workload: &Value, secrets: &HashMap<String, Value>) -> Plan {
        let (configmaps, services) = (HashMap::new(), HashMap::new());
        let container = &workload["spec"]["template"]["spec"]["containers"][0];
        let inputs = Inputs { namespace: "shop", workload, container, configmaps: &configmaps, secrets, services: &services, pods: &HashMap::new() };
        plan(&inputs, &at_l(), &BTreeMap::new(), &mut |_: &str, _: &str, _: u16| 1)
    }

    /// Ein lokaler Start im Ordner `/l`.
    pub(super) fn at_l() -> RunPaths {
        RunPaths { env_file: PathBuf::from("/l.env"), dir: PathBuf::from("/l") }
    }

    /// Ein Workload mit einem Container und diesen Variablen.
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
        var(p, name).map(|v| v.value.as_str()).unwrap_or("<fehlt>")
    }

    pub(super) fn skipped<'a>(p: &'a Plan, name: &str) -> Option<&'a str> {
        p.skipped.iter().find(|s| s.name == name).map(|s| s.reason.as_str())
    }

    #[test]
    fn values_come_from_configmaps_secrets_and_the_pod() {
        let p = run(&fixture(), &BTreeMap::new());
        assert_eq!(value(&p, "CFG_NAME"), "Kasse");
        assert_eq!(value(&p, "API_KEY"), "geheim");
        assert!(var(&p, "API_KEY").unwrap().secret);
        assert_eq!(value(&p, "DB_PASSWORD"), "pw#1\"x");
        assert_eq!(var(&p, "DB_PASSWORD").unwrap().origin, Origin::Secret { name: "db".into() });
        assert_eq!(var(&p, "TEAM").unwrap().origin, Origin::Pod);
        assert_eq!(value(&p, "LEVEL"), "debug");
        assert_eq!(value(&p, "GREETING"), "Hallo Kasse, $(PROFILE) bleibt");
        assert_eq!(value(&p, "POD_NAMESPACE"), "orders-dev");
        assert_eq!(value(&p, "POD_IP"), "127.0.0.1");
        assert_eq!(value(&p, "TEAM"), "orders");
        assert_eq!(value(&p, "MEMORY_MB"), "512");
        assert_eq!(value(&p, "CPUS"), "2");
        assert!(var(&p, "PATH").is_none());
        assert!(var(&p, "BLOB").is_none());
        assert!(skipped(&p, "BLOB").is_some_and(|r| r.contains("binär")), "{:?}", p.skipped);
        assert_eq!(skipped(&p, "PATH"), Some("gilt nur im Pod"));
        assert!(!p.notes.iter().any(|n| n.about.contains("missing-optional") || n.text.contains("missing-optional")));
        assert!(!p.skipped.iter().any(|s| s.reason.contains("missing-optional")));
        let names: Vec<&str> = p.vars.iter().map(|v| v.name.as_str()).collect();
        assert!(names.is_sorted(), "{names:?}");
    }

    #[test]
    fn adapted_values_show_the_value_in_the_pod() {
        let p = run(&fixture(), &BTreeMap::from([(8080, 18080)]));
        let changed: Vec<&Var> = p.vars.iter().filter(|v| v.changed).collect();
        assert!(!changed.is_empty());
        for v in &changed {
            // Neu hinzugekommene Variablen (etwa SERVER_PORT) haben keinen Wert im Pod.
            if let Some(before) = &v.pod_value {
                assert_ne!(before, &v.value, "{}", v.name);
            }
        }
        assert!(p.vars.iter().filter(|v| !v.changed).all(|v| v.pod_value.is_none()));
        assert_eq!(serde_json::to_value(var(&p, "CFG_NAME").unwrap()).unwrap().get("pod_value"), None);
        // Was ocdeck selbst anlegt, ist neu, gleich in welchem Schritt.
        for name in ["SERVER_PORT", "SPRING_CONFIG_ADDITIONAL_LOCATION", "SPRING_APPLICATION_JSON"] {
            let v = var(&p, name).unwrap();
            assert!(v.changed && v.pod_value.is_none(), "{v:?}");
        }
    }

    #[test]
    fn values_like_in_the_pod_are_not_adapted() {
        // Anders geschrieben, gleicher Inhalt: Leerzeichen und Reihenfolge im JSON zählen nicht.
        let p = plan_of(&with_env(json!([{"name": "SPRING_APPLICATION_JSON", "value": "{ \"b\": \"2\", \"a\": 1 }"}])), &HashMap::new());
        let json = var(&p, "SPRING_APPLICATION_JSON").unwrap();
        assert_eq!(json.value, "{ \"b\": \"2\", \"a\": 1 }");
        assert!(!json.changed && json.pod_value.is_none(), "{json:?}");
    }

    #[test]
    fn what_the_env_file_cannot_carry_is_listed_as_skipped() {
        let env = json!([
            {"name": "MIT LEERZEICHEN", "value": "1"},
            {"name": "ZEILEN", "value": "a\nb"},
            {"name": "GUT", "value": "1"}
        ]);
        let p = plan_of(&with_env(env), &HashMap::new());
        assert_eq!(p.vars.iter().map(|v| v.name.as_str()).collect::<Vec<_>>(), vec!["GUT"]);
        assert_eq!(skipped(&p, "MIT LEERZEICHEN"), Some("der Name passt nicht in die Env-Datei"));
        assert_eq!(skipped(&p, "ZEILEN"), Some("mehrzeilig, passt nicht in die Env-Datei"));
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
