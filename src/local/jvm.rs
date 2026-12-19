//! The JVM options and the Spring arguments from the pod.

use serde_json::{Map, Value};

use super::{paths::missing_file, pod::expand, Draft, RunPaths};
use crate::{disk, kube::list};

/// Variables that every JVM reads on its own.
pub const JVM_VARS: &[&str] = &["JAVA_TOOL_OPTIONS", "JDK_JAVA_OPTIONS", "_JAVA_OPTIONS"];
/// Variables that `jvm_options` and `spring_json` take over along with their paths. `var_paths`
/// leaves them out.
pub(super) const OWN_PATHS: &[&str] = &["JAVA_TOOL_OPTIONS", "SPRING_APPLICATION_JSON"];
/// Variables that start scripts pass to the JVM. ocdeck takes the `-D` options from them too.
const SCRIPT_VARS: &[&str] = &["JAVA_OPTS", "JAVA_OPTIONS", "JAVA_OPTS_APPEND"];
/// JVM options that start with `--`. They are not Spring properties.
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
/// System properties that are only right in the pod. On the machine they would bend relative paths, for example.
const POD_ONLY_PROPS: &[&str] = &["user.dir", "user.home", "java.io.tmpdir"];

/// A word from the JVM options, the command or the arguments of the pod.
pub(super) struct Word {
    text: String,
    /// It comes from a value that contains a secret.
    secret: bool,
}

impl Draft<'_> {
    /// JVM options and Spring arguments from variables, command and arguments, word by word.
    pub(super) fn option_words(&self) -> Vec<Word> {
        let words_of = |s: &str, secret: bool| split_words(s).into_iter().map(move |text| Word { text, secret });
        let mut words: Vec<Word> = Vec::new();
        for v in JVM_VARS.iter().chain(SCRIPT_VARS).filter_map(|name| self.in_pod.get(*name)) {
            words.extend(words_of(&v.value, v.secret));
        }
        let container = self.inputs.container;
        for part in list(container, "/command").chain(list(container, "/args")).filter_map(Value::as_str) {
            let (text, secret) = expand(part, &self.in_pod);
            // In `sh -c "java … --a=b"`, an argument with spaces is a script.
            if text.contains(char::is_whitespace) {
                words.extend(words_of(&text, secret));
            } else {
                words.push(Word { text, secret });
            }
        }
        words
    }

    /// JVM options from the pod. Their `-D` options go into `JAVA_TOOL_OPTIONS`, with the paths
    /// on the machine. The JVM variables are dropped, because the rest (memory, agents, GC) only
    /// applies in the pod. The same goes for properties that only apply in the pod.
    pub(super) fn jvm_options(&mut self, words: &[Word]) {
        let is_system = |w: &str| w.starts_with("-D") && w.len() > 2;
        let removed: Vec<_> = JVM_VARS.iter().filter_map(|name| self.vars.remove(*name)).collect();
        let mut quoted: Vec<String> = Vec::new();
        let mut secret = false;
        for word in words.iter().filter(|w| is_system(&w.text)) {
            let key = word.text[2..].split('=').next().unwrap_or_default();
            let option = format!("-D{key}");
            if POD_ONLY_PROPS.contains(&key) {
                self.report.skip(option, "only applies in the pod");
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
                None => self.report.skip(option, "has both single and double quotes"),
            }
        }
        if !quoted.is_empty() {
            self.set("JAVA_TOOL_OPTIONS", quoted.join(" "), "-D options from the pod").secret |= secret;
        }
        // JAVA_TOOL_OPTIONS itself shows the value in the pod next to it. The others say where their rest went.
        for v in removed {
            if v.name == "JAVA_TOOL_OPTIONS" && !quoted.is_empty() {
                continue;
            }
            let moved = !quoted.is_empty() && split_words(&v.value).iter().any(|w| is_system(w));
            let reason = if moved {
                "the -D options moved to JAVA_TOOL_OPTIONS and the rest only applies in the pod"
            } else {
                "JVM options only apply in the pod"
            };
            self.report.skip(v.name, reason);
        }
    }

    /// Spring properties from `SPRING_APPLICATION_JSON` and the arguments, value by value with the
    /// paths on the machine. Without arguments, JSON that can't be read stays as it is. Spring
    /// doesn't start with it anyway.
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
        // Only write it again if the content changes. Spaces or the order of the keys in the pod
        // are not a change.
        let json = Value::Object(json);
        let same = existing.as_deref().and_then(|e| serde_json::from_str::<Value>(e).ok()).is_some_and(|e| e == json);
        if !same {
            self.set("SPRING_APPLICATION_JSON", json.to_string(), "Program arguments of the pod").secret |= secret;
        }
    }

    /// ocdeck's agent resolves the Kafka names (see `hosts.rs`). The JVM loads it through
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
        self.set("JAVA_TOOL_OPTIONS", value, "Agent for Kafka");
    }
}

/// Splits a command line into words, with single and double quotes.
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

/// A word for `JAVA_TOOL_OPTIONS`. The JVM knows single and double quotes there, but no escapes.
/// `None` means the word has both kinds and can't be written.
fn quote_word(w: &str) -> Option<String> {
    let needs = w.contains(char::is_whitespace) || w.contains(['"', '\'']);
    match (needs, w.contains('"'), w.contains('\'')) {
        (false, _, _) => Some(w.to_string()),
        (true, false, _) => Some(format!("\"{w}\"")),
        (true, true, false) => Some(format!("'{w}'")),
        (true, true, true) => None,
    }
}

/// `--name=value` as a Spring property, but not JVM options like `--add-opens=…`.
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
        // The value in the pod is next to it, with everything that only applies there.
        let tool = var(&p, "JAVA_TOOL_OPTIONS").unwrap();
        assert!(tool.changed && tool.origin == Origin::Workload, "{tool:?}");
        assert_eq!(tool.pod_value.as_deref(), Some("-Xmx400m -Dfrom.tool=\"a b\" -javaagent:/agent.jar"));
        assert_eq!(skipped(&p, "JAVA_TOOL_OPTIONS"), None);
        let json: Value = serde_json::from_str(value(&p, "SPRING_APPLICATION_JSON")).unwrap();
        assert_eq!(json, json!({"spring.profiles.active": "dev"}));
    }

    #[test]
    fn java_tool_options_keep_their_origin_and_stay_secret() {
        let mut workload =
            with_env(json!([{"name": "JAVA_TOOL_OPTIONS", "valueFrom": {"secretKeyRef": {"name": "jvm", "key": "options"}}}]));
        let container = &mut workload["spec"]["template"]["spec"]["containers"][0];
        container["command"] = json!(["java", "-Dplain=1", "-jar", "app.jar"]);
        container["args"] = json!(["--server.port=8081"]);
        let secrets = HashMap::from([("jvm".to_string(), json!({"data": {"options": b64("-Xmx1g")}}))]);
        let p = plan_of(&workload, &secrets);
        let tool = var(&p, "JAVA_TOOL_OPTIONS").unwrap();
        assert_eq!((tool.value.as_str(), tool.pod_value.as_deref()), ("-Dplain=1", Some("-Xmx1g")));
        assert_eq!(tool.origin, Origin::Secret { name: "jvm".into() });
        assert_secrets_hidden(&p, &secrets);
        // What doesn't come from the secret stays visible.
        assert!(!var(&p, "SPRING_APPLICATION_JSON").unwrap().secret);
    }

    #[test]
    fn an_option_from_a_secret_that_is_left_out_hides_nothing() {
        // The file behind the path from the secret can't be read. The options with it are dropped.
        let mut workload = with_env(json!([{"name": "STORE", "valueFrom": {"secretKeyRef": {"name": "env", "key": "store"}}}]));
        let spec = &mut workload["spec"]["template"]["spec"];
        spec["containers"][0]["command"] = json!(["java", "-Dstore=$(STORE)", "-Dplain=1", "-jar", "app.jar"]);
        spec["containers"][0]["args"] = json!(["--server.ssl.key-store=$(STORE)", "--server.port=8443"]);
        spec["containers"][0]["volumeMounts"] = json!([{"name": "tls", "mountPath": "/etc/tls"}]);
        spec["volumes"] = json!([{"name": "tls", "secret": {"secretName": "unreadable"}}]);
        let secrets = HashMap::from([("env".to_string(), json!({"data": {"store": b64("/etc/tls/secret.jks")}}))]);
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
        assert!(built.changed && built.pod_value.is_none(), "the pod had no JAVA_TOOL_OPTIONS: {built:?}");
        assert_eq!(skipped(&p, "_JAVA_OPTIONS"), Some("the -D options moved to JAVA_TOOL_OPTIONS and the rest only applies in the pod"));
        assert_eq!(skipped(&p, "JDK_JAVA_OPTIONS"), Some("JVM options only apply in the pod"));
    }

    #[test]
    fn spring_json_that_does_not_parse_stays_as_it_is() {
        // The path is under a mount. `var_paths` would rewrite it.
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

#[cfg(test)]
mod proptests {
    use proptest::prelude::*;

    use super::*;

    proptest! {
        /// Words written for `JAVA_TOOL_OPTIONS` read back as the same words. The JVM reads quotes
        /// there the way `split_words` does, as long as there is no backslash.
        #[test]
        fn quoted_words_read_back_the_same(words in prop::collection::vec("[^\\\\]{1,12}", 1..5)) {
            let quoted: Option<Vec<String>> = words.iter().map(|w| quote_word(w)).collect();
            if let Some(quoted) = quoted {
                prop_assert_eq!(split_words(&quoted.join(" ")), words);
            }
        }

        #[test]
        fn any_command_line_can_be_split(s in any::<String>()) {
            let _ = split_words(&s);
        }
    }
}
