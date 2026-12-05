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
//! Die Werte aus dem Cluster holt `localrun::compute`; hier wird daraus der Plan (`plan`), und
//! `env_file`/`write_files` bringen ihn auf die Platte.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs, io,
    path::{Path, PathBuf},
};

use base64::Engine;
use serde::Serialize;
use serde_json::{Map, Value};

use crate::{
    cluster::{list, text},
    disk,
};

/// Variablen, die auf dem Rechner etwas anderes bedeuten als im Pod; ocdeck übernimmt sie nicht.
const MACHINE_VARS: &[&str] = &[
    "PATH",
    "HOME",
    "HOSTNAME",
    "USER",
    "SHELL",
    "TMPDIR",
    "JAVA_HOME",
    "LD_PRELOAD",
    "LD_LIBRARY_PATH",
    "JAVA_TOOL_OPTIONS",
    "JDK_JAVA_OPTIONS",
    "_JAVA_OPTIONS",
];
/// Aus diesen Variablen nimmt ocdeck die `-D`-Optionen.
const OPTION_VARS: &[&str] = &["JAVA_TOOL_OPTIONS", "JDK_JAVA_OPTIONS", "_JAVA_OPTIONS", "JAVA_OPTS", "JAVA_OPTIONS", "JAVA_OPTS_APPEND"];
/// Optionen der JVM, die mit `--` beginnen. Sie sind keine Spring-Properties.
const JVM_LONG: &[&str] = &[
    "--add-opens",
    "--add-exports",
    "--add-reads",
    "--add-modules",
    "--module-path",
    "--class-path",
    "--patch-module",
    "--illegal-access",
    "--enable-native-access",
    "--limit-modules",
    "--upgrade-module-path",
    "--source",
];
/// System-Properties, die nur im Pod stimmen; auf dem Rechner würden sie etwa relative Pfade verbiegen.
const POD_ONLY_PROPS: &[&str] = &["user.dir", "user.home", "java.io.tmpdir"];
/// Endungen von Dateien, in denen ocdeck Adressen und Pfade umschreibt.
const TEXT_FILES: &[&str] = &["properties", "yml", "yaml", "json", "xml", "conf", "cfg", "ini", "env", "txt", "toml"];
/// Größere Dateien schreibt ocdeck nicht um.
const MAX_REWRITE: usize = 1 << 20;
/// Endungen von Variablen, die einen Host nennen; der Port dazu steht in `<PREFIX>_PORT` (siehe `host_var`).
const HOST_SUFFIXES: &[&str] = &["_HOST", "_HOSTNAME", "_SERVER", "_ADDR", "_ADDRESS"];

/// Eine Umgebungsvariable für den lokalen Start.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Var {
    pub name: String,
    pub value: String,
    /// Woher der Wert kommt, z. B. `Secret db/password`.
    pub source: String,
    pub secret: bool,
    /// ocdeck hat den Wert für den Rechner angepasst (Adressen, Pfade, Ports, Optionen) oder die
    /// Variable selbst angelegt; dann fehlt `pod_value`.
    pub changed: bool,
    /// Der Wert im Pod, wenn ocdeck ihn angepasst hat.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pod_value: Option<String>,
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
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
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
        match &self.pod {
            Some(pod) => format!("pod/{pod}"),
            None => format!("service/{}", self.service),
        }
    }
}

/// Ein Name aus dem Cluster, den die lokale App behält (Kafka): Ihre JVM löst ihn über den Agenten
/// von ocdeck auf eine Adresse auf dem Rechner auf; dort nimmt ocdeck an `port` an und reicht die
/// Verbindung an den Forward von `link` weiter (siehe `hosts.rs`).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct HostRoute {
    pub host: String,
    pub port: u16,
    pub link: Link,
}

/// Eine Adresse von Kafka in der Konfiguration: Service, Port und der Name, wie er dasteht.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct KafkaUse {
    namespace: String,
    service: String,
    port: u16,
    host: String,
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

fn skip(list: &mut Vec<Skipped>, name: impl Into<String>, reason: impl Into<String>) {
    list.push(Skipped { name: name.into(), reason: reason.into() });
}

fn note(list: &mut Vec<Note>, about: impl Into<String>, text: impl Into<String>) {
    list.push(Note { about: about.into(), text: text.into() });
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
    /// Pods hinter einem Service (Namespace, Name), für die Broker von Kafka (siehe `Plan::wants_pods`).
    pub pods: &'a HashMap<(String, String), Vec<Value>>,
}

#[derive(Debug, Default, PartialEq)]
pub struct Plan {
    pub vars: Vec<Var>,
    pub files: Vec<LocalFile>,
    pub links: Vec<Link>,
    /// Was ocdeck aus dem Pod nicht übernimmt, mit dem Grund.
    pub skipped: Vec<Skipped>,
    /// Hinweise zu einer Variablen, einer Datei oder einer Quelle.
    pub notes: Vec<Note>,
    /// Services in anderen Namespaces, auf die etwas zeigt und die `services` noch fehlen.
    pub unknown_services: BTreeSet<(String, String)>,
    /// Namen aus dem Cluster, die die App behält (Kafka), mit ihrem Ziel.
    pub hosts: Vec<HostRoute>,
    /// Services von Kafka, deren Pods `pods` noch fehlen.
    pub wants_pods: BTreeSet<(String, String)>,
}

/// Die ConfigMaps und Secrets, die der Container braucht.
pub fn sources(workload: &Value, container: &Value) -> (BTreeSet<String>, BTreeSet<String>) {
    let mut configmaps = BTreeSet::new();
    let mut secrets = BTreeSet::new();
    for e in list(container, "/env") {
        if let Some(n) = text(e, "/valueFrom/configMapKeyRef/name") {
            configmaps.insert(n);
        }
        if let Some(n) = text(e, "/valueFrom/secretKeyRef/name") {
            secrets.insert(n);
        }
    }
    for e in list(container, "/envFrom") {
        if let Some(n) = text(e, "/configMapRef/name") {
            configmaps.insert(n);
        }
        if let Some(n) = text(e, "/secretRef/name") {
            secrets.insert(n);
        }
    }
    for (_, volume) in mounted_volumes(workload, container) {
        if let Some(n) = text(volume, "/configMap/name") {
            configmaps.insert(n);
        }
        if let Some(n) = text(volume, "/secret/secretName") {
            secrets.insert(n);
        }
        for s in list(volume, "/projected/sources") {
            if let Some(n) = text(s, "/configMap/name") {
                configmaps.insert(n);
            }
            if let Some(n) = text(s, "/secret/name") {
                secrets.insert(n);
            }
        }
    }
    (configmaps, secrets)
}

/// Die eingebundenen Volumes des Containers als (Mount, Volume).
fn mounted_volumes<'a>(workload: &'a Value, container: &'a Value) -> Vec<(&'a Value, &'a Value)> {
    let volumes: Vec<&Value> = list(workload, "/spec/template/spec/volumes").collect();
    list(container, "/volumeMounts")
        .filter_map(|m| {
            let name = text(m, "/name")?;
            let volume = volumes.iter().find(|v| text(v, "/name").as_deref() == Some(name.as_str()))?;
            Some((m, *volume))
        })
        .collect()
}

/// Rechnet den lokalen Start aus. `files_dir` ist der Ordner für die Dateien aus dem Pod, `ports`
/// legt Ports der App auf andere lokale Ports, `local_port` liefert den lokalen Port des Forwards
/// zu einem Service (Namespace, Name, Port).
pub fn plan(
    inputs: &Inputs,
    files_dir: &str,
    ports: &BTreeMap<u16, u16>,
    local_port: &mut dyn FnMut(&str, &str, u16) -> u16,
) -> Plan {
    let mut plan = Plan::default();
    let mut vars = env_vars(inputs, &mut plan.skipped, &mut plan.notes);
    // Die Werte wie im Pod: für `$(NAME)` in Befehl und Argumenten und um Angepasstes daneben zu zeigen.
    let in_pod: HashMap<String, String> = vars.iter().map(|v| (v.name.clone(), v.value.clone())).collect();

    // Dateien aus ConfigMaps und Secrets, zuerst: Ein Pfad wird nur umgeschrieben, wenn es die Datei
    // auf dem Rechner auch gibt.
    let (files, mounts) = mounted_files(inputs, &mut plan.notes);
    plan.files = files;
    let files_dir = files_dir.trim_end_matches('/');
    let local_of = |pod: &str| format!("{files_dir}{pod}");
    let copied: Vec<String> = plan.files.iter().map(|f| f.pod_path.clone()).collect();
    let available = |path: &str| {
        let path = path.trim_end_matches('/');
        copied.iter().any(|f| f == path || f.strip_prefix(path).is_some_and(|rest| rest.starts_with('/')))
    };
    let paths = Paths { mounts: &mounts, local_of: &local_of, available: &available };
    let mut referenced: BTreeSet<String> = BTreeSet::new();

    let words = option_words(inputs, &vars, &in_pod);
    jvm_options(&words, &mut vars, &paths, &mut referenced, &mut plan.skipped);
    // Variablen, deren Pfade hier schon umgeschrieben sind.
    let mut done = vec!["JAVA_TOOL_OPTIONS"];
    if spring_json(&words, &mut vars, &paths, &mut referenced, &mut plan.skipped) {
        done.push("SPRING_APPLICATION_JSON");
    }
    var_paths(&mut vars, &done, &paths, &mut referenced, &mut plan.skipped);
    service_addresses(inputs, &mut vars, &mut plan, local_port);
    file_paths(&mut plan.files, &paths, &mut referenced, &mut plan.notes);
    spring_locations(&paths, &referenced, &plan.files, &mut vars, &mut plan.notes);
    app_ports(ports, &mut vars);

    vars.retain(|v| match env_file_problem(v) {
        Some(reason) => {
            skip(&mut plan.skipped, v.name.clone(), reason);
            false
        }
        None => true,
    });
    if !plan.hosts.is_empty() {
        kafka_agent(files_dir, &mut vars);
    }

    // Was es im Pod nicht gab, hat ocdeck angelegt („neu“); sonst ist angepasst, was am Ende anders
    // dasteht als im Pod.
    for v in vars.iter_mut() {
        v.pod_value = in_pod.get(&v.name).filter(|before| **before != v.value).cloned();
        v.changed = v.pod_value.is_some() || !in_pod.contains_key(&v.name);
    }
    vars.sort_by(|a, b| a.name.cmp(&b.name));
    plan.vars = vars;
    plan
}

/// Optionen der JVM und Spring-Argumente aus Variablen, Befehl und Argumenten, Wort für Wort.
fn option_words(inputs: &Inputs, vars: &[Var], in_pod: &HashMap<String, String>) -> Vec<String> {
    let mut words: Vec<String> = Vec::new();
    for name in OPTION_VARS {
        if let Some(v) = vars.iter().find(|v| v.name == *name) {
            words.extend(split_words(&v.value));
        }
    }
    for part in list(inputs.container, "/command").chain(list(inputs.container, "/args")) {
        if let Some(s) = part.as_str() {
            let s = expand(s, in_pod);
            // `sh -c "java … --a=b"`: Ein Argument mit Leerzeichen ist ein Skript.
            if s.contains(char::is_whitespace) {
                words.extend(split_words(&s));
            } else {
                words.push(s);
            }
        }
    }
    words
}

/// Optionen der JVM aus dem Pod: Ihre `-D`-Optionen landen in `JAVA_TOOL_OPTIONS`, mit den Pfaden
/// auf dem Rechner. Die Variablen, aus denen sie kamen, und alles andere, was nur im Pod gilt,
/// fallen weg.
fn jvm_options(words: &[String], vars: &mut Vec<Var>, paths: &Paths, referenced: &mut BTreeSet<String>, skipped: &mut Vec<Skipped>) {
    let is_system = |w: &String| w.starts_with("-D") && w.len() > 2;
    let mut options_from: Vec<(String, bool)> = Vec::new();
    for name in MACHINE_VARS {
        if let Some(pos) = vars.iter().position(|v| v.name == *name) {
            let v = vars.remove(pos);
            if OPTION_VARS.contains(name) {
                options_from.push((v.name, split_words(&v.value).iter().any(is_system)));
            } else {
                skip(skipped, v.name, "gilt nur im Pod");
            }
        }
    }
    let mut quoted: Vec<String> = Vec::new();
    for w in words.iter().filter(|w| is_system(w)) {
        let key = w[2..].split('=').next().unwrap_or_default();
        if POD_ONLY_PROPS.contains(&key) {
            skip(skipped, format!("-D{key}"), "gilt nur im Pod");
            continue;
        }
        let (w, missing) = paths.rewrite(w, referenced);
        if let Some(path) = missing.first() {
            skip(skipped, format!("-D{key}"), missing_file(path));
            continue;
        }
        match quote_word(&w) {
            Some(q) => quoted.push(q),
            None => skip(skipped, format!("-D{key}"), "einfache und doppelte Anführungszeichen zugleich"),
        }
    }
    if !quoted.is_empty() {
        let value = quoted.join(" ");
        vars.push(Var { name: "JAVA_TOOL_OPTIONS".into(), value, source: "-D-Optionen aus dem Pod".into(), ..Default::default() });
    }
    // JAVA_TOOL_OPTIONS selbst zeigt den Wert im Pod daneben; die anderen sagen, wo ihr Rest bleibt.
    for (name, with_d) in options_from {
        if name == "JAVA_TOOL_OPTIONS" && !quoted.is_empty() {
            continue;
        }
        let reason = if with_d && !quoted.is_empty() { "die -D-Optionen stehen in JAVA_TOOL_OPTIONS, der Rest gilt nur im Pod" } else { "JVM-Optionen gelten nur im Pod" };
        skip(skipped, name, reason);
    }
}

/// Spring-Properties aus `SPRING_APPLICATION_JSON` und den Argumenten, Wert für Wert mit den
/// Pfaden auf dem Rechner. Liefert, ob die Variable damit fertig ist.
fn spring_json(words: &[String], vars: &mut Vec<Var>, paths: &Paths, referenced: &mut BTreeSet<String>, skipped: &mut Vec<Skipped>) -> bool {
    let spring: Vec<(String, String)> = words.iter().filter_map(|w| spring_arg(w)).collect();
    let existing = vars.iter().find(|v| v.name == "SPRING_APPLICATION_JSON").map(|v| v.value.clone());
    let parsed = existing.as_deref().map(serde_json::from_str::<Map<String, Value>>);
    if spring.is_empty() && !matches!(parsed, Some(Ok(_))) {
        return false;
    }
    let mut json = Map::new();
    let entries = match parsed {
        Some(Ok(map)) => map.into_iter().collect::<Vec<_>>(),
        _ => Vec::new(),
    };
    let args = spring.into_iter().map(|(k, v)| (k, Value::String(v)));
    for (k, v) in entries.into_iter().chain(args) {
        match v {
            Value::String(text) => {
                let (text, missing) = paths.rewrite(&text, referenced);
                match missing.first() {
                    Some(path) => {
                        json.remove(&k);
                        skip(skipped, k, missing_file(path));
                    }
                    None => {
                        json.insert(k, Value::String(text));
                    }
                }
            }
            other => {
                json.insert(k, other);
            }
        }
    }
    // Nur neu schreiben, wenn sich der Inhalt ändert: Leerzeichen oder die Reihenfolge der Schlüssel
    // im Pod sind keine Anpassung.
    let json = Value::Object(json);
    let same = existing.as_deref().and_then(|e| serde_json::from_str::<Value>(e).ok()).is_some_and(|e| e == json);
    if !same {
        set_var(vars, "SPRING_APPLICATION_JSON", json.to_string(), "Programm-Argumente des Pods");
    }
    true
}

/// Pfade in den Variablen außer `done`. Zeigt eine auf eine Datei, die ocdeck nicht hat (etwa aus
/// einem Secret, das der Nutzer nicht lesen darf), fällt sie weg: Dann gilt die Konfiguration der App.
fn var_paths(vars: &mut Vec<Var>, done: &[&str], paths: &Paths, referenced: &mut BTreeSet<String>, skipped: &mut Vec<Skipped>) {
    let mut dropped: Vec<String> = Vec::new();
    for v in vars.iter_mut().filter(|v| !done.contains(&v.name.as_str())) {
        let (out, missing) = paths.rewrite(&v.value, referenced);
        if let Some(path) = missing.first() {
            skip(skipped, v.name.clone(), missing_file(path));
            dropped.push(v.name.clone());
        } else {
            v.value = out;
        }
    }
    vars.retain(|v| !dropped.contains(&v.name));
}

/// Adressen anderer Dienste in Variablen und Dateien: auf localhost mit Forward. Kafka behält
/// seine Namen und bekommt dafür Routen (siehe `kafka_routes`).
fn service_addresses(inputs: &Inputs, vars: &mut [Var], plan: &mut Plan, local_port: &mut dyn FnMut(&str, &str, u16) -> u16) {
    let mut links: BTreeSet<Link> = BTreeSet::new();
    let mut unknown: BTreeSet<(String, String)> = BTreeSet::new();
    let mut kafka: Vec<KafkaUse> = Vec::new();
    let index = ServiceIndex { namespace: inputs.namespace, services: inputs.services };
    let snapshot = vars.to_vec();
    for v in vars.iter_mut() {
        if let Some(rewritten) = host_var(v, &snapshot, &index, local_port, &mut links, &mut plan.notes) {
            v.value = rewritten;
            continue;
        }
        v.value = rewrite_addresses(&v.value, &v.name, &index, local_port, &mut links, &mut unknown, &mut kafka);
    }
    // Der Port aus einer HOST/PORT-Paarung (siehe `host_var`).
    for v in vars.iter_mut() {
        if let Some(port) = paired_port(&v.name, &snapshot, &index, local_port) {
            v.value = port.to_string();
        }
    }
    for f in plan.files.iter_mut() {
        if let Some(text) = rewritable(&f.pod_path, &f.content) {
            let out = rewrite_addresses(&text, "", &index, local_port, &mut links, &mut unknown, &mut kafka);
            if out != text {
                f.content = out.into_bytes();
            }
        }
    }
    plan.hosts = kafka_routes(kafka, inputs, local_port, &mut links, &mut plan.wants_pods);
    plan.links = links.into_iter().collect();
    plan.unknown_services = unknown;
}

/// Pfade in den Dateien selbst. In einer Spring-Konfiguration wird eine Zeile, deren Datei es auf
/// dem Rechner nicht gibt, auskommentiert: Sonst überdeckte sie den Wert aus den Ressourcen der App.
fn file_paths(files: &mut [LocalFile], paths: &Paths, referenced: &mut BTreeSet<String>, notes: &mut Vec<Note>) {
    for f in files.iter_mut() {
        if let Some(text) = rewritable(&f.pod_path, &f.content) {
            let (mut out, missing) = paths.rewrite(&text, referenced);
            if !missing.is_empty() {
                if matches!(extension(&f.pod_path), "properties" | "yml" | "yaml") {
                    out = comment_out(&out, &missing);
                    for path in &missing {
                        note(notes, f.pod_path.clone(), format!("Zeile mit {path} auskommentiert, die Datei fehlt auf dem Rechner"));
                    }
                } else {
                    for path in &missing {
                        note(notes, f.pod_path.clone(), format!("verweist auf {path}, das auf dem Rechner fehlt"));
                    }
                }
            }
            if out != text {
                f.content = out.into_bytes();
            }
        }
    }
}

/// Eingebundene application.yml/.properties, auf die nichts verweist: Spring soll sie laden.
fn spring_locations(paths: &Paths, referenced: &BTreeSet<String>, files: &[LocalFile], vars: &mut Vec<Var>, notes: &mut Vec<Note>) {
    let mut locations: Vec<String> = Vec::new();
    for (mount, is_dir) in paths.mounts {
        if referenced.contains(mount) {
            continue;
        }
        let configs = files.iter().filter(|f| f.pod_path.starts_with(mount.as_str()) && is_spring_config(&f.pod_path)).count();
        if configs == 0 {
            continue;
        }
        let local = (paths.local_of)(mount);
        locations.push(if *is_dir { format!("optional:file:{local}/") } else { format!("optional:file:{local}") });
        note(notes, "SPRING_CONFIG_ADDITIONAL_LOCATION", format!("lädt die Spring-Konfiguration aus {mount}"));
    }
    if !locations.is_empty() {
        let mut value = vars.iter().find(|v| v.name == "SPRING_CONFIG_ADDITIONAL_LOCATION").map(|v| v.value.clone()).unwrap_or_default();
        for l in locations {
            if !value.is_empty() {
                value.push(',');
            }
            value.push_str(&l);
        }
        set_var(vars, "SPRING_CONFIG_ADDITIONAL_LOCATION", value, "Dateien aus dem Pod");
    }
}

/// Ports der App, die lokal anders liegen.
fn app_ports(ports: &BTreeMap<u16, u16>, vars: &mut Vec<Var>) {
    for (&pod, &here) in ports.iter().filter(|(p, l)| p != l) {
        let mut hit = false;
        for v in vars.iter_mut().filter(|v| v.name.ends_with("PORT") && v.value.trim() == pod.to_string()) {
            v.value = here.to_string();
            hit = true;
        }
        // 8080 ist der Standardport von Spring Boot; ohne Variable dafür legt ocdeck sie an.
        if !hit && pod == 8080 && !vars.iter().any(|v| v.name == "SERVER_PORT") {
            vars.push(Var { name: "SERVER_PORT".into(), value: here.to_string(), source: "Port auf dem Rechner".into(), ..Default::default() });
        }
    }
}

/// Die Namen von Kafka löst der Agent von ocdeck auf (siehe `hosts.rs`); er liegt neben den Dateien.
fn kafka_agent(files_dir: &str, vars: &mut Vec<Var>) {
    let (jar, hosts) = agent_paths(files_dir);
    let word = quote_word(&format!("-javaagent:{jar}={hosts}")).unwrap_or_else(|| format!("-javaagent:{jar}={hosts}"));
    match vars.iter_mut().find(|v| v.name == "JAVA_TOOL_OPTIONS") {
        Some(v) => {
            if !v.value.is_empty() {
                v.value.push(' ');
            }
            v.value.push_str(&word);
        }
        None => vars.push(Var { name: "JAVA_TOOL_OPTIONS".into(), value: word, source: "ocdeck".into(), ..Default::default() }),
    }
}

fn set_var(vars: &mut Vec<Var>, name: &str, value: String, source: &str) {
    match vars.iter_mut().find(|v| v.name == name) {
        Some(v) => v.value = value,
        None => vars.push(Var { name: name.into(), value, source: source.into(), ..Default::default() }),
    }
}

/// Die Variablen des Containers wie im Pod: erst `envFrom`, dann `env`, das sie überschreibt.
fn env_vars(inputs: &Inputs, skipped: &mut Vec<Skipped>, notes: &mut Vec<Note>) -> Vec<Var> {
    let mut vars: Vec<Var> = Vec::new();
    let put = |vars: &mut Vec<Var>, var: Var| match vars.iter_mut().find(|v| v.name == var.name) {
        Some(old) => *old = var,
        None => vars.push(var),
    };
    for source in list(inputs.container, "/envFrom") {
        let prefix = text(source, "/prefix").unwrap_or_default();
        let optional = |kind: &str| source.pointer(&format!("/{kind}/optional")).and_then(Value::as_bool).unwrap_or(false);
        if let Some(name) = text(source, "/configMapRef/name") {
            match inputs.configmaps.get(&name) {
                Some(cm) => {
                    for (k, v) in configmap_entries(cm) {
                        put(&mut vars, Var { name: format!("{prefix}{k}"), value: v, source: format!("ConfigMap {name}"), ..Default::default() });
                    }
                }
                None if optional("configMapRef") => {}
                None => note(notes, format!("ConfigMap {name}"), "fehlt oder ist nicht lesbar"),
            }
        }
        if let Some(name) = text(source, "/secretRef/name") {
            match inputs.secrets.get(&name) {
                Some(secret) => {
                    for (k, v) in secret_entries(secret) {
                        match v {
                            Some(v) => put(&mut vars, Var { name: format!("{prefix}{k}"), value: v, source: format!("Secret {name}"), secret: true, ..Default::default() }),
                            None => skip(skipped, format!("{prefix}{k}"), format!("binär, aus Secret {name}")),
                        }
                    }
                }
                None if optional("secretRef") => {}
                None => note(notes, format!("Secret {name}"), "fehlt oder ist nicht lesbar"),
            }
        }
    }
    for e in list(inputs.container, "/env") {
        let Some(name) = text(e, "/name") else { continue };
        if let Some(raw) = e.get("value").and_then(Value::as_str) {
            let defined: HashMap<String, String> = vars.iter().map(|v| (v.name.clone(), v.value.clone())).collect();
            put(&mut vars, Var { name, value: expand(raw, &defined), source: "Wert im Deployment".into(), ..Default::default() });
            continue;
        }
        if e.get("valueFrom").is_none() {
            put(&mut vars, Var { name, value: String::new(), source: "Wert im Deployment".into(), ..Default::default() });
            continue;
        }
        match value_from(inputs, e) {
            Ok(Some(var)) => put(&mut vars, Var { name, ..var }),
            Ok(None) => {}
            Err(why) => skip(skipped, name, why),
        }
    }
    vars
}

/// Der Wert aus `valueFrom`. `Ok(None)`: optional und nicht vorhanden.
fn value_from(inputs: &Inputs, e: &Value) -> Result<Option<Var>, String> {
    let from = &e["valueFrom"];
    let optional = |kind: &str| from.pointer(&format!("/{kind}/optional")).and_then(Value::as_bool).unwrap_or(false);
    let var = |value: String, source: String, secret: bool| Var { name: String::new(), value, source, secret, ..Default::default() };
    if let (Some(name), Some(key)) = (text(from, "/configMapKeyRef/name"), text(from, "/configMapKeyRef/key")) {
        let found = inputs.configmaps.get(&name).and_then(|cm| configmap_entries(cm).into_iter().find(|(k, _)| *k == key));
        return match found {
            Some((_, v)) => Ok(Some(var(v, format!("ConfigMap {name}/{key}"), false))),
            None if optional("configMapKeyRef") => Ok(None),
            None => Err(format!("ConfigMap {name}/{key} fehlt oder ist nicht lesbar")),
        };
    }
    if let (Some(name), Some(key)) = (text(from, "/secretKeyRef/name"), text(from, "/secretKeyRef/key")) {
        let found = inputs.secrets.get(&name).and_then(|s| secret_entries(s).into_iter().find(|(k, _)| *k == key));
        return match found {
            Some((_, Some(v))) => Ok(Some(var(v, format!("Secret {name}/{key}"), true))),
            Some((_, None)) => Err(format!("binär, aus Secret {name}/{key}")),
            None if optional("secretKeyRef") => Ok(None),
            None => Err(format!("Secret {name}/{key} fehlt oder ist nicht lesbar")),
        };
    }
    if let Some(path) = text(from, "/fieldRef/fieldPath") {
        return field_value(inputs, &path).map(|v| Some(var(v, format!("Pod: {path}"), false)));
    }
    if let Some(resource) = text(from, "/resourceFieldRef/resource") {
        return resource_value(inputs, from).map(|v| Some(var(v, format!("Ressourcen: {resource}"), false)));
    }
    Err("diese Art von valueFrom kennt ocdeck nicht".into())
}

/// Angaben über den Pod, wie sie auf dem Rechner sinnvoll sind.
fn field_value(inputs: &Inputs, path: &str) -> Result<String, String> {
    let name = text(inputs.workload, "/metadata/name").unwrap_or_default();
    let template = &inputs.workload["spec"]["template"];
    let quoted = |prefix: &str| path.strip_prefix(prefix).and_then(|r| r.strip_suffix("']")).map(str::to_string);
    if let Some(key) = quoted("metadata.labels['") {
        return Ok(template["metadata"]["labels"][&key].as_str().unwrap_or_default().to_string());
    }
    if let Some(key) = quoted("metadata.annotations['") {
        return Ok(template["metadata"]["annotations"][&key].as_str().unwrap_or_default().to_string());
    }
    Ok(match path {
        "metadata.name" => format!("{name}-lokal"),
        "metadata.namespace" => inputs.namespace.to_string(),
        "metadata.uid" => "lokal".into(),
        "spec.nodeName" => "lokal".into(),
        "spec.serviceAccountName" => template["spec"]["serviceAccountName"].as_str().unwrap_or("default").to_string(),
        "status.podIP" | "status.podIPs" | "status.hostIP" | "status.hostIPs" => "127.0.0.1".into(),
        other => return Err(format!("fieldRef {other} kennt ocdeck nicht")),
    })
}

/// `resourceFieldRef`: Grenze oder Anforderung des Containers, geteilt durch `divisor`, aufgerundet.
fn resource_value(inputs: &Inputs, from: &Value) -> Result<String, String> {
    let resource = text(from, "/resourceFieldRef/resource").unwrap_or_default();
    let container = match text(from, "/resourceFieldRef/containerName") {
        Some(n) => list(inputs.workload, "/spec/template/spec/containers").find(|c| text(c, "/name").as_deref() == Some(n.as_str())),
        None => Some(inputs.container),
    }
    .ok_or("Den Container gibt es nicht.")?;
    let (section, kind) = resource.split_once('.').ok_or("Unbekannte Ressource.")?;
    let raw = container.pointer(&format!("/resources/{section}/{kind}")).and_then(Value::as_str).ok_or_else(|| {
        format!("{resource} ist im Deployment nicht gesetzt; im Pod gilt dann ein Wert des Knotens.")
    })?;
    let value = quantity(raw).ok_or("Unlesbare Menge.")?;
    let divisor = text(from, "/resourceFieldRef/divisor").and_then(|d| quantity(&d)).filter(|d| *d > 0.0).unwrap_or(1.0);
    Ok(((value / divisor) - 1e-9).ceil().max(0.0).to_string())
}

/// Eine Mengenangabe von Kubernetes (`500m`, `512Mi`, `1G`, `2`) als Zahl.
fn quantity(s: &str) -> Option<f64> {
    let s = s.trim();
    const SUFFIXES: &[(&str, f64)] = &[
        ("Ki", 1024.0),
        ("Mi", 1048576.0),
        ("Gi", 1073741824.0),
        ("Ti", 1099511627776.0),
        ("Pi", 1125899906842624.0),
        ("Ei", 1152921504606846976.0),
        ("n", 1e-9),
        ("u", 1e-6),
        ("m", 1e-3),
        ("k", 1e3),
        ("M", 1e6),
        ("G", 1e9),
        ("T", 1e12),
        ("P", 1e15),
        ("E", 1e18),
    ];
    for (suffix, factor) in SUFFIXES {
        if let Some(number) = s.strip_suffix(suffix) {
            return number.parse::<f64>().ok().map(|n| n * factor);
        }
    }
    s.parse().ok()
}

/// Einträge einer ConfigMap als Text; binäre Einträge (`binaryData`) zählen als Variablen nicht.
fn configmap_entries(cm: &Value) -> Vec<(String, String)> {
    cm.get("data").and_then(Value::as_object).into_iter().flatten().filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string()))).collect()
}

/// Einträge eines Secrets; `None`, wenn der Wert kein Text ist.
fn secret_entries(secret: &Value) -> Vec<(String, Option<String>)> {
    secret_bytes(secret).into_iter().map(|(k, v)| (k, String::from_utf8(v).ok())).collect()
}

fn secret_bytes(secret: &Value) -> Vec<(String, Vec<u8>)> {
    let b64 = base64::engine::general_purpose::STANDARD;
    secret
        .get("data")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter_map(|(k, v)| Some((k.clone(), b64.decode(v.as_str()?).ok()?)))
        .collect()
}

fn configmap_bytes(cm: &Value) -> Vec<(String, Vec<u8>)> {
    let b64 = base64::engine::general_purpose::STANDARD;
    let mut out: Vec<(String, Vec<u8>)> = configmap_entries(cm).into_iter().map(|(k, v)| (k, v.into_bytes())).collect();
    for (k, v) in cm.get("binaryData").and_then(Value::as_object).into_iter().flatten() {
        if let Some(bytes) = v.as_str().and_then(|s| b64.decode(s).ok()) {
            out.push((k.clone(), bytes));
        }
    }
    out
}

/// `$(NAME)` wie Kubernetes: durch eine vorher gesetzte Variable ersetzt, sonst unverändert;
/// `$$` steht für ein `$`.
pub fn expand(s: &str, defined: &HashMap<String, String>) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(pos) = rest.find('$') {
        out.push_str(&rest[..pos]);
        let after = &rest[pos..];
        if after.starts_with("$$") {
            out.push('$');
            rest = &after[2..];
        } else if let Some(end) = after.strip_prefix("$(").and_then(|r| r.find(')')) {
            let name = &after[2..2 + end];
            match defined.get(name) {
                Some(v) => out.push_str(v),
                None => out.push_str(&after[..3 + end]),
            }
            rest = &after[3 + end..];
        } else {
            out.push('$');
            rest = &after[1..];
        }
    }
    out.push_str(rest);
    out
}

/// Teilt eine Befehlszeile in Wörter, mit einfachen und doppelten Anführungszeichen.
fn split_words(s: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quote: Option<char> = None;
    let mut started = false;
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some('"'), '\\') => {
                if let Some(n) = chars.next() {
                    word.push(n);
                }
            }
            (Some(_), c) => word.push(c),
            (None, '"' | '\'') => {
                quote = Some(c);
                started = true;
            }
            (None, '\\') => {
                if let Some(n) = chars.next() {
                    word.push(n);
                    started = true;
                }
            }
            (None, c) if c.is_whitespace() => {
                if started || !word.is_empty() {
                    words.push(std::mem::take(&mut word));
                }
                started = false;
            }
            (None, c) => {
                word.push(c);
                started = true;
            }
        }
    }
    if started || !word.is_empty() {
        words.push(word);
    }
    words
}

/// Ein Wort für `JAVA_TOOL_OPTIONS`. Die JVM kennt dort einfache und doppelte Anführungszeichen,
/// aber keine Escapes. `None`: Das Wort enthält beide Arten und lässt sich nicht schreiben.
fn quote_word(w: &str) -> Option<String> {
    let needs = w.contains(char::is_whitespace) || w.contains(['"', '\'']);
    match (needs, w.contains('"'), w.contains('\'')) {
        (false, _, _) => Some(w.to_string()),
        (true, false, _) => Some(format!("\"{w}\"")),
        (true, true, false) => Some(format!("'{w}'")),
        (true, true, true) => None,
    }
}

/// `--name=wert` als Spring-Property, nicht aber Optionen der JVM wie `--add-opens=…`.
fn spring_arg(word: &str) -> Option<(String, String)> {
    let (key, value) = word.strip_prefix("--")?.split_once('=')?;
    let valid = !key.is_empty() && key.chars().all(|c| c.is_ascii_alphanumeric() || "._-[]".contains(c));
    (valid && !JVM_LONG.contains(&format!("--{key}").as_str())).then(|| (key.to_string(), value.to_string()))
}

/// Die Dateien aus ConfigMap- und Secret-Volumes, dazu die Mount-Pfade als (Pfad, ist Ordner).
fn mounted_files(inputs: &Inputs, notes: &mut Vec<Note>) -> (Vec<LocalFile>, Vec<(String, bool)>) {
    let mut files = Vec::new();
    let mut mounts = Vec::new();
    for (mount, volume) in mounted_volumes(inputs.workload, inputs.container) {
        let Some(mount_path) = text(mount, "/mountPath").map(|p| p.trim_end_matches('/').to_string()).filter(|p| safe_path(p)) else {
            continue;
        };
        // (Datei im Volume, Inhalt, geheim)
        let mut entries: Vec<(String, Vec<u8>, bool)> = Vec::new();
        let mut known = false;
        let mut add = |items: Option<&Value>, data: Vec<(String, Vec<u8>)>, secret: bool| {
            let items: Vec<&Value> = items.and_then(Value::as_array).into_iter().flatten().collect();
            for (key, bytes) in data {
                if items.is_empty() {
                    entries.push((key, bytes, secret));
                } else if let Some(item) = items.iter().find(|i| text(i, "/key").as_deref() == Some(key.as_str())) {
                    entries.push((text(item, "/path").unwrap_or(key), bytes, secret));
                }
            }
        };
        if let Some(name) = text(volume, "/configMap/name") {
            known = true;
            match inputs.configmaps.get(&name) {
                Some(cm) => add(volume.pointer("/configMap/items"), configmap_bytes(cm), false),
                None => note(notes, mount_path.clone(), format!("ConfigMap {name} fehlt oder ist nicht lesbar")),
            }
        }
        if let Some(name) = text(volume, "/secret/secretName") {
            known = true;
            match inputs.secrets.get(&name) {
                Some(s) => add(volume.pointer("/secret/items"), secret_bytes(s), true),
                None => note(notes, mount_path.clone(), format!("Secret {name} fehlt oder ist nicht lesbar")),
            }
        }
        for source in list(volume, "/projected/sources") {
            if let Some(name) = text(source, "/configMap/name") {
                known = true;
                if let Some(cm) = inputs.configmaps.get(&name) {
                    add(source.pointer("/configMap/items"), configmap_bytes(cm), false);
                }
            }
            if let Some(name) = text(source, "/secret/name") {
                known = true;
                if let Some(s) = inputs.secrets.get(&name) {
                    add(source.pointer("/secret/items"), secret_bytes(s), true);
                }
            }
        }
        if !known {
            continue;
        }
        let sub_path = text(mount, "/subPath").filter(|s| !s.is_empty());
        match sub_path {
            // Nur ein Eintrag, und der Mount-Pfad ist die Datei selbst.
            Some(sub) => {
                if let Some((_, bytes, secret)) = entries.into_iter().find(|(p, _, _)| *p == sub) {
                    files.push(LocalFile { pod_path: mount_path.clone(), secret, content: bytes });
                    mounts.push((mount_path, false));
                }
            }
            None => {
                for (path, bytes, secret) in entries {
                    let pod_path = format!("{mount_path}/{path}");
                    if safe_path(&pod_path) {
                        files.push(LocalFile { pod_path, secret, content: bytes });
                    }
                }
                mounts.push((mount_path, true));
            }
        }
    }
    // Längere Pfade zuerst, damit `/config/certs` vor `/config` umgeschrieben wird.
    mounts.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then(a.0.cmp(&b.0)));
    (files, mounts)
}

/// Ein absoluter Pfad im Pod, der unter dem Datei-Ordner bleibt, auch auf Windows: ohne `..`,
/// ohne leere Teile, ohne `\\` und `:`.
fn safe_path(path: &str) -> bool {
    path.starts_with('/') && path.len() > 1 && !path.contains(['\\', ':']) && path[1..].split('/').all(|seg| !seg.is_empty() && seg != "." && seg != "..")
}

fn extension(path: &str) -> &str {
    path.rsplit('/').next().and_then(|n| n.rsplit_once('.')).map(|(_, e)| e).unwrap_or("")
}

fn is_spring_config(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or("");
    name.starts_with("application") && matches!(extension(path), "properties" | "yml" | "yaml")
}

/// Der Inhalt als Text, wenn ocdeck darin umschreiben darf.
fn rewritable(path: &str, content: &[u8]) -> Option<String> {
    (content.len() <= MAX_REWRITE && TEXT_FILES.contains(&extension(path))).then(|| String::from_utf8(content.to_vec()).ok()).flatten()
}

struct ServiceIndex<'a> {
    namespace: &'a str,
    services: &'a HashMap<(String, String), Value>,
}

impl ServiceIndex<'_> {
    fn ports(&self, namespace: &str, name: &str) -> Option<Vec<u16>> {
        let svc = self.services.get(&(namespace.to_string(), name.to_string()))?;
        Some(list(svc, "/spec/ports").filter_map(|p| p.get("port").and_then(Value::as_u64)).filter_map(|p| u16::try_from(p).ok()).collect())
    }

    /// Ein Hostname als (Namespace, Service), falls er auf einen Service im Cluster zeigt.
    /// `bare`: auch ein Name ohne Namespace zählt. `explicit`: Der Name ist mit `.svc` geschrieben,
    /// meint also sicher einen Service, auch in einem anderen Namespace; nur dann holt ocdeck einen
    /// Service nach, den es noch nicht kennt.
    fn resolve(&self, host: &str, bare: bool) -> Option<(String, String, bool)> {
        let labels: Vec<&str> = host.split('.').collect();
        let (name, ns, explicit) = match labels.as_slice() {
            [name] if bare => (*name, self.namespace, false),
            [name, ns] if *ns == self.namespace => (*name, *ns, false),
            [name, ns, "svc"] | [name, ns, "svc", "cluster", "local"] => (*name, *ns, true),
            _ => return None,
        };
        Some((ns.to_string(), name.to_string(), explicit))
    }
}

fn is_host_char(c: char) -> bool {
    c.is_ascii_lowercase() || c.is_ascii_digit() || c == '.' || c == '-'
}

/// Agent und Namensliste für einen lokalen Start: neben dem Ordner der Kopien.
pub fn agent_paths(files_dir: &str) -> (String, String) {
    let files_dir = files_dir.trim_end_matches('/');
    let base = files_dir.strip_suffix("/files").unwrap_or(files_dir);
    (format!("{base}/ocdeck-hosts.jar"), format!("{base}/hosts.txt"))
}

/// Der Eintrag, zu dem eine Adresse gehört: die Zeile davor, in Optionen und JSON nur der letzte
/// Eintrag (`-Da=1 -Db=host:1` gehört zu `-Db`).
fn key_before(before: &str) -> &str {
    let line = &before[before.rfind('\n').map_or(0, |i| i + 1)..];
    let cut = [" -", ",\"", "{\""].iter().filter_map(|sep| line.rfind(sep)).max().unwrap_or(0);
    &line[cut..]
}

/// Ist eine Adresse die von Kafka? Am Namen der Variablen oder der Property (`…KAFKA…`,
/// `bootstrap-servers`, `brokers`) oder am Namen des Services. Mit Schema nur die von Kafka
/// (`SSL://…`); eine URL wie `http://kafka-ui/` ist kein Broker.
fn is_kafka(hint: &str, before: &str, service: &str) -> bool {
    if let Some(head) = before.strip_suffix("://") {
        let scheme = head.rsplit(|c: char| !c.is_ascii_alphanumeric() && c != '_').next().unwrap_or("").to_ascii_uppercase();
        if !["PLAINTEXT", "SSL", "SASL_SSL", "SASL_PLAINTEXT"].contains(&scheme.as_str()) {
            return false;
        }
    }
    let says = |t: &str| {
        let t = t.to_ascii_lowercase();
        t.contains("kafka") || t.contains("bootstrap") || t.contains("brokers")
    };
    says(hint) || says(key_before(before)) || service.to_ascii_lowercase().contains("kafka")
}

/// Die Namen von Kafka mit ihrem Ziel: der Service, wie er in der Konfiguration steht, und die
/// Broker dahinter. Kafka nennt dem Client nach dem ersten Kontakt die Broker mit ihrem Namen im
/// Cluster (`kafka-0.kafka-brokers.ns.svc`); das sind die Pods mit `hostname` und `subdomain`
/// (StatefulSet mit Headless-Service), also gehen alle üblichen Schreibweisen dieser Namen an sie.
fn kafka_routes(
    uses: Vec<KafkaUse>,
    inputs: &Inputs,
    local_port: &mut dyn FnMut(&str, &str, u16) -> u16,
    links: &mut BTreeSet<Link>,
    wants_pods: &mut BTreeSet<(String, String)>,
) -> Vec<HostRoute> {
    let uses: BTreeSet<KafkaUse> = uses.into_iter().collect();
    let mut routes: BTreeSet<HostRoute> = BTreeSet::new();
    for u in &uses {
        let link = Link { namespace: u.namespace.clone(), service: u.service.clone(), port: u.port, local_port: local_port(&u.namespace, &u.service, u.port), pod: None };
        links.insert(link.clone());
        routes.insert(HostRoute { host: u.host.clone(), port: u.port, link });
        let key = (u.namespace.clone(), u.service.clone());
        let Some(pods) = inputs.pods.get(&key) else {
            wants_pods.insert(key);
            continue;
        };
        let service = inputs.services.get(&key);
        for pod in pods {
            let (Some(name), Some(hostname), Some(sub)) = (text(pod, "/metadata/name"), text(pod, "/spec/hostname"), text(pod, "/spec/subdomain")) else {
                continue;
            };
            let port = broker_port(service, u.port, pod);
            let local = local_port(&u.namespace, &format!("pod/{name}"), port);
            let link = Link { namespace: u.namespace.clone(), service: sub.clone(), port, local_port: local, pod: Some(name) };
            links.insert(link.clone());
            let ns = &u.namespace;
            for host in [format!("{hostname}.{sub}"), format!("{hostname}.{sub}.{ns}"), format!("{hostname}.{sub}.{ns}.svc"), format!("{hostname}.{sub}.{ns}.svc.cluster.local")] {
                routes.insert(HostRoute { host: host.to_ascii_lowercase(), port, link: link.clone() });
            }
        }
    }
    routes.into_iter().collect()
}

/// Der Port der Broker: der Zielport des Services, benannte Ports über den Container des Pods.
fn broker_port(service: Option<&Value>, port: u16, pod: &Value) -> u16 {
    let Some(entry) = service.and_then(|s| list(s, "/spec/ports").find(|p| p.get("port").and_then(Value::as_u64) == Some(u64::from(port)))) else {
        return port;
    };
    match entry.get("targetPort") {
        Some(Value::Number(n)) => n.as_u64().and_then(|n| u16::try_from(n).ok()).unwrap_or(port),
        Some(Value::String(name)) => list(pod, "/spec/containers")
            .flat_map(|c| list(c, "/ports"))
            .find(|p| text(p, "/name").as_deref() == Some(name.as_str()))
            .and_then(|p| p.get("containerPort").and_then(Value::as_u64))
            .and_then(|n| u16::try_from(n).ok())
            .unwrap_or(port),
        _ => port,
    }
}

/// Schreibt Adressen von Services auf `localhost:<Port des Forwards>` um. Adressen von Kafka
/// bleiben stehen und landen in `kafka` (siehe `kafka_routes`); `hint` ist der Name der Variablen.
fn rewrite_addresses(
    s: &str,
    hint: &str,
    index: &ServiceIndex,
    local_port: &mut dyn FnMut(&str, &str, u16) -> u16,
    links: &mut BTreeSet<Link>,
    unknown: &mut BTreeSet<(String, String)>,
    kafka: &mut Vec<KafkaUse>,
) -> String {
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        let c = s[i..].chars().next().unwrap_or(' ');
        let starts = (c.is_ascii_lowercase() || c.is_ascii_digit())
            && s[..i].chars().next_back().is_none_or(|p| !(p.is_ascii_alphanumeric() || "._-".contains(p)));
        if !starts {
            out.push(c);
            i += c.len_utf8();
            continue;
        }
        let len = s[i..].find(|ch: char| !is_host_char(ch)).unwrap_or(s.len() - i);
        let host = &s[i..i + len];
        let after = &s[i + len..];
        let before = &s[..i];
        let port: Option<u16> = after.strip_prefix(':').and_then(|r| {
            let digits: String = r.chars().take_while(char::is_ascii_digit).collect();
            digits.parse().ok()
        });
        let bare = before.ends_with("//") || before.ends_with('@') || port.is_some();
        let replaced = index.resolve(host.trim_end_matches('.'), bare).and_then(|(ns, name, explicit)| {
            let Some(ports) = index.ports(&ns, &name) else {
                if explicit {
                    unknown.insert((ns, name));
                }
                return None;
            };
            let default = if before.ends_with("https://") {
                Some(443)
            } else if before.ends_with("http://") {
                Some(80)
            } else {
                None
            };
            let wanted = port.or(default).filter(|p| ports.contains(p))?;
            // Kafka: Der Name bleibt (Ports unter 1024 könnte ocdeck auf dem Rechner nicht öffnen).
            if port.is_some_and(|p| p >= 1024) && is_kafka(hint, before, &name) {
                kafka.push(KafkaUse { namespace: ns, service: name, port: wanted, host: host.trim_end_matches('.').to_ascii_lowercase() });
                return None;
            }
            let local = local_port(&ns, &name, wanted);
            links.insert(Link { namespace: ns, service: name, port: wanted, local_port: local, pod: None });
            let consumed = len + port.map_or(0, |p| 1 + p.to_string().len());
            Some((format!("localhost:{local}"), consumed))
        });
        match replaced {
            Some((text, consumed)) => {
                out.push_str(&text);
                i += consumed;
            }
            None => {
                out.push_str(host);
                i += len;
            }
        }
    }
    out
}

/// Variablen wie `DB_HOST=postgres` mit `DB_PORT=5432` daneben: Der Host wird `localhost`, den
/// Port setzt `paired_port`.
fn host_var(
    v: &Var,
    all: &[Var],
    index: &ServiceIndex,
    local_port: &mut dyn FnMut(&str, &str, u16) -> u16,
    links: &mut BTreeSet<Link>,
    notes: &mut Vec<Note>,
) -> Option<String> {
    let prefix = HOST_SUFFIXES.iter().find_map(|s| v.name.strip_suffix(s))?;
    let (ns, name, _) = index.resolve(v.value.trim(), true)?;
    let ports = index.ports(&ns, &name)?;
    let paired = all.iter().find(|p| p.name == format!("{prefix}_PORT")).and_then(|p| p.value.trim().parse::<u16>().ok());
    match paired.filter(|p| ports.contains(p)) {
        Some(port) => {
            let local = local_port(&ns, &name, port);
            links.insert(Link { namespace: ns, service: name, port, local_port: local, pod: None });
            Some("localhost".into())
        }
        None => {
            note(notes, v.name.clone(), format!("zeigt auf den Dienst {name}, der Port dazu ist unklar; nicht umgeschrieben"));
            None
        }
    }
}

/// Der lokale Port für `<PREFIX>_PORT`, wenn `<PREFIX>_HOST` auf einen Service zeigt.
fn paired_port(name: &str, all: &[Var], index: &ServiceIndex, local_port: &mut dyn FnMut(&str, &str, u16) -> u16) -> Option<u16> {
    let prefix = name.strip_suffix("_PORT")?;
    let port: u16 = all.iter().find(|v| v.name == name)?.value.trim().parse().ok()?;
    HOST_SUFFIXES.iter().find_map(|suffix| {
        let host = all.iter().find(|v| v.name == format!("{prefix}{suffix}"))?;
        let (ns, svc, _) = index.resolve(host.value.trim(), true)?;
        index.ports(&ns, &svc)?.contains(&port).then(|| local_port(&ns, &svc, port))
    })
}

/// Pfade im Pod und ihre Kopien auf dem Rechner.
struct Paths<'a> {
    /// Mount-Pfade als (Pfad, ist Ordner), längere zuerst.
    mounts: &'a [(String, bool)],
    local_of: &'a dyn Fn(&str) -> String,
    /// Gibt es den Pfad (Datei oder Ordner mit Dateien) auf dem Rechner?
    available: &'a dyn Fn(&str) -> bool,
}

/// Kann an dieser Stelle (nach `before`) ein Pfad auf dem Dateisystem beginnen? Am Anfang, nach
/// Leerzeichen, `=`, Komma, Anführungszeichen und Ähnlichem, nach `file:` und `configtree:` (auch mit
/// `optional:` davor) und nach `file://`. Nicht hinter einem anderen Schema: `classpath:/ssl/a.p12`
/// meint eine Ressource in der App, keinen Pfad, auch wenn im Pod zufällig `/ssl` eingebunden ist.
fn path_may_start(before: &str) -> bool {
    // Nur das Ende ansehen: Der Aufruf kommt für jedes Zeichen einer Datei.
    let ends = |suffix: &str| {
        before.len() >= suffix.len() && before.as_bytes()[before.len() - suffix.len()..].eq_ignore_ascii_case(suffix.as_bytes())
    };
    match before.chars().next_back() {
        None => true,
        Some(':') => ends("file:") || ends("configtree:"),
        Some('/') => ends("file://"),
        Some(p) => !(p.is_ascii_alphanumeric() || "._-~".contains(p)),
    }
}

/// Zeichen, an denen ein Pfad in einem Wert endet.
fn ends_path(c: char) -> bool {
    c.is_whitespace() || "\"',;:)]}<>|?&".contains(c)
}

impl Paths<'_> {
    /// Ersetzt Pfade unter den Mounts durch die lokalen Kopien und merkt sich, welche Mounts vorkamen.
    /// Pfade, deren Datei es auf dem Rechner nicht gibt, bleiben stehen und kommen als zweiter Wert zurück.
    /// Ein Durchgang: Was schon ersetzt ist, wird nicht noch einmal ersetzt (etwa bei einem Mount
    /// `/home`, unter dem auch der Datei-Ordner liegt). Relative Pfade fasst ocdeck nicht an.
    fn rewrite(&self, s: &str, referenced: &mut BTreeSet<String>) -> (String, Vec<String>) {
        let mut out = String::with_capacity(s.len());
        let mut missing = Vec::new();
        let mut i = 0;
        while i < s.len() {
            let hit = path_may_start(&s[..i])
                .then(|| {
                    self.mounts.iter().find(|(mount, _)| {
                        s[i..].starts_with(mount.as_str())
                            && s[i + mount.len()..].chars().next().is_none_or(|n| n == '/' || !(n.is_ascii_alphanumeric() || "._-".contains(n)))
                    })
                })
                .flatten();
            let Some((mount, _)) = hit else {
                let c = s[i..].chars().next().unwrap_or(' ');
                out.push(c);
                i += c.len_utf8();
                continue;
            };
            let end = s[i..].find(ends_path).map_or(s.len(), |n| i + n);
            let path = &s[i..end];
            if (self.available)(path) {
                out.push_str(&(self.local_of)(mount));
                referenced.insert(mount.clone());
                i += mount.len();
            } else {
                missing.push(path.to_string());
                out.push_str(path);
                i = end;
            }
        }
        (out, missing)
    }
}

/// Kommentiert in einer `.properties`- oder YAML-Datei die Zeilen aus, die einen der Pfade enthalten.
fn comment_out(text: &str, paths: &[String]) -> String {
    let mut out = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        let body = line.trim_end_matches(['\n', '\r']);
        let content = body.trim_start();
        if !content.starts_with('#') && paths.iter().any(|p| body.contains(p.as_str())) {
            let indent = &body[..body.len() - content.len()];
            out.push_str(&format!("{indent}# ocdeck: Datei fehlt auf dem Rechner: {content}"));
            out.push_str(&line[body.len()..]);
        } else {
            out.push_str(line);
        }
    }
    out
}

fn missing_file(path: &str) -> String {
    format!("Datei {path} fehlt auf dem Rechner")
}

/// Die Env-Datei für IntelliJ. Ihr Leser kennt keine Escapes: Jeder Wert steht in doppelten
/// Anführungszeichen, das letzte schließt ihn ab; Kommentare dürfen kein `=` enthalten.
pub fn env_file(header: &str, vars: &[Var]) -> String {
    let mut out = String::new();
    for line in header.lines() {
        out.push_str("# ");
        out.push_str(&line.replace('=', ":"));
        out.push('\n');
    }
    // `plan` hat solche Variablen schon als übersprungen gemeldet; hier nur, damit die Datei nie bricht.
    for v in vars.iter().filter(|v| env_file_problem(v).is_none()) {
        out.push_str(&format!("{}=\"{}\"\n", v.name, v.value));
    }
    out
}

/// Warum eine Variable nicht in die Env-Datei passt: Ein Wert darf nicht über mehrere Zeilen gehen,
/// und ein Name nicht enthalten, woran der Leser Name, Wert und Kommentar erkennt.
fn env_file_problem(v: &Var) -> Option<&'static str> {
    if v.name.is_empty() || v.name.contains(['=', '\n', '\r', ' ', '#']) {
        Some("der Name passt nicht in die Env-Datei")
    } else if v.value.contains(['\n', '\r']) {
        Some("mehrzeilig, passt nicht in die Env-Datei")
    } else {
        None
    }
}

/// Schreibt die Dateien aus dem Pod unter `dir`; was dort vorher lag, verschwindet.
pub fn write_files(dir: &Path, files: &[LocalFile]) -> io::Result<()> {
    if dir.exists() {
        fs::remove_dir_all(dir)?;
    }
    fs::create_dir_all(dir)?;
    for f in files.iter().filter(|f| safe_path(&f.pod_path)) {
        disk::write_private(&dir.join(f.pod_path.trim_start_matches('/')), &f.content)?;
    }
    Ok(())
}

/// Ordner für die Dateien eines lokalen Starts.
pub fn dir_of(config_dir: &Path, id: &str) -> PathBuf {
    config_dir.join("local").join(id)
}

/// Pfad als Text mit `/`, auch auf Windows: Java nimmt beides.
pub fn slash_path(p: &Path) -> String {
    p.display().to_string().replace('\\', "/")
}

/// Pfad zum Anzeigen: der Benutzerordner als `~`.
pub fn short_path(p: &Path, home: Option<&Path>) -> String {
    match home.and_then(|h| p.strip_prefix(h).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "~".into(),
        Some(rest) => format!("~/{}", slash_path(rest)),
        None => slash_path(p),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn b64(s: &str) -> String {
        base64::engine::general_purpose::STANDARD.encode(s)
    }

    struct Fixture {
        workload: Value,
        configmaps: HashMap<String, Value>,
        secrets: HashMap<String, Value>,
        services: HashMap<(String, String), Value>,
    }

    fn service(ports: &[u16]) -> Value {
        json!({"spec": {"ports": ports.iter().map(|p| json!({"port": p})).collect::<Vec<_>>()}})
    }

    fn fixture() -> Fixture {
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

    fn run(f: &Fixture, ports: &BTreeMap<u16, u16>) -> Plan {
        let container = &f.workload["spec"]["template"]["spec"]["containers"][0];
        let inputs = Inputs {
            namespace: "orders-dev",
            workload: &f.workload,
            container,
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
        plan(&inputs, "/home/me/ocdeck/local/checkout-api/files", ports, &mut alloc)
    }

    fn var<'a>(p: &'a Plan, name: &str) -> Option<&'a Var> {
        p.vars.iter().find(|v| v.name == name)
    }

    fn value<'a>(p: &'a Plan, name: &str) -> &'a str {
        var(p, name).map(|v| v.value.as_str()).unwrap_or("<fehlt>")
    }

    #[test]
    fn values_come_from_configmaps_secrets_and_the_pod() {
        let p = run(&fixture(), &BTreeMap::new());
        assert_eq!(value(&p, "CFG_NAME"), "Kasse");
        assert_eq!(value(&p, "API_KEY"), "geheim");
        assert!(var(&p, "API_KEY").unwrap().secret);
        assert_eq!(value(&p, "DB_PASSWORD"), "pw#1\"x");
        assert_eq!(var(&p, "DB_PASSWORD").unwrap().source, "Secret db/password");
        assert_eq!(value(&p, "LEVEL"), "debug");
        assert_eq!(value(&p, "GREETING"), "Hallo Kasse, $(PROFILE) bleibt");
        assert_eq!(value(&p, "POD_NAMESPACE"), "orders-dev");
        assert_eq!(value(&p, "POD_IP"), "127.0.0.1");
        assert_eq!(value(&p, "TEAM"), "orders");
        assert_eq!(value(&p, "MEMORY_MB"), "512");
        assert_eq!(value(&p, "CPUS"), "2");
        assert!(var(&p, "PATH").is_none());
        assert!(var(&p, "BLOB").is_none());
        assert!(p.skipped.iter().any(|s| s.name == "BLOB" && s.reason.contains("binär")), "{:?}", p.skipped);
        assert!(p.skipped.iter().any(|s| s.name == "PATH" && s.reason == "gilt nur im Pod"), "{:?}", p.skipped);
        assert!(!p.notes.iter().any(|n| n.about.contains("missing-optional") || n.text.contains("missing-optional")));
        assert!(!p.skipped.iter().any(|s| s.reason.contains("missing-optional")));
    }

    #[test]
    fn java_options_keep_only_system_properties_and_arguments_go_to_spring() {
        let p = run(&fixture(), &BTreeMap::new());
        assert_eq!(value(&p, "JAVA_TOOL_OPTIONS"), "\"-Dfrom.tool=a b\" -Dfrom.command=1");
        // Der Wert im Pod steht daneben, mit allem, was nur dort gilt.
        let tool = var(&p, "JAVA_TOOL_OPTIONS").unwrap();
        assert!(tool.changed);
        assert_eq!(tool.pod_value.as_deref(), Some("-Xmx400m -Dfrom.tool=\"a b\" -javaagent:/agent.jar"));
        assert!(!p.skipped.iter().any(|s| s.name == "JAVA_TOOL_OPTIONS"), "{:?}", p.skipped);
        let json: Value = serde_json::from_str(value(&p, "SPRING_APPLICATION_JSON")).unwrap();
        assert_eq!(json, json!({"spring.profiles.active": "dev"}));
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
    fn other_java_option_variables_say_where_their_options_went() {
        let workload = json!({
            "metadata": {"name": "app"},
            "spec": {"template": {"spec": {"containers": [{
                "name": "app",
                "env": [
                    {"name": "_JAVA_OPTIONS", "value": "-Xmx1g -Dfrom.opts=1"},
                    {"name": "JDK_JAVA_OPTIONS", "value": "-Xss1m"}
                ]
            }]}}}
        });
        let empty = HashMap::new();
        let services = HashMap::new();
        let inputs = Inputs { namespace: "shop", workload: &workload, container: &workload["spec"]["template"]["spec"]["containers"][0], configmaps: &empty, secrets: &empty, services: &services, pods: &HashMap::new() };
        let p = plan(&inputs, "/l/files", &BTreeMap::new(), &mut |_: &str, _: &str, _: u16| 1);
        assert_eq!(value(&p, "JAVA_TOOL_OPTIONS"), "-Dfrom.opts=1");
        let built = var(&p, "JAVA_TOOL_OPTIONS").unwrap();
        assert!(built.changed && built.pod_value.is_none(), "im Pod gab es JAVA_TOOL_OPTIONS nicht: {built:?}");
        let reason = |name: &str| p.skipped.iter().find(|s| s.name == name).map(|s| s.reason.as_str()).unwrap_or("<fehlt>");
        assert_eq!(reason("_JAVA_OPTIONS"), "die -D-Optionen stehen in JAVA_TOOL_OPTIONS, der Rest gilt nur im Pod");
        assert_eq!(reason("JDK_JAVA_OPTIONS"), "JVM-Optionen gelten nur im Pod");
    }

    #[test]
    fn what_the_env_file_cannot_carry_is_listed_as_skipped() {
        let workload = json!({
            "metadata": {"name": "app"},
            "spec": {"template": {"spec": {"containers": [{
                "name": "app",
                "env": [
                    {"name": "MIT LEERZEICHEN", "value": "1"},
                    {"name": "ZEILEN", "value": "a\nb"},
                    {"name": "GUT", "value": "1"}
                ]
            }]}}}
        });
        let empty = HashMap::new();
        let services = HashMap::new();
        let inputs = Inputs { namespace: "shop", workload: &workload, container: &workload["spec"]["template"]["spec"]["containers"][0], configmaps: &empty, secrets: &empty, services: &services, pods: &HashMap::new() };
        let p = plan(&inputs, "/l/files", &BTreeMap::new(), &mut |_: &str, _: &str, _: u16| 1);
        assert_eq!(p.vars.iter().map(|v| v.name.as_str()).collect::<Vec<_>>(), vec!["GUT"]);
        let reason = |name: &str| p.skipped.iter().find(|s| s.name == name).map(|s| s.reason.as_str());
        assert_eq!(reason("MIT LEERZEICHEN"), Some("der Name passt nicht in die Env-Datei"));
        assert_eq!(reason("ZEILEN"), Some("mehrzeilig, passt nicht in die Env-Datei"));
    }

    #[test]
    fn values_like_in_the_pod_are_not_adapted() {
        // Anders geschrieben, gleicher Inhalt: Leerzeichen und Reihenfolge im JSON zählen nicht.
        let workload = json!({
            "metadata": {"name": "app"},
            "spec": {"template": {"spec": {"containers": [{
                "name": "app",
                "env": [{"name": "SPRING_APPLICATION_JSON", "value": "{ \"b\": \"2\", \"a\": 1 }"}]
            }]}}}
        });
        let empty = HashMap::new();
        let services = HashMap::new();
        let inputs = Inputs { namespace: "shop", workload: &workload, container: &workload["spec"]["template"]["spec"]["containers"][0], configmaps: &empty, secrets: &empty, services: &services, pods: &HashMap::new() };
        let p = plan(&inputs, "/l/files", &BTreeMap::new(), &mut |_: &str, _: &str, _: u16| 1);
        let json = var(&p, "SPRING_APPLICATION_JSON").unwrap();
        assert_eq!(json.value, "{ \"b\": \"2\", \"a\": 1 }");
        assert!(!json.changed && json.pod_value.is_none(), "{json:?}");
    }

    fn kafka_inputs(env: Value) -> (Value, HashMap<(String, String), Value>, HashMap<(String, String), Vec<Value>>) {
        let workload = json!({
            "metadata": {"name": "billing"},
            "spec": {"template": {"spec": {"containers": [{"name": "app", "env": env}]}}}
        });
        let services = HashMap::from([
            (
                ("shop".to_string(), "kafka-bootstrap".to_string()),
                json!({"spec": {"selector": {"app": "kafka"}, "ports": [{"name": "tls", "port": 9093, "targetPort": "tls"}]}}),
            ),
            (("shop".to_string(), "kafka-ui".to_string()), json!({"spec": {"ports": [{"port": 8080}]}})),
            (("shop".to_string(), "postgres".to_string()), json!({"spec": {"ports": [{"port": 5432}]}})),
        ]);
        let broker = |i: u32| {
            json!({
                "metadata": {"name": format!("kafka-{i}")},
                "spec": {"hostname": format!("kafka-{i}"), "subdomain": "kafka-brokers", "containers": [{"name": "kafka", "ports": [{"name": "tls", "containerPort": 9443}]}]}
            })
        };
        let pods = HashMap::from([(("shop".to_string(), "kafka-bootstrap".to_string()), vec![broker(0), broker(1)])]);
        (workload, services, pods)
    }

    fn kafka_plan(workload: &Value, services: &HashMap<(String, String), Value>, pods: &HashMap<(String, String), Vec<Value>>) -> Plan {
        let empty = HashMap::new();
        let inputs = Inputs { namespace: "shop", workload, container: &workload["spec"]["template"]["spec"]["containers"][0], configmaps: &empty, secrets: &empty, services, pods };
        let mut next = 15000;
        plan(&inputs, "/l/files", &BTreeMap::new(), &mut |_: &str, _: &str, _: u16| {
            next += 1;
            next
        })
    }

    #[test]
    fn kafka_keeps_its_names_and_reaches_the_brokers() {
        let (workload, services, pods) = kafka_inputs(json!([
            {"name": "SPRING_KAFKA_BOOTSTRAP_SERVERS", "value": "kafka-bootstrap.shop.svc:9093"},
            {"name": "JAVA_TOOL_OPTIONS", "value": "-Dkafka.enabled=1 -Ddb.address=postgres:5432"},
            {"name": "UI_URL", "value": "http://kafka-ui:8080/"},
            {"name": "OTHER_BROKERS", "value": "SSL://kafka-bootstrap:9093"}
        ]));
        let p = kafka_plan(&workload, &services, &pods);
        // Der Name bleibt, auch mit Schema von Kafka; eine URL und eine andere Adresse daneben gehen auf localhost.
        let bootstrap = var(&p, "SPRING_KAFKA_BOOTSTRAP_SERVERS").unwrap();
        assert_eq!(bootstrap.value, "kafka-bootstrap.shop.svc:9093");
        assert!(!bootstrap.changed);
        assert_eq!(value(&p, "OTHER_BROKERS"), "SSL://kafka-bootstrap:9093");
        assert!(value(&p, "UI_URL").starts_with("http://localhost:"), "{}", value(&p, "UI_URL"));
        let jto = var(&p, "JAVA_TOOL_OPTIONS").unwrap();
        assert!(jto.value.contains("-Ddb.address=localhost:"), "{}", jto.value);
        // Der Agent kommt dazu; der Wert im Pod steht daneben.
        assert!(jto.value.ends_with(" -javaagent:/l/ocdeck-hosts.jar=/l/hosts.txt"), "{}", jto.value);
        assert_eq!(jto.pod_value.as_deref(), Some("-Dkafka.enabled=1 -Ddb.address=postgres:5432"));

        let hosts: Vec<(&str, u16, String)> = p.hosts.iter().map(|r| (r.host.as_str(), r.port, r.link.target())).collect();
        for want in [
            ("kafka-bootstrap.shop.svc", 9093, "service/kafka-bootstrap".to_string()),
            ("kafka-bootstrap", 9093, "service/kafka-bootstrap".to_string()),
            ("kafka-0.kafka-brokers", 9443, "pod/kafka-0".to_string()),
            ("kafka-1.kafka-brokers.shop.svc", 9443, "pod/kafka-1".to_string()),
            ("kafka-1.kafka-brokers.shop.svc.cluster.local", 9443, "pod/kafka-1".to_string()),
        ] {
            assert!(hosts.contains(&want), "{want:?} fehlt in {hosts:?}");
        }
        assert!(p.links.iter().any(|l| l.pod.as_deref() == Some("kafka-0") && l.port == 9443 && l.service == "kafka-brokers"));
        assert!(p.wants_pods.is_empty());
    }

    #[test]
    fn kafka_asks_for_the_pods_behind_the_service() {
        let (workload, services, _) = kafka_inputs(json!([{"name": "KAFKA_BROKERS", "value": "kafka-bootstrap:9093"}]));
        let p = kafka_plan(&workload, &services, &HashMap::new());
        assert!(p.wants_pods.contains(&("shop".to_string(), "kafka-bootstrap".to_string())));
        assert_eq!(p.hosts.len(), 1);
        // Im Pod gab es JAVA_TOOL_OPTIONS nicht: neu.
        let jto = var(&p, "JAVA_TOOL_OPTIONS").unwrap();
        assert!(jto.changed && jto.pod_value.is_none(), "{jto:?}");
    }

    #[test]
    fn without_kafka_there_is_no_agent() {
        let (workload, services, pods) = kafka_inputs(json!([{"name": "DB", "value": "postgres:5432"}]));
        let p = kafka_plan(&workload, &services, &pods);
        assert!(p.hosts.is_empty());
        assert!(var(&p, "JAVA_TOOL_OPTIONS").is_none());
    }

    #[test]
    fn agent_files_sit_next_to_the_copies() {
        assert_eq!(agent_paths("/x/local/app/files"), ("/x/local/app/ocdeck-hosts.jar".to_string(), "/x/local/app/hosts.txt".to_string()));
        assert_eq!(agent_paths("/x/local/app/files/"), ("/x/local/app/ocdeck-hosts.jar".to_string(), "/x/local/app/hosts.txt".to_string()));
    }

    #[test]
    fn short_paths_start_at_home() {
        let home = Path::new("/home/du");
        assert_eq!(short_path(Path::new("/home/du/.config/ocdeck/local/app/files"), Some(home)), "~/.config/ocdeck/local/app/files");
        assert_eq!(short_path(Path::new("/home/du"), Some(home)), "~");
        assert_eq!(short_path(Path::new("/home/dux/files"), Some(home)), "/home/dux/files");
        assert_eq!(short_path(Path::new("/srv/files"), None), "/srv/files");
    }

    #[test]
    fn addresses_of_services_point_to_local_forwards() {
        let p = run(&fixture(), &BTreeMap::new());
        let shipping = p.links.iter().find(|l| l.service == "shipping-api").unwrap();
        assert_eq!(shipping.port, 80);
        assert_eq!(value(&p, "SHIPPING_URL"), format!("http://localhost:{}/api", shipping.local_port));
        let ledger = p.links.iter().find(|l| l.service == "ledger").unwrap();
        assert_eq!((ledger.namespace.as_str(), ledger.port), ("payments", 8080));
        assert_eq!(value(&p, "LEDGER_URL"), format!("http://localhost:{}/v1", ledger.local_port));
        assert!(var(&p, "LEDGER_URL").unwrap().changed);
        // Ein Name ohne Adresse drumherum ist keine Adresse, eine fremde Domain auch nicht.
        assert_eq!(value(&p, "APP_NAME"), "shipping-api");
        assert_eq!(value(&p, "DOCS"), "https://shipping-api.example.com/docs");
        // Host und Port getrennt.
        let redis = p.links.iter().find(|l| l.service == "redis").unwrap();
        assert_eq!(value(&p, "REDIS_HOST"), "localhost");
        assert_eq!(value(&p, "REDIS_PORT"), redis.local_port.to_string());
        // Ein Service in einem anderen Namespace, den ocdeck noch nicht kennt, wird nachgefragt.
        assert!(p.unknown_services.contains(&("other".to_string(), "nowhere".to_string())));
        assert_eq!(value(&p, "UNKNOWN_URL"), "http://nowhere.other.svc:9000");
        // In Dateien ebenso.
        let yml = p.files.iter().find(|f| f.pod_path == "/config/application.yml").unwrap();
        assert!(String::from_utf8_lossy(&yml.content).contains(&format!("url: http://localhost:{}", shipping.local_port)));
    }

    #[test]
    fn files_from_the_pod_get_local_paths() {
        let p = run(&fixture(), &BTreeMap::new());
        let paths: Vec<&str> = p.files.iter().map(|f| f.pod_path.as_str()).collect();
        assert_eq!(paths, vec!["/config/application.yml", "/config/extra.properties", "/etc/certs/truststore.jks", "/app/extra.properties"]);
        assert!(p.files.iter().find(|f| f.pod_path.ends_with("truststore.jks")).unwrap().secret);
        let local = "/home/me/ocdeck/local/checkout-api/files";
        assert_eq!(value(&p, "TRUSTSTORE"), format!("{local}/etc/certs/truststore.jks"));
        let yml = p.files.iter().find(|f| f.pod_path == "/config/application.yml").unwrap();
        assert!(String::from_utf8_lossy(&yml.content).contains(&format!("store: {local}/etc/certs/truststore.jks")));
        // Auf /config verweist nichts; Spring soll die application.yml daraus trotzdem laden.
        assert_eq!(value(&p, "SPRING_CONFIG_ADDITIONAL_LOCATION"), format!("optional:file:{local}/config/"));
    }

    #[test]
    fn ports_of_the_app_follow_the_local_mapping() {
        let p = run(&fixture(), &BTreeMap::from([(8080, 18380), (8081, 18381)]));
        assert_eq!(value(&p, "SERVER_PORT"), "18380");
        assert_eq!(value(&p, "MANAGEMENT_SERVER_PORT"), "18381");
        let same = run(&fixture(), &BTreeMap::from([(8080, 8080)]));
        assert!(var(&same, "SERVER_PORT").is_none());
    }

    #[test]
    fn paths_are_replaced_only_as_whole_paths() {
        let mounts = vec![("/config".to_string(), true)];
        let local = |m: &str| format!("/l{m}");
        let mut seen = BTreeSet::new();
        assert_eq!(rewrite("file:/config/a.yml,/config", &mounts, &local, &mut seen), "file:/l/config/a.yml,/l/config");
        assert_eq!(rewrite("http://host/config/x /deployments/config /configs", &mounts, &local, &mut BTreeSet::new()), "http://host/config/x /deployments/config /configs");
        assert!(seen.contains("/config"));
    }

    /// Umschreiben, als gäbe es jede Datei auf dem Rechner.
    fn rewrite(s: &str, mounts: &[(String, bool)], local: &dyn Fn(&str) -> String, seen: &mut BTreeSet<String>) -> String {
        let all = |_: &str| true;
        Paths { mounts, local_of: local, available: &all }.rewrite(s, seen).0
    }

    #[test]
    fn paths_to_files_ocdeck_does_not_have_are_left_out() {
        // Ein Secret, das der Nutzer nicht lesen darf, eine Datei, die im Secret fehlt, ein relativer Pfad.
        let workload = json!({
            "metadata": {"name": "shop"},
            "spec": {"template": {"spec": {
                "containers": [{
                    "name": "app",
                    "command": ["java", "-Duser.dir=/deployments", "-Dkeystore=/etc/tls/keystore.p12", "-Dtrust=/etc/certs/trust.jks", "-jar", "app.jar"],
                    "args": ["--server.ssl.key-store=file:/etc/tls/keystore.p12", "--server.ssl.trust-store=file:/etc/certs/trust.jks"],
                    "env": [
                        {"name": "SERVER_SSL_KEY_STORE", "value": "file:/etc/tls/keystore.p12"},
                        {"name": "TRUST_MISSING", "value": "/etc/certs/fehlt.jks"},
                        {"name": "TRUST", "value": "/etc/certs/trust.jks"},
                        {"name": "CERT_DIR", "value": "/etc/certs/"},
                        {"name": "SSL_RELATIVE", "value": "file:ssl/zertifikat.p12"},
                        {"name": "SPRING_APPLICATION_JSON", "value": "{\"a.store\":\"/etc/tls/keystore.p12\",\"b.store\":\"/etc/certs/trust.jks\",\"n\":3}"}
                    ],
                    "volumeMounts": [{"name": "tls", "mountPath": "/etc/tls"}, {"name": "certs", "mountPath": "/etc/certs"}]
                }],
                "volumes": [
                    {"name": "tls", "secret": {"secretName": "tls-unlesbar"}},
                    {"name": "certs", "secret": {"secretName": "certs"}}
                ]
            }}}
        });
        let secrets = HashMap::from([("certs".to_string(), json!({"data": {"trust.jks": b64("TRUST")}}))]);
        let (configmaps, services) = (HashMap::new(), HashMap::new());
        let inputs = Inputs {
            namespace: "shop",
            workload: &workload,
            container: &workload["spec"]["template"]["spec"]["containers"][0],
            configmaps: &configmaps,
            secrets: &secrets,
            services: &services,
            pods: &HashMap::new(),
        };
        let p = plan(&inputs, "/l/files", &BTreeMap::new(), &mut |_: &str, _: &str, _: u16| 1);
        let names: Vec<&str> = p.vars.iter().map(|v| v.name.as_str()).collect();
        assert!(!names.contains(&"SERVER_SSL_KEY_STORE") && !names.contains(&"TRUST_MISSING"), "{names:?}");
        let skipped = |name: &str| p.skipped.iter().find(|s| s.name == name).map(|s| s.reason.clone()).unwrap_or_default();
        assert_eq!(skipped("SERVER_SSL_KEY_STORE"), "Datei /etc/tls/keystore.p12 fehlt auf dem Rechner", "{:?}", p.skipped);
        assert_eq!(skipped("-Dkeystore"), "Datei /etc/tls/keystore.p12 fehlt auf dem Rechner");
        assert_eq!(skipped("server.ssl.key-store"), "Datei /etc/tls/keystore.p12 fehlt auf dem Rechner");
        assert_eq!(skipped("a.store"), "Datei /etc/tls/keystore.p12 fehlt auf dem Rechner");
        assert!(p.notes.iter().any(|n| n.about == "/etc/tls" && n.text == "Secret tls-unlesbar fehlt oder ist nicht lesbar"), "{:?}", p.notes);
        assert_eq!(value(&p, "TRUST"), "/l/files/etc/certs/trust.jks");
        assert_eq!(value(&p, "CERT_DIR"), "/l/files/etc/certs/");
        assert_eq!(value(&p, "SSL_RELATIVE"), "file:ssl/zertifikat.p12", "relative Pfade bleiben, wie sie sind");
        assert_eq!(value(&p, "JAVA_TOOL_OPTIONS"), "-Dtrust=/l/files/etc/certs/trust.jks");
        assert_eq!(skipped("-Duser.dir"), "gilt nur im Pod");
        let json: Value = serde_json::from_str(value(&p, "SPRING_APPLICATION_JSON")).unwrap();
        assert_eq!(
            json,
            json!({"b.store": "/l/files/etc/certs/trust.jks", "n": 3, "server.ssl.trust-store": "file:/l/files/etc/certs/trust.jks"})
        );
    }

    #[test]
    fn classpath_resources_are_not_paths() {
        let mounts = vec![("/ssl".to_string(), true)];
        let local = |m: &str| format!("/l{m}");
        let mut seen = BTreeSet::new();
        assert_eq!(rewrite("classpath:/ssl/zertifikat.p12", &mounts, &local, &mut seen), "classpath:/ssl/zertifikat.p12");
        assert_eq!(rewrite("classpath*:/ssl/a", &mounts, &local, &mut seen), "classpath*:/ssl/a");
        assert_eq!(rewrite("http://host:80/ssl/a", &mounts, &local, &mut seen), "http://host:80/ssl/a");
        assert!(seen.is_empty());
        assert_eq!(rewrite("file:/ssl/a", &mounts, &local, &mut seen), "file:/l/ssl/a");
        assert_eq!(rewrite("optional:file:/ssl/", &mounts, &local, &mut seen), "optional:file:/l/ssl/");
        assert_eq!(rewrite("FILE:/ssl/a", &mounts, &local, &mut seen), "FILE:/l/ssl/a");
        assert_eq!(rewrite("file:///ssl/a", &mounts, &local, &mut seen), "file:///l/ssl/a");
        assert_eq!(rewrite("optional:configtree:/ssl/", &mounts, &local, &mut seen), "optional:configtree:/l/ssl/");
        assert_eq!(rewrite("-Dx=/ssl/a,/ssl/b \"/ssl/c\"", &mounts, &local, &mut seen), "-Dx=/l/ssl/a,/l/ssl/b \"/l/ssl/c\"");
    }

    #[test]
    fn config_lines_pointing_to_missing_files_are_commented_out() {
        let yml = "server:\n  ssl:\n    key-store: file:/etc/tls/keystore.p12\n    key-store-type: PKCS12\n# file:/etc/tls/alt\n";
        assert_eq!(
            comment_out(yml, &["/etc/tls/keystore.p12".to_string(), "/etc/tls/alt".to_string()]),
            "server:\n  ssl:\n    # ocdeck: Datei fehlt auf dem Rechner: key-store: file:/etc/tls/keystore.p12\n    key-store-type: PKCS12\n# file:/etc/tls/alt\n"
        );
        assert_eq!(comment_out("a=/x\r\nb=2", &["/x".to_string()]), "# ocdeck: Datei fehlt auf dem Rechner: a=/x\r\nb=2");
    }

    #[test]
    fn replaced_paths_are_not_replaced_again() {
        let mounts = vec![("/config".to_string(), true), ("/home".to_string(), true)];
        let local = |m: &str| format!("/home/me/files{m}");
        let mut seen = BTreeSet::new();
        assert_eq!(rewrite("/config/a /home/x", &mounts, &local, &mut seen), "/home/me/files/config/a /home/me/files/home/x");
    }

    #[test]
    fn paths_that_could_leave_the_folder_are_skipped() {
        assert!(safe_path("/config/application.yml"));
        for bad in ["/config/../x", "/config/..\\..\\x.bat", "C:\\x", "/a//b", "relative", "/", "/a/./b", "/c:/x"] {
            assert!(!safe_path(bad), "{bad}");
        }
        let dir = std::env::temp_dir().join(format!("ocdeck-files-{}", uuid::Uuid::new_v4().simple()));
        let files = vec![
            LocalFile { pod_path: "/ok/a.txt".into(), secret: false, content: b"a".to_vec() },
            LocalFile { pod_path: "/ok/..\\..\\b.txt".into(), secret: false, content: b"b".to_vec() },
        ];
        write_files(&dir, &files).unwrap();
        assert!(dir.join("ok/a.txt").is_file());
        assert_eq!(fs::read_dir(dir.join("ok")).unwrap().count(), 1);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn java_options_are_quoted_the_way_the_jvm_reads_them() {
        assert_eq!(quote_word("-Da=b").as_deref(), Some("-Da=b"));
        assert_eq!(quote_word("-Dname=O'Brien").as_deref(), Some("\"-Dname=O'Brien\""));
        assert_eq!(quote_word("-Dx=\"y z\"").as_deref(), Some("'-Dx=\"y z\"'"));
        assert_eq!(quote_word("-Dx=\"'"), None);
    }

    #[test]
    fn expansion_follows_kubernetes() {
        let defined = HashMap::from([("A".to_string(), "1".to_string())]);
        assert_eq!(expand("$(A)-$(B)-$$(A)-$$-$x-$(", &defined), "1-$(B)-$(A)-$-$x-$(");
    }

    #[test]
    fn words_respect_quotes() {
        assert_eq!(split_words(r#"java -Da="x y" -Db='q' --c=d"#), vec!["java", "-Da=x y", "-Db=q", "--c=d"]);
        assert_eq!(spring_arg("--server.port=8081"), Some(("server.port".into(), "8081".into())));
        assert_eq!(spring_arg("--add-opens=java.base/java.lang=ALL-UNNAMED"), None);
        assert_eq!(quantity("1500m"), Some(1.5));
        assert_eq!(quantity("2Gi"), Some(2147483648.0));
    }

    /// Liest eine Env-Datei so, wie IntelliJ es tut.
    fn parse_env_file(text: &str) -> BTreeMap<String, String> {
        let mut map = BTreeMap::new();
        for line in text.lines() {
            if line.trim_start().starts_with('#') {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else { continue };
            let v = v.trim();
            let v = v.strip_prefix('"').and_then(|v| v.strip_suffix('"')).unwrap_or(v);
            map.insert(k.trim().to_string(), v.to_string());
        }
        map
    }

    #[test]
    fn the_env_file_reads_back_like_intellij_reads_it() {
        let vars = vec![
            Var { name: "A".into(), value: "x # y".into(), source: String::new(), secret: false, changed: false, pod_value: None },
            Var { name: "B".into(), value: "\"quoted\"".into(), source: String::new(), secret: false, changed: false, pod_value: None },
            Var { name: "C".into(), value: String::new(), source: String::new(), secret: false, changed: false, pod_value: None },
            Var { name: "D".into(), value: "zwei\nzeilen".into(), source: String::new(), secret: false, changed: false, pod_value: None },
        ];
        let text = env_file("ocdeck: a=b\nzweite Zeile", &vars);
        assert!(text.starts_with("# ocdeck: a:b\n# zweite Zeile\n"));
        let back = parse_env_file(&text);
        assert_eq!(back.get("A").map(String::as_str), Some("x # y"));
        assert_eq!(back.get("B").map(String::as_str), Some("\"quoted\""));
        assert_eq!(back.get("C").map(String::as_str), Some(""));
        assert!(!back.contains_key("D"));
    }

    #[test]
    fn needed_sources_are_listed() {
        let f = fixture();
        let container = &f.workload["spec"]["template"]["spec"]["containers"][0];
        let (cms, secrets) = sources(&f.workload, container);
        assert_eq!(cms.into_iter().collect::<Vec<_>>(), vec!["checkout-config", "checkout-files", "missing-optional"]);
        assert_eq!(secrets.into_iter().collect::<Vec<_>>(), vec!["certs", "checkout-secrets", "db"]);
    }
}
