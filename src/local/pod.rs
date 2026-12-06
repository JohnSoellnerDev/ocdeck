//! Der Container, wie er im Pod läuft: seine Variablen aus `env` und `envFrom`, Angaben über den Pod
//! und die Dateien aus ConfigMap- und Secret-Volumes.

use std::collections::BTreeMap;

use serde_json::Value;

use super::{
    paths::{safe_path, Mount},
    Inputs, LocalFile, Missing, Origin, Report, Var,
};
use crate::kube::{self, is_true, list, str_at, text};

fn put(vars: &mut BTreeMap<String, Var>, var: Var) {
    vars.insert(var.name.clone(), var);
}

/// Die Variablen des Containers wie im Pod: erst `envFrom`, dann `env`, das sie überschreibt.
pub(super) fn env_vars(inputs: &Inputs, report: &mut Report) -> BTreeMap<String, Var> {
    let mut vars: BTreeMap<String, Var> = BTreeMap::new();
    for source in list(inputs.container, "/envFrom") {
        let prefix = text(source, "/prefix").unwrap_or_default();
        let optional = |kind: &str| is_true(source, &format!("/{kind}/optional"));
        if let Some(name) = text(source, "/configMapRef/name") {
            match inputs.configmap(&name, &mut report.missing) {
                Some(cm) => {
                    for (k, v) in kube::text_pairs(cm, "/data") {
                        put(&mut vars, Var::new(format!("{prefix}{k}"), v, Origin::ConfigMap { name: name.clone() }));
                    }
                }
                None if optional("configMapRef") => {}
                None => report.note(format!("ConfigMap {name}"), "fehlt oder ist nicht lesbar"),
            }
        }
        if let Some(name) = text(source, "/secretRef/name") {
            match inputs.secret(&name, &mut report.missing) {
                Some(secret) => {
                    for (k, v) in secret_texts(secret) {
                        match v {
                            Some(v) => put(&mut vars, Var::new(format!("{prefix}{k}"), v, Origin::Secret { name: name.clone() })),
                            None => report.skip(format!("{prefix}{k}"), format!("binär, aus Secret {name}")),
                        }
                    }
                }
                None if optional("secretRef") => {}
                None => report.note(format!("Secret {name}"), "fehlt oder ist nicht lesbar"),
            }
        }
    }
    for e in list(inputs.container, "/env") {
        let Some(name) = text(e, "/name") else { continue };
        if let Some(raw) = str_at(e, "/value") {
            let (value, secret) = expand(raw, &vars);
            put(&mut vars, Var { secret, ..Var::new(name, value, Origin::Workload) });
        } else if e.get("valueFrom").is_none() {
            put(&mut vars, Var::new(name, "", Origin::Workload));
        } else {
            match value_from(inputs, &name, e, &mut report.missing) {
                Ok(Some(var)) => put(&mut vars, var),
                Ok(None) => {}
                Err(why) => report.skip(name, why),
            }
        }
    }
    vars
}

/// Die Variable `name` mit dem Wert aus `valueFrom`. `Ok(None)`: optional und nicht vorhanden.
fn value_from(inputs: &Inputs, name: &str, e: &Value, missing: &mut Missing) -> Result<Option<Var>, String> {
    let from = &e["valueFrom"];
    let optional = |kind: &str| is_true(from, &format!("/{kind}/optional"));
    if let (Some(cm), Some(key)) = (text(from, "/configMapKeyRef/name"), text(from, "/configMapKeyRef/key")) {
        let found = inputs.configmap(&cm, missing).and_then(|c| kube::text_pairs(c, "/data").into_iter().find(|(k, _)| *k == key));
        return match found {
            Some((_, v)) => Ok(Some(Var::new(name, v, Origin::ConfigMap { name: cm }))),
            None if optional("configMapKeyRef") => Ok(None),
            None => Err(format!("ConfigMap {cm}/{key} fehlt oder ist nicht lesbar")),
        };
    }
    if let (Some(secret), Some(key)) = (text(from, "/secretKeyRef/name"), text(from, "/secretKeyRef/key")) {
        let found = inputs.secret(&secret, missing).and_then(|s| secret_texts(s).remove(&key));
        return match found {
            Some(Some(v)) => Ok(Some(Var::new(name, v, Origin::Secret { name: secret }))),
            Some(None) => Err(format!("binär, aus Secret {secret}/{key}")),
            None if optional("secretKeyRef") => Ok(None),
            None => Err(format!("Secret {secret}/{key} fehlt oder ist nicht lesbar")),
        };
    }
    if let Some(path) = text(from, "/fieldRef/fieldPath") {
        return field_value(inputs, &path).map(|v| Some(Var::new(name, v, Origin::Pod)));
    }
    if text(from, "/resourceFieldRef/resource").is_some() {
        return resource_value(inputs, from).map(|v| Some(Var::new(name, v, Origin::Pod)));
    }
    Err("diese Art von valueFrom kennt ocdeck nicht".into())
}

/// Die Einträge eines Secrets als Text; `None`, wenn ein Wert binär ist.
fn secret_texts(secret: &Value) -> BTreeMap<String, Option<String>> {
    kube::secret_data(secret).into_iter().map(|(k, v)| (k, String::from_utf8(v).ok())).collect()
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
        Some(n) => kube::named(inputs.workload, "/spec/template/spec/containers", &n),
        None => Some(inputs.container),
    }
    .ok_or("den Container gibt es nicht")?;
    let (section, kind) = resource.split_once('.').ok_or("unbekannte Ressource")?;
    let raw = str_at(container, &format!("/resources/{section}/{kind}")).ok_or_else(|| {
        format!("{resource} ist im Deployment nicht gesetzt, im Pod gilt dann ein Wert des Knotens")
    })?;
    let value = quantity(raw).ok_or("unlesbare Menge")?;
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

/// `$(NAME)` wie Kubernetes: durch eine vorher gesetzte Variable ersetzt, sonst unverändert;
/// `$$` steht für ein `$`. Der zweite Wert sagt, ob dabei eine geheime Variable eingesetzt wurde.
pub(super) fn expand(s: &str, defined: &BTreeMap<String, Var>) -> (String, bool) {
    let mut out = String::with_capacity(s.len());
    let mut secret = false;
    let mut rest = s;
    while let Some(pos) = rest.find('$') {
        out.push_str(&rest[..pos]);
        let after = &rest[pos..];
        if after.starts_with("$$") {
            out.push('$');
            rest = &after[2..];
        } else if let Some(end) = after.strip_prefix("$(").and_then(|r| r.find(')')) {
            match defined.get(&after[2..2 + end]) {
                Some(v) => {
                    out.push_str(&v.value);
                    secret |= v.secret;
                }
                None => out.push_str(&after[..3 + end]),
            }
            rest = &after[3 + end..];
        } else {
            out.push('$');
            rest = &after[1..];
        }
    }
    out.push_str(rest);
    (out, secret)
}

/// Eine Datei in einem Volume, unter ihrem Pfad im Volume.
struct VolumeFile {
    path: String,
    content: Vec<u8>,
    secret: bool,
}

/// Die Dateien aus ConfigMap- und Secret-Volumes und die Mounts, unter denen sie liegen.
pub(super) fn mounted_files(inputs: &Inputs, report: &mut Report) -> (Vec<LocalFile>, Vec<Mount>) {
    let mut files = Vec::new();
    let mut mounts = Vec::new();
    for mount in list(inputs.container, "/volumeMounts") {
        let volume = str_at(mount, "/name").and_then(|name| kube::named(inputs.workload, "/spec/template/spec/volumes", name));
        let mount_path = text(mount, "/mountPath").map(|p| p.trim_end_matches('/').to_string()).filter(|p| safe_path(p));
        let (Some(volume), Some(mount_path)) = (volume, mount_path) else { continue };
        let mut entries: Vec<VolumeFile> = Vec::new();
        let mut known = false;
        let mut add = |items: Option<&Value>, data: BTreeMap<String, Vec<u8>>, secret: bool| {
            let items: Vec<&Value> = items.and_then(Value::as_array).into_iter().flatten().collect();
            for (key, content) in data {
                if items.is_empty() {
                    entries.push(VolumeFile { path: key, content, secret });
                } else if let Some(item) = items.iter().find(|i| str_at(i, "/key") == Some(key.as_str())) {
                    entries.push(VolumeFile { path: text(item, "/path").unwrap_or(key), content, secret });
                }
            }
        };
        // Das Volume selbst oder die Quellen eines projected Volumes; den Namen des Secrets nennen sie
        // unter verschiedenen Schlüsseln.
        let sources = std::iter::once((volume, "/secret/secretName")).chain(list(volume, "/projected/sources").map(|s| (s, "/secret/name")));
        for (source, secret_name) in sources {
            if let Some(name) = text(source, "/configMap/name") {
                known = true;
                match inputs.configmap(&name, &mut report.missing) {
                    Some(cm) => add(source.pointer("/configMap/items"), kube::configmap_data(cm), false),
                    None if is_true(source, "/configMap/optional") => {}
                    None => report.note(mount_path.clone(), format!("ConfigMap {name} fehlt oder ist nicht lesbar")),
                }
            }
            if let Some(name) = text(source, secret_name) {
                known = true;
                match inputs.secret(&name, &mut report.missing) {
                    Some(s) => add(source.pointer("/secret/items"), kube::secret_data(s), true),
                    None if is_true(source, "/secret/optional") => {}
                    None => report.note(mount_path.clone(), format!("Secret {name} fehlt oder ist nicht lesbar")),
                }
            }
        }
        if !known {
            continue;
        }
        match text(mount, "/subPath").filter(|s| !s.is_empty()) {
            // Nur ein Eintrag, und der Mount-Pfad ist die Datei selbst.
            Some(sub) => {
                if let Some(f) = entries.into_iter().find(|f| f.path == sub) {
                    files.push(LocalFile { pod_path: mount_path.clone(), secret: f.secret, content: f.content });
                    mounts.push(Mount { path: mount_path, dir: false });
                }
            }
            None => {
                for f in entries {
                    let pod_path = format!("{mount_path}/{}", f.path);
                    if safe_path(&pod_path) {
                        files.push(LocalFile { pod_path, secret: f.secret, content: f.content });
                    }
                }
                mounts.push(Mount { path: mount_path, dir: true });
            }
        }
    }
    (files, mounts)
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeSet, HashMap};

    use serde_json::json;

    use super::*;
    use crate::local::tests::{b64, fixture, plan_of, with_env};

    #[test]
    fn expansion_follows_kubernetes() {
        let defined = BTreeMap::from([
            ("A".to_string(), Var::new("A", "1", Origin::Workload)),
            ("S".to_string(), Var::new("S", "geheim", Origin::Secret { name: "s".into() })),
        ]);
        assert_eq!(expand("$(A)-$(B)-$$(A)-$$-$x-$(", &defined), ("1-$(B)-$(A)-$-$x-$(".to_string(), false));
        // Was eine geheime Variable einsetzt, ist selbst geheim; `$$(S)` setzt nichts ein.
        assert_eq!(expand("pw=$(S)", &defined), ("pw=geheim".to_string(), true));
        assert_eq!(expand("$$(S)", &defined), ("$(S)".to_string(), false));
    }

    #[test]
    fn quantities_read_like_kubernetes() {
        assert_eq!(quantity("1500m"), Some(1.5));
        assert_eq!(quantity("2Gi"), Some(2147483648.0));
    }

    #[test]
    fn configmaps_and_secrets_the_plan_lacks_are_missing() {
        let p = plan_of(&fixture().workload, &HashMap::new());
        let names = |list: &[&str]| list.iter().map(|n| n.to_string()).collect::<BTreeSet<_>>();
        assert_eq!(p.missing.configmaps, names(&["checkout-config", "checkout-files", "missing-optional"]));
        assert_eq!(p.missing.secrets, names(&["certs", "checkout-secrets", "db"]));
    }

    #[test]
    fn a_projected_volume_notes_a_source_it_lacks() {
        let mut workload = with_env(json!([]));
        let spec = &mut workload["spec"]["template"]["spec"];
        spec["containers"][0]["volumeMounts"] = json!([{"name": "all", "mountPath": "/all"}]);
        spec["volumes"] = json!([{"name": "all", "projected": {"sources": [
            {"configMap": {"name": "extra"}},
            {"configMap": {"name": "vielleicht", "optional": true}},
            {"secret": {"name": "da"}},
            {"serviceAccountToken": {"path": "token"}}
        ]}}]);
        let secrets = HashMap::from([("da".to_string(), json!({"data": {"x": b64("1")}}))]);
        let p = plan_of(&workload, &secrets);
        assert_eq!(p.files.iter().map(|f| f.pod_path.as_str()).collect::<Vec<_>>(), vec!["/all/x"]);
        // Eine optionale Quelle darf fehlen.
        let notes: Vec<&str> = p.notes.iter().filter(|n| n.about == "/all").map(|n| n.text.as_str()).collect();
        assert_eq!(notes, vec!["ConfigMap extra fehlt oder ist nicht lesbar"]);
        assert!(p.missing.configmaps.contains("extra") && p.missing.secrets.is_empty());
    }
}
