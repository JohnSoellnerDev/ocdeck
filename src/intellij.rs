//! Run configurations for IntelliJ. One click on Run or Debug runs the service locally with the
//! configuration from the cluster.
//!
//! ocdeck puts two files into the project's `.run/`:
//! - an “Application” configuration for the main class. Its environment variables come from
//!   ocdeck's env file (IntelliJ reads it on every start, since 2023.3).
//! - a shell configuration that the first one calls before it starts. `ocdeck local <name>` fetches
//!   fresh values from the cluster, opens the forwards and redirects traffic if asked to.
//!
//! Both hold paths of this machine, so they don't belong in the repository. ocdeck adds them to
//! `.git/info/exclude`. Values are only in the env file in ocdeck's folder.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use serde::Serialize;

use crate::Error;

/// What ocdeck found in a project.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Project {
    /// Class with `main`, for example `com.example.orders.OrdersApplication`.
    pub main_class: String,
    /// Module in IntelliJ (the artifactId for Maven).
    pub module: String,
}

/// Folders that don't matter when searching for the main class.
const SKIP_DIRS: &[&str] = &[".git", ".idea", ".run", ".gradle", ".mvn", "target", "build", "out", "node_modules", "dist", "bin"];
/// ocdeck reads at most this many source files. In a huge repository the search for the main
/// class should not take forever.
const MAX_FILES: usize = 40_000;
/// ocdeck searches this deep for source files. That is enough for `module/src/main/java/` and a deep
/// package, without getting lost in deep folder trees.
const MAX_DEPTH: usize = 14;
/// ocdeck doesn't read larger source files. A main class is small, and files this large are mostly
/// generated.
const MAX_SOURCE: u64 = 512 * 1024;

/// Finds the main class (preferring one with `@SpringBootApplication`) and its module. `hint` is the
/// name of the service. A candidate that matches it wins.
pub async fn detect(project: PathBuf, hint: String) -> Result<Project, Error> {
    // This reads many files. The runtime should do other work in the meantime.
    tokio::task::spawn_blocking(move || scan(&project, &hint)).await.map_err(|e| Error::io(e.to_string()))?
}

fn scan(project: &Path, hint: &str) -> Result<Project, Error> {
    if !project.is_dir() {
        return Err(Error::invalid(format!("{} is not a folder.", project.display())));
    }
    let mut sources = Vec::new();
    collect_sources(project, 0, &mut sources);
    let read =
        |p: &PathBuf| -> Option<String> { (fs::metadata(p).ok()?.len() <= MAX_SOURCE).then(|| fs::read_to_string(p).ok()).flatten() };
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
        return Err(Error::invalid("The project has no class with a main method under src/main."));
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

/// Lowercase letters and digits, so `orders-api`, `OrdersApi` and `orders_api` look the same.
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

/// Full name of the class in the file. Kotlin puts `fun main` of a file `X.kt` into the class `XKt`.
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

/// The module in IntelliJ. It comes from `.idea/modules.xml` if that file exists, otherwise it is the
/// artifactId of the nearest pom.xml (for Gradle the folder name with `.main`).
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

/// A module from `.idea/modules.xml` whose `.iml` is in `dir`.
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

/// The artifactId of a Maven project, not the one of its parent project.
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

/// A word for the shell, in single quotes.
fn shell_word(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// The command IntelliJ runs before the start. It is `ocdeck local` with the same folder and the same
/// `oc` as this ocdeck, so it finds this ocdeck's settings and login.
pub fn prepare_command(config_dir: &Path, oc: &str, id: &str) -> Result<String, Error> {
    let exe = cli_path().ok_or_else(|| Error::invalid("IntelliJ needs the ocdeck command (cargo install …). It can't be found."))?;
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

/// The command line program `ocdeck`. That is this program, unless it is the desktop app.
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

/// A program as an absolute path. It is taken as given if it is one, otherwise found through PATH.
/// Links stay as they are. Their target can change with an update (with Homebrew, for example), and
/// the path ends up in the run configuration.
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

/// The env file from names and values. IntelliJ's reader knows no escapes. Every value is in double
/// quotes, and the last quote ends it. Comments must not contain `=`.
pub fn env_file<'a>(header: &str, vars: impl IntoIterator<Item = (&'a str, &'a str)>) -> String {
    let mut out = String::new();
    for line in header.lines() {
        out.push_str("# ");
        out.push_str(&line.replace('=', ":"));
        out.push('\n');
    }
    // `local::plan` already reported such variables as skipped. This is only here so the file never breaks.
    for (name, value) in vars.into_iter().filter(|(name, value)| env_problem(name, value).is_none()) {
        out.push_str(&format!("{name}=\"{value}\"\n"));
    }
    out
}

/// Why a variable doesn't fit into the env file. A value must not span several lines, and a name must
/// not contain what the reader uses to tell name, value and comment apart.
pub fn env_problem(name: &str, value: &str) -> Option<&'static str> {
    if name.is_empty() || name.contains(['=', '\n', '\r', ' ', '#']) {
        Some("the name doesn't fit into the env file")
    } else if value.contains(['\n', '\r']) {
        Some("spans several lines, doesn't fit into the env file")
    } else {
        None
    }
}

pub struct RunConfig<'a> {
    /// ID of the local run, for example `orders-api`.
    pub id: &'a str,
    pub main_class: &'a str,
    pub module: &'a str,
    pub env_file: &'a str,
    /// The command that runs before the start.
    pub prepare: &'a str,
}

/// The name of a local run's “Application” configuration in IntelliJ.
pub fn app_name(id: &str) -> String {
    format!("{id} (ocdeck)")
}

fn prepare_name(id: &str) -> String {
    format!("ocdeck: prepare {id}")
}

impl RunConfig<'_> {
    /// The “Application” configuration. It builds first, then prepares, then starts.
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

    /// The shell configuration that calls `ocdeck local`. As a step before the start it runs
    /// without a terminal. IntelliJ waits for it to end and only starts if it exits with 0.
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

/// File names of the two configurations in `.run/`.
fn file_names(id: &str) -> (String, String) {
    (format!("ocdeck-{id}.run.xml"), format!("ocdeck-{id}-prepare.run.xml"))
}

/// The file name the prepare configuration had while ocdeck was in German. `write` and `remove`
/// delete it, so a project set up before keeps no stale copy.
fn old_prepare_file_name(id: &str) -> String {
    format!("ocdeck-{id}-vorbereiten.run.xml")
}

/// Line in `.git/info/exclude` that keeps ocdeck's configurations out of Git.
const EXCLUDE: &str = "/.run/ocdeck-*.run.xml";

/// Writes both configurations into the project and keeps them out of Git. Returns their paths.
pub fn write(project: &Path, config: &RunConfig) -> io::Result<Vec<PathBuf>> {
    let dir = project.join(".run");
    fs::create_dir_all(&dir)?;
    let (app, prepare) = file_names(config.id);
    let paths = vec![dir.join(app), dir.join(prepare)];
    fs::write(&paths[0], config.application())?;
    fs::write(&paths[1], config.prepare())?;
    let _ = fs::remove_file(dir.join(old_prepare_file_name(config.id)));
    if let Some(git) = git_dir(project) {
        let exclude = git.join("info").join("exclude");
        let current = fs::read_to_string(&exclude).unwrap_or_default();
        if !current.lines().any(|l| l.trim() == EXCLUDE) {
            fs::create_dir_all(git.join("info"))?;
            let mut next = current;
            if !next.is_empty() && !next.ends_with('\n') {
                next.push('\n');
            }
            next.push_str("# ocdeck: run configurations with paths of this machine\n");
            next.push_str(EXCLUDE);
            next.push('\n');
            fs::write(&exclude, next)?;
        }
    }
    Ok(paths)
}

/// Removes the configurations again.
pub fn remove(project: &Path, id: &str) {
    let (app, prepare) = file_names(id);
    let _ = fs::remove_file(project.join(".run").join(app));
    let _ = fs::remove_file(project.join(".run").join(prepare));
    let _ = fs::remove_file(project.join(".run").join(old_prepare_file_name(id)));
}

/// The project's Git folder. For a worktree its path is in the file `.git`.
fn git_dir(project: &Path) -> Option<PathBuf> {
    let dot = project.join(".git");
    if dot.is_dir() {
        return Some(dot);
    }
    let text = fs::read_to_string(&dot).ok()?;
    let path = PathBuf::from(text.trim().strip_prefix("gitdir:")?.trim());
    let path = if path.is_absolute() { path } else { project.join(path) };
    // A worktree shares `info/exclude` with the main repository.
    let common = fs::read_to_string(path.join("commondir")).ok().map(|c| path.join(c.trim()));
    Some(common.unwrap_or(path))
}

/// The UI offers this many recently opened projects.
const MAX_RECENT: usize = 30;

/// Projects IntelliJ opened recently, newest first.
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
    found.sort_by_key(|a| std::cmp::Reverse(a.0));
    let mut out: Vec<String> = Vec::new();
    for (_, path) in found {
        if !out.contains(&path) && Path::new(&path).is_dir() {
            out.push(path);
        }
    }
    out.truncate(MAX_RECENT);
    out
}

/// Paths from `recentProjects.xml` with the time they were last active.
pub(crate) fn parse_recent(text: &str, home: &str) -> Vec<(u64, String)> {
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
#[path = "../tests/unit/intellij.tests.rs"]
mod tests;
