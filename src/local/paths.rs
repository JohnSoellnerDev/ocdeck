//! Paths in the pod and their copies on the machine, plus where a local run keeps its files.

use std::{
    collections::BTreeSet,
    fs, io,
    path::{Path, PathBuf},
};

use super::{jvm::OWN_PATHS, Draft, LocalFile};
use crate::{disk, Error};

/// Endings of files in which ocdeck rewrites addresses and paths.
const TEXT_FILES: &[&str] = &["properties", "yml", "yaml", "json", "xml", "conf", "cfg", "ini", "env", "txt", "toml"];
/// ocdeck doesn't rewrite larger files.
const MAX_REWRITE: usize = 1 << 20;

/// Where a local run lives on the machine. That is the env file `local/<id>.env` and next to it
/// its own folder `local/<id>/` with the copies of the files from the pod and the agent for Kafka.
/// The redirect keeps its temporary files there too.
pub struct RunPaths {
    /// The env file that IntelliJ reads at start.
    pub env_file: PathBuf,
    pub dir: PathBuf,
}

impl RunPaths {
    pub fn new(config_dir: &Path, id: &str) -> Self {
        let local = config_dir.join("local");
        RunPaths { env_file: local.join(format!("{id}.env")), dir: local.join(id) }
    }

    /// The copies of the files from the pod, under their path in the pod.
    pub fn files(&self) -> PathBuf {
        self.dir.join("files")
    }

    /// The agent that resolves the Kafka names in the local app (see `hosts.rs`).
    pub fn agent_jar(&self) -> PathBuf {
        self.dir.join("ocdeck-hosts.jar")
    }

    /// The names for the agent and where they point.
    pub fn hosts_list(&self) -> PathBuf {
        self.dir.join("hosts.txt")
    }

    /// Writes the files from the pod under `files`. Whatever was there before is removed.
    pub fn write_files(&self, files: &[LocalFile]) -> Result<(), Error> {
        let dir = self.files();
        let failed = |e: io::Error| Error::io(format!("{} can't be created again: {e}", dir.display()));
        if dir.exists() {
            fs::remove_dir_all(&dir).map_err(failed)?;
        }
        fs::create_dir_all(&dir).map_err(failed)?;
        for f in files.iter().filter(|f| safe_path(&f.pod_path)) {
            disk::write_private(&dir.join(f.pod_path.trim_start_matches('/')), &f.content)?;
        }
        Ok(())
    }

    /// Removes the env file and the folder.
    pub fn remove(&self) {
        let _ = fs::remove_file(&self.env_file);
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// Where a ConfigMap or a Secret is mounted in the container. This is a folder or, with `subPath`,
/// a single file.
pub(super) struct Mount {
    pub(super) path: String,
    pub(super) dir: bool,
}

/// The copies of the files from the pod. Paths under the mounts point to them if the file exists
/// on the machine.
pub(super) struct Copies {
    /// The folder of the copies, without `/` at the end.
    dir: String,
    /// Longer ones first, so `/config/certs` is rewritten before `/config`.
    mounts: Vec<Mount>,
    /// The paths of the copied files in the pod.
    copied: Vec<String>,
    /// The mounts that a rewritten path points to.
    referenced: BTreeSet<String>,
}

impl Copies {
    pub(super) fn new(dir: &str, mut mounts: Vec<Mount>, files: &[LocalFile]) -> Self {
        mounts.sort_by(|a, b| b.path.len().cmp(&a.path.len()).then(a.path.cmp(&b.path)));
        let copied = files.iter().map(|f| f.pod_path.clone()).collect();
        Copies { dir: dir.trim_end_matches('/').to_string(), mounts, copied, referenced: BTreeSet::new() }
    }

    /// The copy of a path in the pod.
    fn local_of(&self, pod_path: &str) -> String {
        format!("{}{pod_path}", self.dir)
    }

    /// Does the path (a file or a folder with files) exist on the machine?
    fn available(&self, path: &str) -> bool {
        let path = path.trim_end_matches('/');
        self.copied.iter().any(|f| f == path || f.strip_prefix(path).is_some_and(|rest| rest.starts_with('/')))
    }

    /// Replaces paths under the mounts with the copies and remembers which mounts came up.
    /// Paths whose file doesn't exist on the machine stay as they are and come back as the second value.
    /// It is one pass, so what is already replaced is not replaced again (like with a mount
    /// `/home` that also holds the folder of the copies). ocdeck doesn't touch relative paths.
    pub(super) fn rewrite(&mut self, s: &str) -> (String, Vec<String>) {
        let mut out = String::with_capacity(s.len());
        let mut missing = Vec::new();
        let mut i = 0;
        while i < s.len() {
            let hit = path_may_start(&s[..i])
                .then(|| {
                    self.mounts.iter().find(|m| {
                        s[i..].starts_with(m.path.as_str())
                            && s[i + m.path.len()..]
                                .chars()
                                .next()
                                .is_none_or(|n| n == '/' || !(n.is_ascii_alphanumeric() || "._-".contains(n)))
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
    /// Paths in the variables. If one points to a file that ocdeck doesn't have (like one from a
    /// secret the user may not read), the variable is dropped. The app's own configuration applies then.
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

    /// Paths in the files themselves. In a Spring configuration, a line whose file doesn't exist on
    /// the machine is commented out. Otherwise it would hide the value from the app's resources.
    pub(super) fn file_paths(&mut self) {
        for f in self.files.iter_mut() {
            let Some(text) = rewritable(&f.pod_path, &f.content) else { continue };
            let (mut out, missing) = self.copies.rewrite(&text);
            let config = matches!(extension(&f.pod_path), "properties" | "yml" | "yaml");
            if config && !missing.is_empty() {
                out = comment_out(&out, &missing);
            }
            // The note doesn't name the paths from a file that comes from a secret.
            if f.secret && !missing.is_empty() {
                let note = if config {
                    "lines with files missing on this machine are commented out"
                } else {
                    "points to files missing on this machine"
                };
                self.report.note(f.pod_path.clone(), note);
            } else {
                for path in &missing {
                    let note = if config {
                        format!("line with {path} commented out because the file is missing on this machine")
                    } else {
                        format!("points to {path}, which is missing on this machine")
                    };
                    self.report.note(f.pod_path.clone(), note);
                }
            }
            if out != text {
                f.content = out.into_bytes();
            }
        }
    }

    /// Mounted application.yml/.properties that nothing points to. Spring should load them.
    pub(super) fn spring_locations(&mut self) {
        let mut locations: Vec<String> = Vec::new();
        for mount in self.copies.mounts.iter().filter(|m| !self.copies.referenced.contains(&m.path)) {
            if !self.files.iter().any(|f| f.pod_path.starts_with(mount.path.as_str()) && is_spring_config(&f.pod_path)) {
                continue;
            }
            let local = self.copies.local_of(&mount.path);
            locations.push(if mount.dir { format!("optional:file:{local}/") } else { format!("optional:file:{local}") });
            self.report.note("SPRING_CONFIG_ADDITIONAL_LOCATION", format!("loads the Spring configuration from {}", mount.path));
        }
        if locations.is_empty() {
            return;
        }
        let existing = self.vars.get("SPRING_CONFIG_ADDITIONAL_LOCATION").map(|v| v.value.clone()).filter(|v| !v.is_empty());
        let value = existing.into_iter().chain(locations).collect::<Vec<_>>().join(",");
        self.set("SPRING_CONFIG_ADDITIONAL_LOCATION", value, "Files from the pod");
    }
}

/// Why ocdeck doesn't take over something with `path`. A path from a secret stays unnamed.
pub(super) fn missing_file(path: &str, secret: bool) -> String {
    if secret {
        "a file it points to is missing on this machine".to_string()
    } else {
        format!("file {path} is missing on this machine")
    }
}

/// An absolute path in the pod that stays under the files folder, also on Windows. It has no `..`,
/// no empty parts, no `\\` and no `:`.
pub(super) fn safe_path(path: &str) -> bool {
    path.starts_with('/')
        && path.len() > 1
        && !path.contains(['\\', ':'])
        && path[1..].split('/').all(|seg| !seg.is_empty() && seg != "." && seg != "..")
}

fn extension(path: &str) -> &str {
    path.rsplit('/').next().and_then(|n| n.rsplit_once('.')).map(|(_, e)| e).unwrap_or("")
}

fn is_spring_config(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or("");
    name.starts_with("application") && matches!(extension(path), "properties" | "yml" | "yaml")
}

/// The content as text, if ocdeck may rewrite in it.
pub(super) fn rewritable(path: &str, content: &[u8]) -> Option<String> {
    (content.len() <= MAX_REWRITE && TEXT_FILES.contains(&extension(path))).then(|| String::from_utf8(content.to_vec()).ok()).flatten()
}

/// Can a file system path start here (after `before`)? It can at the start, after spaces, `=`, commas,
/// quotes and the like, after `file:` and `configtree:` (also with `optional:` before them) and
/// after `file://`. Not after another scheme. `classpath:/ssl/a.p12` means a resource in the app and
/// not a path, even if the pod happens to mount `/ssl`.
fn path_may_start(before: &str) -> bool {
    // Only look at the end. This runs for every character of a file.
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

/// Characters at which a path in a value ends.
fn ends_path(c: char) -> bool {
    c.is_whitespace() || "\"',;:)]}<>|?&".contains(c)
}

/// Comments out the lines in a `.properties` or YAML file that contain one of the paths.
fn comment_out(text: &str, paths: &[String]) -> String {
    let mut out = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        let body = line.trim_end_matches(['\n', '\r']);
        let content = body.trim_start();
        if !content.starts_with('#') && paths.iter().any(|p| body.contains(p.as_str())) {
            let indent = &body[..body.len() - content.len()];
            out.push_str(&format!("{indent}# ocdeck: file missing on this machine: {content}"));
            out.push_str(&line[body.len()..]);
        } else {
            out.push_str(line);
        }
    }
    out
}

#[cfg(test)]
#[path = "../../tests/unit/local/paths.tests.rs"]
mod tests;

#[cfg(test)]
#[path = "../../tests/property/local/paths.proptests.rs"]
mod proptests;
