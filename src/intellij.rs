//! Run-Konfigurationen für IntelliJ: ein Klick auf Run oder Debug startet den Dienst lokal mit
//! der Konfiguration aus dem Cluster.
//!
//! ocdeck legt zwei Dateien in `.run/` des Projekts:
//! - eine „Application“-Konfiguration für die Hauptklasse; ihre Umgebungsvariablen kommen aus der
//!   Env-Datei von ocdeck (IntelliJ liest sie bei jedem Start, ab 2023.3),
//! - eine Shell-Konfiguration, die die erste vor dem Start aufruft: `ocdeck local <name>` holt die
//!   Werte frisch aus dem Cluster, öffnet die Forwards und leitet auf Wunsch den Verkehr um.
//!
//! Beide enthalten Pfade dieses Rechners und gehören deshalb nicht ins Repository; ocdeck trägt sie
//! in `.git/info/exclude` ein. Werte stehen nur in der Env-Datei im Ordner von ocdeck.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use serde::Serialize;

use crate::Error;

/// Was ocdeck in einem Projekt gefunden hat.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Project {
    /// Klasse mit `main`, z. B. `com.example.orders.OrdersApplication`.
    pub main_class: String,
    /// Modul in IntelliJ (bei Maven die artifactId).
    pub module: String,
}

/// Ordner, die beim Suchen nach der Hauptklasse nicht interessieren.
const SKIP_DIRS: &[&str] = &[".git", ".idea", ".run", ".gradle", ".mvn", "target", "build", "out", "node_modules", "dist", "bin"];
const MAX_FILES: usize = 40_000;
/// So tief sucht ocdeck nach Quelltexten: genug für `modul/src/main/java/` und ein tiefes Paket,
/// ohne sich in tiefen Ordnerbäumen zu verlieren.
const MAX_DEPTH: usize = 14;
const MAX_SOURCE: u64 = 512 * 1024;

/// Sucht die Hauptklasse (bevorzugt mit `@SpringBootApplication`) und ihr Modul. `hint` ist der
/// Name des Dienstes; passt ein Kandidat dazu, gewinnt er.
pub async fn detect(project: PathBuf, hint: String) -> Result<Project, Error> {
    // Das liest viele Dateien; die Laufzeit soll derweil anderes erledigen.
    tokio::task::spawn_blocking(move || scan(&project, &hint)).await.map_err(|e| Error::io(e.to_string()))?
}

fn scan(project: &Path, hint: &str) -> Result<Project, Error> {
    if !project.is_dir() {
        return Err(Error::invalid(format!("{} ist kein Ordner.", project.display())));
    }
    let mut sources = Vec::new();
    collect_sources(project, 0, &mut sources);
    let read = |p: &PathBuf| -> Option<String> {
        (fs::metadata(p).ok()?.len() <= MAX_SOURCE).then(|| fs::read_to_string(p).ok()).flatten()
    };
    let mut spring = Vec::new();
    let mut plain = Vec::new();
    for path in &sources {
        let Some(text) = read(path) else { continue };
        let Some(class) = main_class(path, &text) else { continue };
        let module = module_of(project, path);
        if text.contains("@SpringBootApplication") {
            spring.push((class, module));
        } else if text.contains("static void main(") || text.contains("fun main(") {
            plain.push((class, module));
        }
    }
    let mut candidates = if spring.is_empty() { plain } else { spring };
    if candidates.is_empty() {
        return Err(Error::invalid("Im Projekt gibt es keine Klasse mit main-Methode unter src/main."));
    }
    let wanted = simple(hint);
    candidates.sort_by_key(|(class, module)| {
        let score = if !wanted.is_empty() && simple(module).contains(&wanted) {
            0
        } else if !wanted.is_empty() && simple(class).contains(&wanted.replace('-', "")) {
            1
        } else {
            2
        };
        (score, class.clone())
    });
    let (main_class, module) = candidates.swap_remove(0);
    Ok(Project { main_class, module })
}

/// Kleinbuchstaben und Ziffern, damit `orders-api`, `OrdersApi` und `orders_api` gleich aussehen.
fn simple(s: &str) -> String {
    s.chars().filter(char::is_ascii_alphanumeric).map(|c| c.to_ascii_lowercase()).collect()
}

fn collect_sources(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > MAX_DEPTH || out.len() >= MAX_FILES {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        let Ok(kind) = entry.file_type() else { continue };
        if kind.is_dir() {
            if !SKIP_DIRS.contains(&name.as_str()) && !name.starts_with('.') {
                collect_sources(&path, depth + 1, out);
            }
        } else if kind.is_file() && (name.ends_with(".java") || name.ends_with(".kt")) {
            let p = path.to_string_lossy().replace('\\', "/");
            if p.contains("/src/main/java/") || p.contains("/src/main/kotlin/") {
                out.push(path);
            }
        }
    }
}

/// Voller Name der Klasse in der Datei. Kotlin legt `fun main` einer Datei `X.kt` in die Klasse `XKt`.
fn main_class(path: &Path, text: &str) -> Option<String> {
    let stem = path.file_stem()?.to_string_lossy().to_string();
    let package = text
        .lines()
        .map(str::trim)
        .find_map(|l| l.strip_prefix("package "))
        .map(|p| p.trim_end_matches(';').trim().to_string())
        .filter(|p| !p.is_empty());
    let kotlin = path.extension().is_some_and(|e| e == "kt");
    let class = if kotlin && text.lines().any(|l| l.trim_start().starts_with("fun main(")) { format!("{stem}Kt") } else { stem };
    Some(match package {
        Some(p) => format!("{p}.{class}"),
        None => class,
    })
}

/// Das Modul in IntelliJ: aus `.idea/modules.xml`, wenn es die Datei gibt, sonst die artifactId der
/// nächsten pom.xml (bei Gradle der Ordnername mit `.main`).
fn module_of(project: &Path, source: &Path) -> String {
    let mut dir = source.parent();
    while let Some(d) = dir {
        if !d.starts_with(project) {
            break;
        }
        if let Some(name) = iml_module(project, d) {
            return name;
        }
        if let Ok(pom) = fs::read_to_string(d.join("pom.xml")) {
            if let Some(id) = artifact_id(&pom) {
                return id;
            }
        }
        if d.join("build.gradle").exists() || d.join("build.gradle.kts").exists() {
            let name = d.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            return format!("{name}.main");
        }
        dir = d.parent();
    }
    project.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()
}

/// Ein Modul aus `.idea/modules.xml`, dessen `.iml` in `dir` liegt.
fn iml_module(project: &Path, dir: &Path) -> Option<String> {
    let modules = fs::read_to_string(project.join(".idea/modules.xml")).ok()?;
    let relative = dir.strip_prefix(project).ok()?.to_string_lossy().replace('\\', "/");
    let prefix = if relative.is_empty() { "$PROJECT_DIR$/".to_string() } else { format!("$PROJECT_DIR$/{relative}/") };
    modules.split("filepath=\"").skip(1).find_map(|rest| {
        let path = &rest[..rest.find('"')?];
        let file = path.strip_prefix(&prefix)?;
        (!file.contains('/')).then(|| file.strip_suffix(".iml").map(str::to_string)).flatten()
    })
}

/// Die artifactId eines Maven-Projekts, nicht die seines Eltern-Projekts.
fn artifact_id(pom: &str) -> Option<String> {
    let mut text = pom.to_string();
    while let (Some(a), Some(b)) = (text.find("<!--"), text.find("-->")) {
        if b < a {
            break;
        }
        text.replace_range(a..b + 3, "");
    }
    if let (Some(a), Some(b)) = (text.find("<parent>"), text.find("</parent>")) {
        if a < b {
            text.replace_range(a..b + "</parent>".len(), "");
        }
    }
    let start = text.find("<artifactId>")? + "<artifactId>".len();
    let end = text[start..].find("</artifactId>")? + start;
    Some(text[start..end].trim().to_string()).filter(|s| !s.is_empty())
}

fn xml(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// Ein Wort für die Shell, in einfachen Anführungszeichen.
fn shell_word(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Der Befehl, den IntelliJ vor dem Start ausführt: `ocdeck local` mit demselben Ordner und
/// demselben `oc` wie dieses ocdeck, damit er dessen Einstellungen und Anmeldung trifft.
pub fn prepare_command(config_dir: &Path, oc: &str, id: &str) -> Result<String, Error> {
    let exe = cli_path().ok_or_else(|| Error::invalid("Für IntelliJ braucht es den Befehl ocdeck (cargo install …); er ist nicht zu finden."))?;
    let mut parts = vec![shell_word(&exe.display().to_string())];
    parts.push("--config-dir".into());
    parts.push(shell_word(&config_dir.display().to_string()));
    if let Some(oc) = resolve_program(oc) {
        parts.push("--oc".into());
        parts.push(shell_word(&oc.display().to_string()));
    }
    parts.push("local".into());
    parts.push(shell_word(id));
    Ok(parts.join(" "))
}

/// Das Kommandozeilenprogramm `ocdeck`: dieses Programm, außer es ist die Fenster-Hülle.
fn cli_path() -> Option<PathBuf> {
    let me = std::env::current_exe().ok();
    let is_cli = me.as_ref().is_some_and(|p| {
        let stem = p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        stem == "ocdeck" && !p.to_string_lossy().contains(".app/Contents/")
    });
    if is_cli {
        return me;
    }
    resolve_program("ocdeck").or_else(|| dirs::home_dir().map(|h| h.join(".cargo/bin/ocdeck")).filter(|p| p.is_file()))
}

/// Ein Programm als absoluter Pfad: wie angegeben, falls es einer ist, sonst über PATH. Links bleiben
/// stehen: Ihr Ziel kann mit einem Update wechseln (etwa bei Homebrew), und der Pfad landet in der
/// Run-Konfiguration.
fn resolve_program(name: &str) -> Option<PathBuf> {
    let given = Path::new(name);
    if given.components().count() > 1 {
        return std::path::absolute(given).ok().filter(|p| p.is_file());
    }
    let exts: &[&str] = if cfg!(windows) { &["", ".exe"] } else { &[""] };
    std::env::split_paths(&std::env::var_os("PATH")?)
        .flat_map(|dir| exts.iter().map(move |e| dir.join(format!("{name}{e}"))))
        .find(|p| p.is_file())
}

/// Die Env-Datei aus Namen und Werten. IntelliJs Leser kennt keine Escapes: Jeder Wert steht in
/// doppelten Anführungszeichen, das letzte schließt ihn ab; Kommentare dürfen kein `=` enthalten.
pub fn env_file<'a>(header: &str, vars: impl IntoIterator<Item = (&'a str, &'a str)>) -> String {
    let mut out = String::new();
    for line in header.lines() {
        out.push_str("# ");
        out.push_str(&line.replace('=', ":"));
        out.push('\n');
    }
    // `local::plan` hat solche Variablen schon als übersprungen gemeldet; hier nur, damit die Datei nie bricht.
    for (name, value) in vars.into_iter().filter(|(name, value)| env_problem(name, value).is_none()) {
        out.push_str(&format!("{name}=\"{value}\"\n"));
    }
    out
}

/// Warum eine Variable nicht in die Env-Datei passt: Ein Wert darf nicht über mehrere Zeilen gehen,
/// und ein Name nicht enthalten, woran der Leser Name, Wert und Kommentar erkennt.
pub fn env_problem(name: &str, value: &str) -> Option<&'static str> {
    if name.is_empty() || name.contains(['=', '\n', '\r', ' ', '#']) {
        Some("der Name passt nicht in die Env-Datei")
    } else if value.contains(['\n', '\r']) {
        Some("mehrzeilig, passt nicht in die Env-Datei")
    } else {
        None
    }
}

pub struct RunConfig<'a> {
    /// Kennung des lokalen Starts, z. B. `orders-api`.
    pub id: &'a str,
    pub main_class: &'a str,
    pub module: &'a str,
    pub env_file: &'a str,
    /// Der Befehl, der vor dem Start läuft.
    pub prepare: &'a str,
}

/// So heißt die „Application“-Konfiguration eines lokalen Starts in IntelliJ.
pub fn app_name(id: &str) -> String {
    format!("{id} (ocdeck)")
}

fn prepare_name(id: &str) -> String {
    format!("ocdeck: {id} vorbereiten")
}

impl RunConfig<'_> {
    /// Die „Application“-Konfiguration: erst bauen, dann vorbereiten, dann starten.
    pub fn application(&self) -> String {
        format!(
            r#"<component name="ProjectRunConfigurationManager">
  <configuration default="false" name="{name}" type="Application" factoryName="Application">
    <option name="MAIN_CLASS_NAME" value="{main}" />
    <module name="{module}" />
    <option name="WORKING_DIRECTORY" value="$MODULE_WORKING_DIR$" />
    <option name="envFilePaths">
      <option value="{env}" />
    </option>
    <method v="2">
      <option name="Make" enabled="true" />
      <option name="RunConfigurationTask" enabled="true" run_configuration_name="{prepare}" run_configuration_type="ShConfigurationType" />
    </method>
  </configuration>
</component>
"#,
            name = xml(&app_name(self.id)),
            main = xml(self.main_class),
            module = xml(self.module),
            env = xml(self.env_file),
            prepare = xml(&prepare_name(self.id)),
        )
    }

    /// Die Shell-Konfiguration, die `ocdeck local` aufruft. Als Schritt vor dem Start läuft sie
    /// ohne Terminal; IntelliJ wartet auf ihr Ende und startet nur, wenn sie mit 0 endet.
    pub fn prepare(&self) -> String {
        format!(
            r#"<component name="ProjectRunConfigurationManager">
  <configuration default="false" name="{name}" type="ShConfigurationType">
    <option name="SCRIPT_TEXT" value="{script}" />
    <option name="INDEPENDENT_SCRIPT_PATH" value="true" />
    <option name="SCRIPT_PATH" value="" />
    <option name="SCRIPT_OPTIONS" value="" />
    <option name="INDEPENDENT_SCRIPT_WORKING_DIRECTORY" value="true" />
    <option name="SCRIPT_WORKING_DIRECTORY" value="$PROJECT_DIR$" />
    <option name="INDEPENDENT_INTERPRETER_PATH" value="true" />
    <option name="INTERPRETER_PATH" value="/bin/sh" />
    <option name="INTERPRETER_OPTIONS" value="" />
    <option name="EXECUTE_IN_TERMINAL" value="false" />
    <option name="EXECUTE_SCRIPT_FILE" value="false" />
    <envs />
    <method v="2" />
  </configuration>
</component>
"#,
            name = xml(&prepare_name(self.id)),
            script = xml(self.prepare),
        )
    }
}

/// Dateinamen der beiden Konfigurationen in `.run/`.
fn file_names(id: &str) -> (String, String) {
    (format!("ocdeck-{id}.run.xml"), format!("ocdeck-{id}-vorbereiten.run.xml"))
}

/// Zeile in `.git/info/exclude`, die die Konfigurationen von ocdeck aus Git heraushält.
const EXCLUDE: &str = "/.run/ocdeck-*.run.xml";

/// Schreibt beide Konfigurationen ins Projekt und hält sie aus Git heraus. Liefert ihre Pfade.
pub fn write(project: &Path, config: &RunConfig) -> io::Result<Vec<PathBuf>> {
    let dir = project.join(".run");
    fs::create_dir_all(&dir)?;
    let (app, prepare) = file_names(config.id);
    let paths = vec![dir.join(app), dir.join(prepare)];
    fs::write(&paths[0], config.application())?;
    fs::write(&paths[1], config.prepare())?;
    if let Some(git) = git_dir(project) {
        let exclude = git.join("info").join("exclude");
        let current = fs::read_to_string(&exclude).unwrap_or_default();
        if !current.lines().any(|l| l.trim() == EXCLUDE) {
            fs::create_dir_all(git.join("info"))?;
            let mut next = current;
            if !next.is_empty() && !next.ends_with('\n') {
                next.push('\n');
            }
            next.push_str("# ocdeck: Run-Konfigurationen mit Pfaden dieses Rechners\n");
            next.push_str(EXCLUDE);
            next.push('\n');
            fs::write(&exclude, next)?;
        }
    }
    Ok(paths)
}

/// Entfernt die Konfigurationen wieder.
pub fn remove(project: &Path, id: &str) {
    let (app, prepare) = file_names(id);
    let _ = fs::remove_file(project.join(".run").join(app));
    let _ = fs::remove_file(project.join(".run").join(prepare));
}

/// Der Git-Ordner des Projekts; bei einem Worktree steht sein Pfad in der Datei `.git`.
fn git_dir(project: &Path) -> Option<PathBuf> {
    let dot = project.join(".git");
    if dot.is_dir() {
        return Some(dot);
    }
    let text = fs::read_to_string(&dot).ok()?;
    let path = PathBuf::from(text.trim().strip_prefix("gitdir:")?.trim());
    let path = if path.is_absolute() { path } else { project.join(path) };
    // Ein Worktree teilt `info/exclude` mit dem Haupt-Repository.
    let common = fs::read_to_string(path.join("commondir")).ok().map(|c| path.join(c.trim()));
    Some(common.unwrap_or(path))
}

/// So viele zuletzt geöffnete Projekte bietet die Oberfläche an.
const MAX_RECENT: usize = 30;

/// Projekte, die IntelliJ zuletzt geöffnet hat, neueste zuerst.
pub fn recent_projects() -> Vec<String> {
    let Some(home) = dirs::home_dir() else { return Vec::new() };
    let mut roots = Vec::new();
    if let Some(config) = dirs::config_dir() {
        roots.push(config.join("JetBrains"));
    }
    roots.push(home.join("Library/Application Support/JetBrains"));
    let mut found: Vec<(u64, String)> = Vec::new();
    for root in roots {
        let Ok(products) = fs::read_dir(&root) else { continue };
        for product in products.flatten() {
            let name = product.file_name().to_string_lossy().to_string();
            if !name.starts_with("IntelliJIdea") && !name.starts_with("IdeaIC") {
                continue;
            }
            if let Ok(text) = fs::read_to_string(product.path().join("options/recentProjects.xml")) {
                found.extend(parse_recent(&text, &home.to_string_lossy()));
            }
        }
    }
    found.sort_by(|a, b| b.0.cmp(&a.0));
    let mut out: Vec<String> = Vec::new();
    for (_, path) in found {
        if !out.contains(&path) && Path::new(&path).is_dir() {
            out.push(path);
        }
    }
    out.truncate(MAX_RECENT);
    out
}

/// Pfade aus `recentProjects.xml` mit dem Zeitpunkt, zu dem sie zuletzt aktiv waren.
fn parse_recent(text: &str, home: &str) -> Vec<(u64, String)> {
    text.split("<entry key=\"")
        .skip(1)
        .filter_map(|chunk| {
            let path = &chunk[..chunk.find('"')?];
            let path = path.replace("$USER_HOME$", home).replace("&amp;", "&");
            let stamp = ["activationTimestamp", "projectOpenTimestamp"]
                .iter()
                .find_map(|key| {
                    let needle = format!("name=\"{key}\" value=\"");
                    let at = chunk.find(&needle)? + needle.len();
                    chunk[at..].split('"').next()?.parse::<u64>().ok()
                })
                .unwrap_or(0);
            Some((stamp, path))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn temp() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ocdeck-ij-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn put(root: &Path, path: &str, text: &str) {
        let p = root.join(path);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    }

    #[test]
    fn finds_the_spring_boot_class_and_its_maven_module() {
        let root = temp();
        put(&root, "pom.xml", "<project><artifactId>shop-parent</artifactId><modules><module>orders-api</module></modules></project>");
        put(
            &root,
            "orders-api/pom.xml",
            "<project><!-- <artifactId>alt</artifactId> --><parent><artifactId>shop-parent</artifactId></parent><artifactId>orders-api</artifactId></project>",
        );
        put(&root, "orders-api/src/main/java/com/example/orders/OrdersApplication.java", "package com.example.orders;\n\n@SpringBootApplication\npublic class OrdersApplication {}\n");
        put(&root, "orders-api/src/main/java/com/example/orders/Tool.java", "package com.example.orders;\nclass Tool { public static void main(String[] a) {} }\n");
        put(&root, "billing/pom.xml", "<project><artifactId>billing</artifactId></project>");
        put(&root, "billing/src/main/kotlin/com/example/billing/Billing.kt", "package com.example.billing\n\n@SpringBootApplication\nclass Billing\n\nfun main(args: Array<String>) {}\n");
        put(&root, "orders-api/target/classes/Copy.java", "@SpringBootApplication");

        let found = scan(&root, "orders-api").unwrap();
        assert_eq!(found.main_class, "com.example.orders.OrdersApplication");
        assert_eq!(found.module, "orders-api");
        // Ohne passenden Namen: alphabetisch.
        assert_eq!(scan(&root, "gibt-es-nicht").unwrap().main_class, "com.example.billing.BillingKt");
        // Gibt es Klassen mit Spring, zählt eine mit bloßem `main` nicht.
        assert_eq!(scan(&root, "tool").unwrap().main_class, "com.example.billing.BillingKt");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn modules_xml_names_the_module() {
        let root = temp();
        put(&root, ".idea/modules.xml", r#"<modules><module fileurl="file://$PROJECT_DIR$/svc/svc-renamed.iml" filepath="$PROJECT_DIR$/svc/svc-renamed.iml" /></modules>"#);
        put(&root, "svc/pom.xml", "<project><artifactId>svc</artifactId></project>");
        put(&root, "svc/src/main/java/a/App.java", "package a;\n@SpringBootApplication class App {}");
        assert_eq!(scan(&root, "").unwrap().module, "svc-renamed");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn writes_configurations_and_keeps_them_out_of_git() {
        let root = temp();
        fs::create_dir_all(root.join(".git/info")).unwrap();
        fs::write(root.join(".git/info/exclude"), "*.log").unwrap();
        let config = RunConfig {
            id: "orders-api",
            main_class: "com.example.App",
            module: "orders-api",
            env_file: "/Users/me/Library/Application Support/ocdeck/local/orders-api.env",
            prepare: "'/Users/me/.cargo/bin/ocdeck' local 'orders-api'",
        };
        let paths = write(&root, &config).unwrap();
        let app = fs::read_to_string(&paths[0]).unwrap();
        assert!(app.contains(r#"<option name="envFilePaths">"#));
        assert!(app.contains(r#"<option value="/Users/me/Library/Application Support/ocdeck/local/orders-api.env" />"#));
        assert!(app.contains(r#"run_configuration_name="ocdeck: orders-api vorbereiten" run_configuration_type="ShConfigurationType""#));
        let prepare = fs::read_to_string(&paths[1]).unwrap();
        assert!(prepare.contains(r#"<option name="SCRIPT_TEXT" value="'/Users/me/.cargo/bin/ocdeck' local 'orders-api'" />"#));
        assert!(prepare.contains(r#"<option name="EXECUTE_IN_TERMINAL" value="false" />"#));
        write(&root, &config).unwrap();
        let exclude = fs::read_to_string(root.join(".git/info/exclude")).unwrap();
        assert_eq!(exclude.matches(EXCLUDE).count(), 1);
        assert!(exclude.starts_with("*.log\n"));
        remove(&root, "orders-api");
        assert!(!paths[0].exists() && !paths[1].exists());
        fs::remove_dir_all(root).unwrap();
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
        let vars = [("A", "x # y"), ("B", "\"quoted\""), ("C", ""), ("D", "zwei\nzeilen"), ("E F", "1")];
        let text = env_file("ocdeck: a=b\nzweite Zeile", vars);
        assert!(text.starts_with("# ocdeck: a:b\n# zweite Zeile\n"));
        let back = parse_env_file(&text);
        assert_eq!(back.get("A").map(String::as_str), Some("x # y"));
        assert_eq!(back.get("B").map(String::as_str), Some("\"quoted\""));
        assert_eq!(back.get("C").map(String::as_str), Some(""));
        assert_eq!(back.keys().collect::<Vec<_>>(), vec!["A", "B", "C"]);
    }

    #[test]
    fn special_characters_are_escaped() {
        assert_eq!(xml(r#"a&b<"c">"#), "a&amp;b&lt;&quot;c&quot;&gt;");
        assert_eq!(shell_word("it's"), r"'it'\''s'");
    }

    #[test]
    fn recent_projects_come_newest_first() {
        let text = r#"<application><component name="RecentProjectsManager"><option name="additionalInfo"><map>
          <entry key="$USER_HOME$/projects/alt"><value><RecentProjectMetaInfo><option name="activationTimestamp" value="100" /></RecentProjectMetaInfo></value></entry>
          <entry key="$USER_HOME$/projects/neu &amp; mehr"><value><RecentProjectMetaInfo><option name="activationTimestamp" value="200" /></RecentProjectMetaInfo></value></entry>
        </map></option></component></application>"#;
        let mut found = parse_recent(text, "/home/me");
        found.sort_by(|a, b| b.0.cmp(&a.0));
        assert_eq!(found, vec![(200, "/home/me/projects/neu & mehr".to_string()), (100, "/home/me/projects/alt".to_string())]);
    }

    #[cfg(unix)]
    #[test]
    fn a_given_program_keeps_its_links() {
        let dir = std::env::temp_dir().join(format!("ocdeck-program-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(dir.join("Cellar/1.0")).unwrap();
        std::fs::write(dir.join("Cellar/1.0/oc"), "").unwrap();
        std::os::unix::fs::symlink(dir.join("Cellar/1.0/oc"), dir.join("oc")).unwrap();
        let linked = dir.join("oc");
        let found = resolve_program(&linked.display().to_string());
        let missing = resolve_program(&dir.join("kein-oc").display().to_string());
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(found, Some(linked));
        assert_eq!(missing, None);
    }
}
