//! Der Block für die application.properties: Platzhalter auflösen und in eine Datei schreiben.
//!
//! In einer Property-Zeile stehen bis zu drei Arten von Platzhaltern:
//! `{port}` (lokaler Port des Forwards), `{secret:NAME/SCHLÜSSEL}` und
//! `{configmap:NAME/SCHLÜSSEL}` (Werte aus dem Namespace des Profils).

use std::{
    collections::HashMap,
    fs,
    io::{self, BufRead},
    path::{Path, PathBuf},
};

use base64::Engine;
use serde_json::Value;

use crate::{
    oc::{Oc, OcError},
    profiles::Profile,
};

/// Erste Zeile jeder von ocdeck geschriebenen Datei. Daran erkennt ocdeck seine eigenen Dateien wieder.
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
    /// Der Platzhalter, wie er im Text steht.
    pub token: String,
}

fn is_dns_name(s: &str) -> bool {
    let edge = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit();
    !s.is_empty() && s.len() <= 253 && s.starts_with(edge) && s.ends_with(edge) && s.chars().all(|c| edge(c) || c == '-' || c == '.')
}

fn is_key(s: &str) -> bool {
    !s.is_empty() && s.len() <= 253 && s.chars().all(|c| c.is_ascii_alphanumeric() || "-._".contains(c))
}

/// Findet alle Platzhalter für Secrets und ConfigMaps. Fehlerhaft geschriebene sind ein Fehler,
/// damit sie nicht unbemerkt als Text in der Datei landen.
pub fn lookups(text: &str) -> Result<Vec<Lookup>, String> {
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
        let end = after.find('}').ok_or_else(|| format!("Platzhalter ohne schließende Klammer: {after}"))?;
        let token = &after[..=end];
        let (name, key) = after[prefix..end]
            .split_once('/')
            .filter(|(name, key)| is_dns_name(name) && is_key(key))
            .ok_or_else(|| format!("Ungültiger Platzhalter {token}. Erwartet wird z. B. {{secret:postgres-credentials/password}}."))?;
        found.push(Lookup { source, name: name.to_string(), key: key.to_string(), token: token.to_string() });
        rest = &after[end + 1..];
    }
    Ok(found)
}

pub struct Resolved {
    pub text: String,
    /// Enthält der Text Werte aus Secrets?
    pub sensitive: bool,
}

fn object_data(json: &str, source: Source) -> Result<HashMap<String, String>, String> {
    let v: Value = serde_json::from_str(json).map_err(|e| format!("Unerwartete Ausgabe von oc: {e}"))?;
    let mut out = HashMap::new();
    for (key, value) in v.get("data").and_then(Value::as_object).into_iter().flatten() {
        let Some(raw) = value.as_str() else { continue };
        let text = match source {
            Source::ConfigMap => raw.to_string(),
            Source::Secret => {
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(raw)
                    .map_err(|_| format!("Der Wert von „{key}“ ist nicht lesbar kodiert."))?;
                match String::from_utf8(bytes) {
                    Ok(t) => t,
                    // Binäre Werte (Zertifikate, Keystores) passen nicht in eine Property-Zeile.
                    Err(_) => continue,
                }
            }
        };
        out.insert(key.clone(), text);
    }
    Ok(out)
}

/// Setzt Ports und die Werte aus dem Cluster ein.
pub async fn resolve(oc: &Oc, profile: &Profile) -> Result<Resolved, OcError> {
    let preview = profile.properties();
    let wanted = lookups(&preview).map_err(OcError::other)?;
    let ns = format!("--namespace={}", profile.namespace);
    let mut cache: HashMap<(Source, String), HashMap<String, String>> = HashMap::new();
    let mut text = preview;
    for lookup in &wanted {
        let id = (lookup.source, lookup.name.clone());
        if !cache.contains_key(&id) {
            let kind = if lookup.source == Source::Secret { "secret" } else { "configmap" };
            let json = oc.run(Some(&profile.context), &["get", kind, &lookup.name, &ns, "-o", "json"]).await?;
            cache.insert(id.clone(), object_data(&json, lookup.source).map_err(OcError::other)?);
        }
        let value = cache[&id]
            .get(&lookup.key)
            .ok_or_else(|| OcError::other(format!("{} hat keinen als Text lesbaren Schlüssel „{}“.", lookup.name, lookup.key)))?;
        let value = value.trim_end_matches(['\r', '\n']);
        if value.contains('\n') {
            return Err(OcError::other(format!("Der Wert von {} ist mehrzeilig und passt nicht in eine Property.", lookup.token)));
        }
        text = text.replace(&lookup.token, value);
    }
    Ok(Resolved { text, sensitive: wanted.iter().any(|l| l.source == Source::Secret) })
}

/// `~/…` auf den Benutzerordner abbilden; sonst muss der Pfad absolut sein.
/// Auf Windows heißt das `C:\…` oder `\\server\…`, und `~\…` geht auch.
pub fn expand_path(path: &str) -> Result<PathBuf, String> {
    let path = path.trim();
    let in_home = path.strip_prefix("~/").or_else(|| if cfg!(windows) { path.strip_prefix("~\\") } else { None });
    if let Some(rest) = in_home {
        return dirs::home_dir().map(|h| h.join(rest)).ok_or_else(|| "Der Benutzerordner ist nicht bekannt.".to_string());
    }
    if Path::new(path).is_absolute() {
        return Ok(PathBuf::from(path));
    }
    if cfg!(windows) {
        Err("Der Dateipfad muss vollständig sein (etwa C:\\…) oder mit ~\\ beginnen.".into())
    } else {
        Err("Der Dateipfad muss mit / oder ~/ beginnen.".into())
    }
}

/// Schreibt den Block in die Datei. Eine vorhandene Datei wird nur ersetzt, wenn sie von ocdeck stammt.
pub fn write_file(path: &str, profile_name: &str, body: &str, sensitive: bool) -> Result<PathBuf, String> {
    let target = expand_path(path)?;
    let err = |e: io::Error| format!("{} lässt sich nicht schreiben: {e}", target.display());
    match fs::File::open(&target) {
        Ok(existing) => {
            let mut first = String::new();
            io::BufReader::new(existing).read_line(&mut first).map_err(err)?;
            if !first.starts_with(MARKER) {
                return Err(format!(
                    "{} gibt es schon und stammt nicht von ocdeck. Bitte einen anderen Dateinamen wählen.",
                    target.display()
                ));
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(err(e)),
    }
    let content = format!("{MARKER} Profil „{profile_name}“. Wird bei jedem Start neu geschrieben.\n{body}\n");
    let tmp = target.with_extension("ocdeck-tmp");
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    if sensitive {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    #[cfg(not(unix))]
    let _ = sensitive;
    use std::io::Write;
    options.open(&tmp).and_then(|mut f| f.write_all(content.as_bytes())).map_err(err)?;
    fs::rename(&tmp, &target).map_err(err)?;
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placeholders_are_found_and_malformed_ones_rejected() {
        let found = lookups("a={secret:pg-credentials/password}&b={configmap:app.config/LOG_LEVEL}&p={port}").unwrap();
        assert_eq!(found.len(), 2);
        assert_eq!((found[0].source, found[0].name.as_str(), found[0].key.as_str()), (Source::Secret, "pg-credentials", "password"));
        assert_eq!(found[1].token, "{configmap:app.config/LOG_LEVEL}");
        assert!(lookups("x={port} und {irgendwas}").unwrap().is_empty());
        assert!(lookups("x={secret:ohne-schluessel}").is_err());
        assert!(lookups("x={secret:Name/k}").is_err());
        assert!(lookups("x={secret:a/b").is_err());
        assert!(lookups("x={secret:a/b c}").is_err());
    }

    #[test]
    fn secrets_are_decoded_and_binary_values_skipped() {
        let json = r#"{"data":{"password":"czNjcjN0Cg==","keystore":"//79/A=="}}"#;
        let data = object_data(json, Source::Secret).unwrap();
        assert_eq!(data.get("password").map(String::as_str), Some("s3cr3t\n"));
        assert!(!data.contains_key("keystore"));
        let cm = object_data(r#"{"data":{"LOG_LEVEL":"INFO"}}"#, Source::ConfigMap).unwrap();
        assert_eq!(cm["LOG_LEVEL"], "INFO");
    }

    #[test]
    fn only_files_written_by_ocdeck_are_replaced() {
        let dir = std::env::temp_dir().join(format!("ocdeck-props-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&dir).unwrap();
        let own = dir.join("application-local.properties");
        let own_path = own.to_str().unwrap();
        write_file(own_path, "SIT", "a=1", false).unwrap();
        write_file(own_path, "SIT", "a=2", true).unwrap();
        let text = fs::read_to_string(&own).unwrap();
        assert!(text.starts_with("# ocdeck:") && text.ends_with("a=2\n"), "{text}");

        let foreign = dir.join("application.properties");
        fs::write(&foreign, "spring.application.name=payments\n").unwrap();
        let refused = write_file(foreign.to_str().unwrap(), "SIT", "a=1", false).unwrap_err();
        assert!(refused.contains("stammt nicht von ocdeck"), "{refused}");
        assert_eq!(fs::read_to_string(&foreign).unwrap(), "spring.application.name=payments\n");

        assert!(write_file("relativ/pfad.properties", "SIT", "a=1", false).is_err());
        assert!(write_file(dir.join("gibt/es/nicht.properties").to_str().unwrap(), "SIT", "a=1", false).is_err());
        fs::remove_dir_all(dir).unwrap();
    }
}
