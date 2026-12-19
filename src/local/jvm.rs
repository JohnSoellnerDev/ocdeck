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
#[path = "../../tests/unit/local/jvm.tests.rs"]
mod tests;

#[cfg(test)]
#[path = "../../tests/property/local/jvm.proptests.rs"]
mod proptests;
