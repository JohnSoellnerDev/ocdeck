//! The block for the application.properties. Resolves placeholders and writes it to a file.
//!
//! A property line holds up to three kinds of placeholders:
//! `{port}` (local port of the forward), `{secret:NAME/KEY}` and
//! `{configmap:NAME/KEY}` (values from the profile's namespace).

use std::{
    collections::HashMap,
    fs,
    io::{self, BufRead},
    path::{Path, PathBuf},
};

use serde_json::Value;

use crate::{
    disk,
    kube::{self, valid_resource_name},
    oc::Oc,
    profiles::Profile,
    Error,
};

/// First line of every file ocdeck writes. ocdeck recognizes its own files by it.
const MARKER: &str = "# ocdeck:";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Source {
    Secret,
    ConfigMap,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lookup {
    pub source: Source,
    pub name: String,
    pub key: String,
    /// The placeholder as it appears in the text.
    pub token: String,
}

fn is_key(s: &str) -> bool {
    !s.is_empty() && s.len() <= 253 && s.chars().all(|c| c.is_ascii_alphanumeric() || "-._".contains(c))
}

/// Finds all placeholders for Secrets and ConfigMaps. Badly written ones are an error, so they
/// don't end up in the file as text without anyone noticing.
pub fn lookups(text: &str) -> Result<Vec<Lookup>, Error> {
    let mut found = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find('{') {
        let after = &rest[start..];
        let source = if after.starts_with("{secret:") {
            Some((Source::Secret, "{secret:".len()))
        } else if after.starts_with("{configmap:") {
            Some((Source::ConfigMap, "{configmap:".len()))
        } else {
            None
        };
        let Some((source, prefix)) = source else {
            rest = &after[1..];
            continue;
        };
        let end = after.find('}').ok_or_else(|| Error::invalid(format!("Placeholder without a closing brace: {after}")))?;
        let token = &after[..=end];
        let (name, key) =
            after[prefix..end].split_once('/').filter(|(name, key)| valid_resource_name(name) && is_key(key)).ok_or_else(|| {
                Error::invalid(format!("Invalid placeholder {token}. Expected something like {{secret:postgres-credentials/password}}."))
            })?;
        found.push(Lookup { source, name: name.to_string(), key: key.to_string(), token: token.to_string() });
        rest = &after[end + 1..];
    }
    Ok(found)
}

pub struct Resolved {
    pub text: String,
    /// Does the text contain values from Secrets?
    pub sensitive: bool,
}

fn object_data(v: &Value, source: Source) -> HashMap<String, String> {
    match source {
        Source::ConfigMap => kube::text_pairs(v, "/data").into_iter().collect(),
        // Binary values (certificates, keystores) don't fit in a property line.
        Source::Secret => kube::secret_data(v).into_iter().filter_map(|(k, bytes)| Some((k, String::from_utf8(bytes).ok()?))).collect(),
    }
}

/// Fills in the ports and the values from the cluster.
pub async fn resolve(oc: &Oc, profile: &Profile) -> Result<Resolved, Error> {
    let preview = profile.properties();
    let wanted = lookups(&preview)?;
    let mut cache: HashMap<(Source, String), HashMap<String, String>> = HashMap::new();
    let mut text = preview;
    for lookup in &wanted {
        let id = (lookup.source, lookup.name.clone());
        if !cache.contains_key(&id) {
            let kind = if lookup.source == Source::Secret { "secret" } else { "configmap" };
            let object = kube::get_json(oc, &profile.context, &profile.namespace, &[kind, &lookup.name]).await?;
            cache.insert(id.clone(), object_data(&object, lookup.source));
        }
        let value = cache[&id]
            .get(&lookup.key)
            .ok_or_else(|| Error::other(format!("{} has no key “{}” that can be read as text.", lookup.name, lookup.key)))?;
        let value = value.trim_end_matches(['\r', '\n']);
        if value.contains('\n') {
            return Err(Error::other(format!("The value of {} has several lines and doesn't fit in a property.", lookup.token)));
        }
        text = text.replace(&lookup.token, value);
    }
    Ok(Resolved { text, sensitive: wanted.iter().any(|l| l.source == Source::Secret) })
}

/// Maps `~/…` to the home folder. Otherwise the path must be absolute.
/// On Windows that means `C:\…` or `\\server\…`, and `~\…` works too.
pub fn expand_path(path: &str) -> Result<PathBuf, Error> {
    let path = path.trim();
    let in_home = path.strip_prefix("~/").or_else(|| if cfg!(windows) { path.strip_prefix("~\\") } else { None });
    if let Some(rest) = in_home {
        return dirs::home_dir().map(|h| h.join(rest)).ok_or_else(|| Error::io("The home folder is not known."));
    }
    if Path::new(path).is_absolute() {
        return Ok(PathBuf::from(path));
    }
    if cfg!(windows) {
        Err(Error::invalid("The file path must be complete (like C:\\…) or start with ~\\."))
    } else {
        Err(Error::invalid("The file path must start with / or ~/."))
    }
}

/// Resolves the placeholders and writes the block to the profile's properties file.
pub async fn write(oc: &Oc, profile: &Profile) -> Result<PathBuf, Error> {
    if profile.properties_file.is_empty() {
        return Err(Error::invalid("This profile has no properties file set."));
    }
    let resolved = resolve(oc, profile).await?;
    write_file(&profile.properties_file, &profile.name, &resolved.text, resolved.sensitive)
}

/// Writes the block to the file. An existing file is only replaced if ocdeck wrote it.
fn write_file(path: &str, profile_name: &str, body: &str, sensitive: bool) -> Result<PathBuf, Error> {
    let target = expand_path(path)?;
    let err = |e: io::Error| disk::cannot_write(&target, e);
    match fs::File::open(&target) {
        Ok(existing) => {
            let mut first = String::new();
            io::BufReader::new(existing).read_line(&mut first).map_err(err)?;
            if !first.starts_with(MARKER) {
                return Err(Error::invalid(format!(
                    "{} already exists and was not written by ocdeck. Pick another file name.",
                    target.display()
                )));
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(err(e)),
    }
    let content = format!("{MARKER} profile “{profile_name}”. Written again on every start.\n{body}\n");
    disk::replace(&target, content.as_bytes(), sensitive)?;
    Ok(target)
}

#[cfg(test)]
#[path = "../tests/unit/props.tests.rs"]
mod tests;
