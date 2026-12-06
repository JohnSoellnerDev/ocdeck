//! Pfade im Pod und ihre Kopien auf dem Rechner, dazu wo ein lokaler Start seine Dateien ablegt.

use std::{
    collections::BTreeSet,
    fs, io,
    path::{Path, PathBuf},
};

use super::{jvm::OWN_PATHS, Draft, LocalFile};
use crate::{disk, Error};

/// Endungen von Dateien, in denen ocdeck Adressen und Pfade umschreibt.
const TEXT_FILES: &[&str] = &["properties", "yml", "yaml", "json", "xml", "conf", "cfg", "ini", "env", "txt", "toml"];
/// Größere Dateien schreibt ocdeck nicht um.
const MAX_REWRITE: usize = 1 << 20;

/// Wo ein lokaler Start auf dem Rechner liegt: die Env-Datei `local/<id>.env` und daneben der
/// eigene Ordner `local/<id>/` mit den Kopien der Dateien aus dem Pod und dem Agenten für Kafka.
/// Dort legt auch das Umleiten seine Zwischendateien ab.
pub struct RunPaths {
    /// Die Env-Datei, die IntelliJ beim Start liest.
    pub env_file: PathBuf,
    pub dir: PathBuf,
}

impl RunPaths {
    pub fn new(config_dir: &Path, id: &str) -> Self {
        let local = config_dir.join("local");
        RunPaths { env_file: local.join(format!("{id}.env")), dir: local.join(id) }
    }

    /// Die Kopien der Dateien aus dem Pod, unter ihrem Pfad im Pod.
    pub fn files(&self) -> PathBuf {
        self.dir.join("files")
    }

    /// Der Agent, der in der lokalen App die Namen von Kafka auflöst (siehe `hosts.rs`).
    pub fn agent_jar(&self) -> PathBuf {
        self.dir.join("ocdeck-hosts.jar")
    }

    /// Die Namen für den Agenten und wohin sie zeigen.
    pub fn hosts_list(&self) -> PathBuf {
        self.dir.join("hosts.txt")
    }

    /// Schreibt die Dateien aus dem Pod unter `files`; was dort vorher lag, verschwindet.
    pub fn write_files(&self, files: &[LocalFile]) -> Result<(), Error> {
        let dir = self.files();
        let failed = |e: io::Error| Error::io(format!("{} lässt sich nicht neu anlegen: {e}", dir.display()));
        if dir.exists() {
            fs::remove_dir_all(&dir).map_err(failed)?;
        }
        fs::create_dir_all(&dir).map_err(failed)?;
        for f in files.iter().filter(|f| safe_path(&f.pod_path)) {
            disk::write_private(&dir.join(f.pod_path.trim_start_matches('/')), &f.content)?;
        }
        Ok(())
    }

    /// Entfernt Env-Datei und Ordner.
    pub fn remove(&self) {
        let _ = fs::remove_file(&self.env_file);
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// Wo im Container eine ConfigMap oder ein Secret eingebunden ist: ein Ordner oder, mit `subPath`,
/// eine einzelne Datei.
pub(super) struct Mount {
    pub(super) path: String,
    pub(super) dir: bool,
}

/// Die Kopien der Dateien aus dem Pod: Pfade unter den Mounts zeigen auf sie, wenn es die Datei
/// auf dem Rechner gibt.
pub(super) struct Copies {
    /// Der Ordner der Kopien, ohne `/` am Ende.
    dir: String,
    /// Längere zuerst, damit `/config/certs` vor `/config` umgeschrieben wird.
    mounts: Vec<Mount>,
    /// Die Pfade der kopierten Dateien im Pod.
    copied: Vec<String>,
    /// Die Mounts, auf die ein umgeschriebener Pfad zeigt.
    referenced: BTreeSet<String>,
}

impl Copies {
    pub(super) fn new(dir: &str, mut mounts: Vec<Mount>, files: &[LocalFile]) -> Self {
        mounts.sort_by(|a, b| b.path.len().cmp(&a.path.len()).then(a.path.cmp(&b.path)));
        let copied = files.iter().map(|f| f.pod_path.clone()).collect();
        Copies { dir: dir.trim_end_matches('/').to_string(), mounts, copied, referenced: BTreeSet::new() }
    }

    /// Die Kopie eines Pfads im Pod.
    fn local_of(&self, pod_path: &str) -> String {
        format!("{}{pod_path}", self.dir)
    }

    /// Gibt es den Pfad (Datei oder Ordner mit Dateien) auf dem Rechner?
    fn available(&self, path: &str) -> bool {
        let path = path.trim_end_matches('/');
        self.copied.iter().any(|f| f == path || f.strip_prefix(path).is_some_and(|rest| rest.starts_with('/')))
    }

    /// Ersetzt Pfade unter den Mounts durch die Kopien und merkt sich, welche Mounts vorkamen.
    /// Pfade, deren Datei es auf dem Rechner nicht gibt, bleiben stehen und kommen als zweiter Wert zurück.
    /// Ein Durchgang: Was schon ersetzt ist, wird nicht noch einmal ersetzt (etwa bei einem Mount
    /// `/home`, unter dem auch der Ordner der Kopien liegt). Relative Pfade fasst ocdeck nicht an.
    pub(super) fn rewrite(&mut self, s: &str) -> (String, Vec<String>) {
        let mut out = String::with_capacity(s.len());
        let mut missing = Vec::new();
        let mut i = 0;
        while i < s.len() {
            let hit = path_may_start(&s[..i])
                .then(|| {
                    self.mounts.iter().find(|m| {
                        s[i..].starts_with(m.path.as_str())
                            && s[i + m.path.len()..].chars().next().is_none_or(|n| n == '/' || !(n.is_ascii_alphanumeric() || "._-".contains(n)))
                    })
                })
                .flatten();
            let Some(mount) = hit else {
                let c = s[i..].chars().next().unwrap_or(' ');
                out.push(c);
                i += c.len_utf8();
                continue;
            };
            let end = s[i..].find(ends_path).map_or(s.len(), |n| i + n);
            let path = &s[i..end];
            if self.available(path) {
                out.push_str(&self.local_of(&mount.path));
                i += mount.path.len();
                self.referenced.insert(mount.path.clone());
            } else {
                missing.push(path.to_string());
                out.push_str(path);
                i = end;
            }
        }
        (out, missing)
    }
}

impl Draft<'_> {
    /// Pfade in den Variablen. Zeigt eine auf eine Datei, die ocdeck nicht hat (etwa aus einem
    /// Secret, das der Nutzer nicht lesen darf), fällt sie weg: Dann gilt die Konfiguration der App.
    pub(super) fn var_paths(&mut self) {
        self.vars.retain(|name, v| {
            if OWN_PATHS.contains(&name.as_str()) {
                return true;
            }
            let (out, missing) = self.copies.rewrite(&v.value);
            match missing.first() {
                Some(path) => {
                    self.report.skip(name.clone(), missing_file(path, v.secret));
                    false
                }
                None => {
                    v.value = out;
                    true
                }
            }
        });
    }

    /// Pfade in den Dateien selbst. In einer Spring-Konfiguration wird eine Zeile, deren Datei es auf
    /// dem Rechner nicht gibt, auskommentiert: Sonst überdeckte sie den Wert aus den Ressourcen der App.
    pub(super) fn file_paths(&mut self) {
        for f in self.files.iter_mut() {
            let Some(text) = rewritable(&f.pod_path, &f.content) else { continue };
            let (mut out, missing) = self.copies.rewrite(&text);
            let config = matches!(extension(&f.pod_path), "properties" | "yml" | "yaml");
            if config && !missing.is_empty() {
                out = comment_out(&out, &missing);
            }
            // Die Pfade aus einer Datei aus einem Secret nennt der Hinweis nicht.
            if f.secret && !missing.is_empty() {
                let note = if config { "Zeilen mit Dateien, die auf dem Rechner fehlen, sind auskommentiert" } else { "verweist auf Dateien, die auf dem Rechner fehlen" };
                self.report.note(f.pod_path.clone(), note);
            } else {
                for path in &missing {
                    let note = if config { format!("Zeile mit {path} auskommentiert, die Datei fehlt auf dem Rechner") } else { format!("verweist auf {path}, das auf dem Rechner fehlt") };
                    self.report.note(f.pod_path.clone(), note);
                }
            }
            if out != text {
                f.content = out.into_bytes();
            }
        }
    }

    /// Eingebundene application.yml/.properties, auf die nichts verweist: Spring soll sie laden.
    pub(super) fn spring_locations(&mut self) {
        let mut locations: Vec<String> = Vec::new();
        for mount in self.copies.mounts.iter().filter(|m| !self.copies.referenced.contains(&m.path)) {
            if !self.files.iter().any(|f| f.pod_path.starts_with(mount.path.as_str()) && is_spring_config(&f.pod_path)) {
                continue;
            }
            let local = self.copies.local_of(&mount.path);
            locations.push(if mount.dir { format!("optional:file:{local}/") } else { format!("optional:file:{local}") });
            self.report.note("SPRING_CONFIG_ADDITIONAL_LOCATION", format!("lädt die Spring-Konfiguration aus {}", mount.path));
        }
        if locations.is_empty() {
            return;
        }
        let existing = self.vars.get("SPRING_CONFIG_ADDITIONAL_LOCATION").map(|v| v.value.clone()).filter(|v| !v.is_empty());
        let value = existing.into_iter().chain(locations).collect::<Vec<_>>().join(",");
        self.set("SPRING_CONFIG_ADDITIONAL_LOCATION", value, "Dateien aus dem Pod");
    }
}

/// Warum ocdeck etwas mit `path` nicht übernimmt; ein Pfad aus einem Secret bleibt ungenannt.
pub(super) fn missing_file(path: &str, secret: bool) -> String {
    if secret {
        "eine Datei daraus fehlt auf dem Rechner".to_string()
    } else {
        format!("Datei {path} fehlt auf dem Rechner")
    }
}

/// Ein absoluter Pfad im Pod, der unter dem Datei-Ordner bleibt, auch auf Windows: ohne `..`,
/// ohne leere Teile, ohne `\\` und `:`.
pub(super) fn safe_path(path: &str) -> bool {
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
pub(super) fn rewritable(path: &str, content: &[u8]) -> Option<String> {
    (content.len() <= MAX_REWRITE && TEXT_FILES.contains(&extension(path))).then(|| String::from_utf8(content.to_vec()).ok()).flatten()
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

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, HashMap};

    use serde_json::{json, Value};

    use super::*;
    use crate::{
        disk::TempDir,
        local::tests::{b64, fixture, plan_of, run, skipped, value, FILES},
    };

    /// Kopien unter `dir` von den Dateien `copied`, eingebunden in den Ordnern `mounts`.
    fn copies(dir: &str, mounts: &[&str], copied: &[&str]) -> Copies {
        let files: Vec<LocalFile> = copied.iter().map(|p| LocalFile { pod_path: p.to_string(), secret: false, content: Vec::new() }).collect();
        Copies::new(dir, mounts.iter().map(|m| Mount { path: m.to_string(), dir: true }).collect(), &files)
    }

    #[test]
    fn files_from_the_pod_get_local_paths() {
        let p = run(&fixture(), &BTreeMap::new());
        let paths: Vec<&str> = p.files.iter().map(|f| f.pod_path.as_str()).collect();
        assert_eq!(paths, vec!["/config/application.yml", "/config/extra.properties", "/etc/certs/truststore.jks", "/app/extra.properties"]);
        assert!(p.files.iter().find(|f| f.pod_path.ends_with("truststore.jks")).unwrap().secret);
        assert_eq!(value(&p, "TRUSTSTORE"), format!("{FILES}/etc/certs/truststore.jks"));
        let yml = p.files.iter().find(|f| f.pod_path == "/config/application.yml").unwrap();
        assert!(String::from_utf8_lossy(&yml.content).contains(&format!("store: {FILES}/etc/certs/truststore.jks")));
        // Auf /config verweist nichts; Spring soll die application.yml daraus trotzdem laden.
        assert_eq!(value(&p, "SPRING_CONFIG_ADDITIONAL_LOCATION"), format!("optional:file:{FILES}/config/"));
    }

    #[test]
    fn paths_are_replaced_only_as_whole_paths() {
        let mut c = copies("/l", &["/config"], &["/config/a.yml"]);
        assert_eq!(c.rewrite("file:/config/a.yml,/config").0, "file:/l/config/a.yml,/l/config");
        assert_eq!(c.rewrite("http://host/config/x /deployments/config /configs").0, "http://host/config/x /deployments/config /configs");
        assert!(c.referenced.contains("/config"));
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
        let p = plan_of(&workload, &secrets);
        let names: Vec<&str> = p.vars.iter().map(|v| v.name.as_str()).collect();
        assert!(!names.contains(&"SERVER_SSL_KEY_STORE") && !names.contains(&"TRUST_MISSING"), "{names:?}");
        let missing = Some("Datei /etc/tls/keystore.p12 fehlt auf dem Rechner");
        assert_eq!(skipped(&p, "SERVER_SSL_KEY_STORE"), missing, "{:?}", p.skipped);
        assert_eq!(skipped(&p, "-Dkeystore"), missing);
        assert_eq!(skipped(&p, "server.ssl.key-store"), missing);
        assert_eq!(skipped(&p, "a.store"), missing);
        assert!(p.notes.iter().any(|n| n.about == "/etc/tls" && n.text == "Secret tls-unlesbar fehlt oder ist nicht lesbar"), "{:?}", p.notes);
        assert_eq!(value(&p, "TRUST"), "/l/files/etc/certs/trust.jks");
        assert_eq!(value(&p, "CERT_DIR"), "/l/files/etc/certs/");
        assert_eq!(value(&p, "SSL_RELATIVE"), "file:ssl/zertifikat.p12", "relative Pfade bleiben, wie sie sind");
        assert_eq!(value(&p, "JAVA_TOOL_OPTIONS"), "-Dtrust=/l/files/etc/certs/trust.jks");
        assert_eq!(skipped(&p, "-Duser.dir"), Some("gilt nur im Pod"));
        let json: Value = serde_json::from_str(value(&p, "SPRING_APPLICATION_JSON")).unwrap();
        assert_eq!(
            json,
            json!({"b.store": "/l/files/etc/certs/trust.jks", "n": 3, "server.ssl.trust-store": "file:/l/files/etc/certs/trust.jks"})
        );
    }

    #[test]
    fn classpath_resources_are_not_paths() {
        let mut c = copies("/l", &["/ssl"], &["/ssl/a", "/ssl/b", "/ssl/c"]);
        assert_eq!(c.rewrite("classpath:/ssl/zertifikat.p12").0, "classpath:/ssl/zertifikat.p12");
        assert_eq!(c.rewrite("classpath*:/ssl/a").0, "classpath*:/ssl/a");
        assert_eq!(c.rewrite("http://host:80/ssl/a").0, "http://host:80/ssl/a");
        assert!(c.referenced.is_empty());
        assert_eq!(c.rewrite("file:/ssl/a").0, "file:/l/ssl/a");
        assert_eq!(c.rewrite("optional:file:/ssl/").0, "optional:file:/l/ssl/");
        assert_eq!(c.rewrite("FILE:/ssl/a").0, "FILE:/l/ssl/a");
        assert_eq!(c.rewrite("file:///ssl/a").0, "file:///l/ssl/a");
        assert_eq!(c.rewrite("optional:configtree:/ssl/").0, "optional:configtree:/l/ssl/");
        assert_eq!(c.rewrite("-Dx=/ssl/a,/ssl/b \"/ssl/c\"").0, "-Dx=/l/ssl/a,/l/ssl/b \"/l/ssl/c\"");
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
        let mut c = copies("/home/me/files", &["/config", "/home"], &["/config/a", "/home/x"]);
        assert_eq!(c.rewrite("/config/a /home/x").0, "/home/me/files/config/a /home/me/files/home/x");
    }

    #[test]
    fn paths_that_could_leave_the_folder_are_skipped() {
        assert!(safe_path("/config/application.yml"));
        for bad in ["/config/../x", "/config/..\\..\\x.bat", "C:\\x", "/a//b", "relative", "/", "/a/./b", "/c:/x"] {
            assert!(!safe_path(bad), "{bad}");
        }
        let dir = TempDir::new("files");
        let files = vec![
            LocalFile { pod_path: "/ok/a.txt".into(), secret: false, content: b"a".to_vec() },
            LocalFile { pod_path: "/ok/..\\..\\b.txt".into(), secret: false, content: b"b".to_vec() },
        ];
        let paths = RunPaths::new(&dir, "app");
        paths.write_files(&files).unwrap();
        assert!(paths.files().join("ok/a.txt").is_file());
        assert_eq!(fs::read_dir(paths.files().join("ok")).unwrap().count(), 1);
    }
}
