//! Die Optionen der JVM und die Spring-Argumente aus dem Pod.

use serde_json::{Map, Value};

use super::{paths::missing_file, pod::expand, Draft, RunPaths};
use crate::{disk, kube::list};

/// Variablen, die jede JVM selbst liest.
pub const JVM_VARS: &[&str] = &["JAVA_TOOL_OPTIONS", "JDK_JAVA_OPTIONS", "_JAVA_OPTIONS"];
/// Variablen, die `jvm_options` und `spring_json` samt ihren Pfaden übernehmen; `var_paths` lässt
/// sie aus.
pub(super) const OWN_PATHS: &[&str] = &["JAVA_TOOL_OPTIONS", "SPRING_APPLICATION_JSON"];
/// Variablen, die Startskripte an die JVM geben. Auch aus ihnen nimmt ocdeck die `-D`-Optionen.
const SCRIPT_VARS: &[&str] = &["JAVA_OPTS", "JAVA_OPTIONS", "JAVA_OPTS_APPEND"];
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

/// Ein Wort aus den Optionen der JVM, dem Befehl oder den Argumenten des Pods.
pub(super) struct Word {
    text: String,
    /// Es stammt aus einem Wert, in dem ein Secret steckt.
    secret: bool,
}

impl Draft<'_> {
    /// Optionen der JVM und Spring-Argumente aus Variablen, Befehl und Argumenten, Wort für Wort.
    pub(super) fn option_words(&self) -> Vec<Word> {
        let words_of = |s: &str, secret: bool| split_words(s).into_iter().map(move |text| Word { text, secret });
        let mut words: Vec<Word> = Vec::new();
        for v in JVM_VARS.iter().chain(SCRIPT_VARS).filter_map(|name| self.in_pod.get(*name)) {
            words.extend(words_of(&v.value, v.secret));
        }
        let container = self.inputs.container;
        for part in list(container, "/command").chain(list(container, "/args")).filter_map(Value::as_str) {
            let (text, secret) = expand(part, &self.in_pod);
            // `sh -c "java … --a=b"`: Ein Argument mit Leerzeichen ist ein Skript.
            if text.contains(char::is_whitespace) {
                words.extend(words_of(&text, secret));
            } else {
                words.push(Word { text, secret });
            }
        }
        words
    }

    /// Optionen der JVM aus dem Pod: Ihre `-D`-Optionen landen in `JAVA_TOOL_OPTIONS`, mit den Pfaden
    /// auf dem Rechner. Die Variablen der JVM fallen weg, denn der Rest (Speicher, Agenten, GC) gilt
    /// nur im Pod; ebenso Properties, die nur im Pod gelten.
    pub(super) fn jvm_options(&mut self, words: &[Word]) {
        let is_system = |w: &str| w.starts_with("-D") && w.len() > 2;
        let removed: Vec<_> = JVM_VARS.iter().filter_map(|name| self.vars.remove(*name)).collect();
        let mut quoted: Vec<String> = Vec::new();
        let mut secret = false;
        for word in words.iter().filter(|w| is_system(&w.text)) {
            let key = word.text[2..].split('=').next().unwrap_or_default();
            let option = format!("-D{key}");
            if POD_ONLY_PROPS.contains(&key) {
                self.report.skip(option, "gilt nur im Pod");
                continue;
            }
            let (w, missing) = self.copies.rewrite(&word.text);
            if let Some(path) = missing.first() {
                self.report.skip(option, missing_file(path, word.secret));
                continue;
            }
            match quote_word(&w) {
                Some(q) => {
                    quoted.push(q);
                    secret |= word.secret;
                }
                None => self.report.skip(option, "einfache und doppelte Anführungszeichen zugleich"),
            }
        }
        if !quoted.is_empty() {
            self.set("JAVA_TOOL_OPTIONS", quoted.join(" "), "-D-Optionen aus dem Pod").secret |= secret;
        }
        // JAVA_TOOL_OPTIONS selbst zeigt den Wert im Pod daneben; die anderen sagen, wo ihr Rest bleibt.
        for v in removed {
            if v.name == "JAVA_TOOL_OPTIONS" && !quoted.is_empty() {
                continue;
            }
            let moved = !quoted.is_empty() && split_words(&v.value).iter().any(|w| is_system(w));
            let reason = if moved { "die -D-Optionen stehen in JAVA_TOOL_OPTIONS, der Rest gilt nur im Pod" } else { "JVM-Optionen gelten nur im Pod" };
            self.report.skip(v.name, reason);
        }
    }

    /// Spring-Properties aus `SPRING_APPLICATION_JSON` und den Argumenten, Wert für Wert mit den
    /// Pfaden auf dem Rechner. Ohne Argumente bleibt ein JSON, das sich nicht lesen lässt, wie es ist;
    /// damit startet Spring ohnehin nicht.
    pub(super) fn spring_json(&mut self, words: &[Word]) {
        let spring: Vec<(String, String, bool)> = words.iter().filter_map(|w| spring_arg(&w.text).map(|(k, v)| (k, v, w.secret))).collect();
        let (existing, existing_secret) = match self.vars.get("SPRING_APPLICATION_JSON") {
            Some(v) => (Some(v.value.clone()), v.secret),
            None => (None, false),
        };
        let parsed = existing.as_deref().map(serde_json::from_str::<Map<String, Value>>);
        if spring.is_empty() && !matches!(parsed, Some(Ok(_))) {
            return;
        }
        let mut json = Map::new();
        let entries = match parsed {
            Some(Ok(map)) => map.into_iter().map(|(k, v)| (k, v, existing_secret)).collect::<Vec<_>>(),
            _ => Vec::new(),
        };
        let args = spring.into_iter().map(|(k, v, secret)| (k, Value::String(v), secret));
        let mut secret = false;
        for (k, v, from_secret) in entries.into_iter().chain(args) {
            let v = match v {
                Value::String(text) => {
                    let (text, missing) = self.copies.rewrite(&text);
                    if let Some(path) = missing.first() {
                        json.remove(&k);
                        self.report.skip(k, missing_file(path, from_secret));
                        continue;
                    }
                    Value::String(text)
                }
                other => other,
            };
            json.insert(k, v);
            secret |= from_secret;
        }
        // Nur neu schreiben, wenn sich der Inhalt ändert: Leerzeichen oder die Reihenfolge der Schlüssel
        // im Pod sind keine Anpassung.
        let json = Value::Object(json);
        let same = existing.as_deref().and_then(|e| serde_json::from_str::<Value>(e).ok()).is_some_and(|e| e == json);
        if !same {
            self.set("SPRING_APPLICATION_JSON", json.to_string(), "Programm-Argumente des Pods").secret |= secret;
        }
    }

    /// Die Namen von Kafka löst der Agent von ocdeck auf (siehe `hosts.rs`); die JVM lädt ihn über
    /// `JAVA_TOOL_OPTIONS`.
    pub(super) fn kafka_agent(&mut self, run_paths: &RunPaths) {
        if self.forwards.hosts.is_empty() {
            return;
        }
        let option = format!("-javaagent:{}={}", disk::slash_path(&run_paths.agent_jar()), disk::slash_path(&run_paths.hosts_list()));
        let word = quote_word(&option).unwrap_or(option);
        let value = match self.vars.get("JAVA_TOOL_OPTIONS") {
            Some(v) if !v.value.is_empty() => format!("{} {word}", v.value),
            _ => word,
        };
        self.set("JAVA_TOOL_OPTIONS", value, "Agent für Kafka");
    }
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

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, HashMap};

    use serde_json::json;

    use super::*;
    use crate::local::{
        tests::{assert_secrets_hidden, b64, fixture, plan_of, run, skipped, value, var, with_env},
        Origin,
    };

    #[test]
    fn java_options_keep_only_system_properties_and_arguments_go_to_spring() {
        let p = run(&fixture(), &BTreeMap::new());
        assert_eq!(value(&p, "JAVA_TOOL_OPTIONS"), "\"-Dfrom.tool=a b\" -Dfrom.command=1");
        // Der Wert im Pod steht daneben, mit allem, was nur dort gilt.
        let tool = var(&p, "JAVA_TOOL_OPTIONS").unwrap();
        assert!(tool.changed && tool.origin == Origin::Workload, "{tool:?}");
        assert_eq!(tool.pod_value.as_deref(), Some("-Xmx400m -Dfrom.tool=\"a b\" -javaagent:/agent.jar"));
        assert_eq!(skipped(&p, "JAVA_TOOL_OPTIONS"), None);
        let json: Value = serde_json::from_str(value(&p, "SPRING_APPLICATION_JSON")).unwrap();
        assert_eq!(json, json!({"spring.profiles.active": "dev"}));
    }

    #[test]
    fn java_tool_options_keep_their_origin_and_stay_secret() {
        let mut workload = with_env(json!([{"name": "JAVA_TOOL_OPTIONS", "valueFrom": {"secretKeyRef": {"name": "jvm", "key": "options"}}}]));
        let container = &mut workload["spec"]["template"]["spec"]["containers"][0];
        container["command"] = json!(["java", "-Dplain=1", "-jar", "app.jar"]);
        container["args"] = json!(["--server.port=8081"]);
        let secrets = HashMap::from([("jvm".to_string(), json!({"data": {"options": b64("-Xmx1g")}}))]);
        let p = plan_of(&workload, &secrets);
        let tool = var(&p, "JAVA_TOOL_OPTIONS").unwrap();
        assert_eq!((tool.value.as_str(), tool.pod_value.as_deref()), ("-Dplain=1", Some("-Xmx1g")));
        assert_eq!(tool.origin, Origin::Secret { name: "jvm".into() });
        assert_secrets_hidden(&p, &secrets);
        // Was nicht aus dem Secret kommt, bleibt offen.
        assert!(!var(&p, "SPRING_APPLICATION_JSON").unwrap().secret);
    }

    #[test]
    fn an_option_from_a_secret_that_is_left_out_hides_nothing() {
        // Die Datei hinter dem Pfad aus dem Secret ist nicht lesbar; die Optionen damit fallen weg.
        let mut workload = with_env(json!([{"name": "STORE", "valueFrom": {"secretKeyRef": {"name": "env", "key": "store"}}}]));
        let spec = &mut workload["spec"]["template"]["spec"];
        spec["containers"][0]["command"] = json!(["java", "-Dstore=$(STORE)", "-Dplain=1", "-jar", "app.jar"]);
        spec["containers"][0]["args"] = json!(["--server.ssl.key-store=$(STORE)", "--server.port=8443"]);
        spec["containers"][0]["volumeMounts"] = json!([{"name": "tls", "mountPath": "/etc/tls"}]);
        spec["volumes"] = json!([{"name": "tls", "secret": {"secretName": "unlesbar"}}]);
        let secrets = HashMap::from([("env".to_string(), json!({"data": {"store": b64("/etc/tls/geheim.jks")}}))]);
        let p = plan_of(&workload, &secrets);
        assert_eq!(value(&p, "JAVA_TOOL_OPTIONS"), "-Dplain=1");
        assert_eq!(value(&p, "SPRING_APPLICATION_JSON"), r#"{"server.port":"8443"}"#);
        assert!(!var(&p, "JAVA_TOOL_OPTIONS").unwrap().secret && !var(&p, "SPRING_APPLICATION_JSON").unwrap().secret);
        assert_secrets_hidden(&p, &secrets);
    }

    #[test]
    fn other_java_option_variables_say_where_their_options_went() {
        let env = json!([
            {"name": "_JAVA_OPTIONS", "value": "-Xmx1g -Dfrom.opts=1"},
            {"name": "JDK_JAVA_OPTIONS", "value": "-Xss1m"}
        ]);
        let p = plan_of(&with_env(env), &HashMap::new());
        assert_eq!(value(&p, "JAVA_TOOL_OPTIONS"), "-Dfrom.opts=1");
        let built = var(&p, "JAVA_TOOL_OPTIONS").unwrap();
        assert!(built.changed && built.pod_value.is_none(), "im Pod gab es JAVA_TOOL_OPTIONS nicht: {built:?}");
        assert_eq!(skipped(&p, "_JAVA_OPTIONS"), Some("die -D-Optionen stehen in JAVA_TOOL_OPTIONS, der Rest gilt nur im Pod"));
        assert_eq!(skipped(&p, "JDK_JAVA_OPTIONS"), Some("JVM-Optionen gelten nur im Pod"));
    }

    #[test]
    fn spring_json_that_does_not_parse_stays_as_it_is() {
        // Der Pfad liegt unter einem Mount; `var_paths` schriebe ihn um.
        let raw = r#"{"ssl.key": "/certs/key.pem""#;
        let mut workload = with_env(json!([{"name": "SPRING_APPLICATION_JSON", "value": raw}]));
        workload["spec"]["template"]["spec"]["containers"][0]["volumeMounts"] = json!([{"name": "certs", "mountPath": "/certs"}]);
        workload["spec"]["template"]["spec"]["volumes"] = json!([{"name": "certs", "secret": {"secretName": "certs"}}]);
        let secrets = HashMap::from([("certs".to_string(), json!({"data": {"key.pem": b64("KEY")}}))]);
        let p = plan_of(&workload, &secrets);
        let json = var(&p, "SPRING_APPLICATION_JSON").unwrap();
        assert_eq!(json.value, raw);
        assert!(!json.changed);
    }

    #[test]
    fn java_options_are_quoted_the_way_the_jvm_reads_them() {
        assert_eq!(quote_word("-Da=b").as_deref(), Some("-Da=b"));
        assert_eq!(quote_word("-Dname=O'Brien").as_deref(), Some("\"-Dname=O'Brien\""));
        assert_eq!(quote_word("-Dx=\"y z\"").as_deref(), Some("'-Dx=\"y z\"'"));
        assert_eq!(quote_word("-Dx=\"'"), None);
    }

    #[test]
    fn words_respect_quotes() {
        assert_eq!(split_words(r#"java -Da="x y" -Db='q' --c=d"#), vec!["java", "-Da=x y", "-Db=q", "--c=d"]);
        assert_eq!(spring_arg("--server.port=8081"), Some(("server.port".into(), "8081".into())));
        assert_eq!(spring_arg("--add-opens=java.base/java.lang=ALL-UNNAMED"), None);
    }
}
