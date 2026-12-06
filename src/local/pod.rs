//! Der Container, wie er im Pod läuft: seine Variablen aus `env` und `envFrom`, Angaben über den Pod
//! und die Dateien aus ConfigMap- und Secret-Volumes.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use super::{
    paths::{safe_path, Mount},
    Inputs, LocalFile, Report, Var,
};
use crate::kube::{self, is_true, list, str_at, text};

/// Die ConfigMaps und Secrets, die der Container braucht.
pub fn sources(workload: &Value, container: &Value) -> (BTreeSet<String>, BTreeSet<String>) {
    let mut configmaps = BTreeSet::new();
    let mut secrets = BTreeSet::new();
    for e in list(container, "/env") {
        if let Some(n) = text(e, "/valueFrom/configMapKeyRef/name") {
            configmaps.insert(n);
        }
        if let Some(n) = text(e, "/valueFrom/secretKeyRef/name") {
            secrets.insert(n);
        }
    }
    for e in list(container, "/envFrom") {
        if let Some(n) = text(e, "/configMapRef/name") {
            configmaps.insert(n);
        }
        if let Some(n) = text(e, "/secretRef/name") {
            secrets.insert(n);
        }
    }
    for MountedVolume { volume, .. } in mounted_volumes(workload, container) {
        if let Some(n) = text(volume, "/configMap/name") {
            configmaps.insert(n);
        }
        if let Some(n) = text(volume, "/secret/secretName") {
            secrets.insert(n);
        }
        for s in list(volume, "/projected/sources") {
            if let Some(n) = text(s, "/configMap/name") {
                configmaps.insert(n);
            }
            if let Some(n) = text(s, "/secret/name") {
                secrets.insert(n);
            }
        }
    }
    (configmaps, secrets)
}

/// Ein Volume des Pods, das der Container einbindet.
struct MountedVolume<'a> {
    /// Der Eintrag in `volumeMounts`.
    mount: &'a Value,
    volume: &'a Value,
}

fn mounted_volumes<'a>(workload: &'a Value, container: &'a Value) -> Vec<MountedVolume<'a>> {
    list(container, "/volumeMounts")
        .filter_map(|mount| Some(MountedVolume { mount, volume: kube::named(workload, "/spec/template/spec/volumes", str_at(mount, "/name")?)? }))
        .collect()
}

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
            match inputs.configmaps.get(&name) {
                Some(cm) => {
                    for (k, v) in kube::text_pairs(cm, "/data") {
                        put(&mut vars, Var::new(format!("{prefix}{k}"), v, format!("ConfigMap {name}")));
                    }
                }
                None if optional("configMapRef") => {}
                None => report.note(format!("ConfigMap {name}"), "fehlt oder ist nicht lesbar"),
            }
        }
        if let Some(name) = text(source, "/secretRef/name") {
            match inputs.secrets.get(&name) {
                Some(secret) => {
                    for (k, v) in secret_texts(secret) {
                        match v {
                            Some(v) => put(&mut vars, Var { secret: true, ..Var::new(format!("{prefix}{k}"), v, format!("Secret {name}")) }),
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
            let value = expand(raw, |n| vars.get(n).map(|v| v.value.as_str()));
            put(&mut vars, Var::new(name, value, "Wert im Deployment"));
        } else if e.get("valueFrom").is_none() {
            put(&mut vars, Var::new(name, "", "Wert im Deployment"));
        } else {
            match value_from(inputs, &name, e) {
                Ok(Some(var)) => put(&mut vars, var),
                Ok(None) => {}
                Err(why) => report.skip(name, why),
            }
        }
    }
    vars
}

/// Die Variable `name` mit dem Wert aus `valueFrom`. `Ok(None)`: optional und nicht vorhanden.
fn value_from(inputs: &Inputs, name: &str, e: &Value) -> Result<Option<Var>, String> {
    let from = &e["valueFrom"];
    let optional = |kind: &str| is_true(from, &format!("/{kind}/optional"));
    if let (Some(cm), Some(key)) = (text(from, "/configMapKeyRef/name"), text(from, "/configMapKeyRef/key")) {
        let found = inputs.configmaps.get(&cm).and_then(|c| kube::text_pairs(c, "/data").into_iter().find(|(k, _)| *k == key));
        return match found {
            Some((_, v)) => Ok(Some(Var::new(name, v, format!("ConfigMap {cm}/{key}")))),
            None if optional("configMapKeyRef") => Ok(None),
            None => Err(format!("ConfigMap {cm}/{key} fehlt oder ist nicht lesbar")),
        };
    }
    if let (Some(secret), Some(key)) = (text(from, "/secretKeyRef/name"), text(from, "/secretKeyRef/key")) {
        let found = inputs.secrets.get(&secret).and_then(|s| secret_texts(s).remove(&key));
        return match found {
            Some(Some(v)) => Ok(Some(Var { secret: true, ..Var::new(name, v, format!("Secret {secret}/{key}")) })),
            Some(None) => Err(format!("binär, aus Secret {secret}/{key}")),
            None if optional("secretKeyRef") => Ok(None),
            None => Err(format!("Secret {secret}/{key} fehlt oder ist nicht lesbar")),
        };
    }
    if let Some(path) = text(from, "/fieldRef/fieldPath") {
        return field_value(inputs, &path).map(|v| Some(Var::new(name, v, format!("Pod: {path}"))));
    }
    if let Some(resource) = text(from, "/resourceFieldRef/resource") {
        return resource_value(inputs, from).map(|v| Some(Var::new(name, v, format!("Ressourcen: {resource}"))));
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
/// `$$` steht für ein `$`.
pub(super) fn expand<'v>(s: &str, defined: impl Fn(&str) -> Option<&'v str>) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(pos) = rest.find('$') {
        out.push_str(&rest[..pos]);
        let after = &rest[pos..];
        if after.starts_with("$$") {
            out.push('$');
            rest = &after[2..];
        } else if let Some(end) = after.strip_prefix("$(").and_then(|r| r.find(')')) {
            match defined(&after[2..2 + end]) {
                Some(v) => out.push_str(v),
                None => out.push_str(&after[..3 + end]),
            }
            rest = &after[3 + end..];
        } else {
            out.push('$');
            rest = &after[1..];
        }
    }
    out.push_str(rest);
    out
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
    for MountedVolume { mount, volume } in mounted_volumes(inputs.workload, inputs.container) {
        let Some(mount_path) = text(mount, "/mountPath").map(|p| p.trim_end_matches('/').to_string()).filter(|p| safe_path(p)) else {
            continue;
        };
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
        if let Some(name) = text(volume, "/configMap/name") {
            known = true;
            match inputs.configmaps.get(&name) {
                Some(cm) => add(volume.pointer("/configMap/items"), kube::configmap_data(cm), false),
                None => report.note(mount_path.clone(), format!("ConfigMap {name} fehlt oder ist nicht lesbar")),
            }
        }
        if let Some(name) = text(volume, "/secret/secretName") {
            known = true;
            match inputs.secrets.get(&name) {
                Some(s) => add(volume.pointer("/secret/items"), kube::secret_data(s), true),
                None => report.note(mount_path.clone(), format!("Secret {name} fehlt oder ist nicht lesbar")),
            }
        }
        for source in list(volume, "/projected/sources") {
            if let Some(name) = text(source, "/configMap/name") {
                known = true;
                if let Some(cm) = inputs.configmaps.get(&name) {
                    add(source.pointer("/configMap/items"), kube::configmap_data(cm), false);
                }
            }
            if let Some(name) = text(source, "/secret/name") {
                known = true;
                if let Some(s) = inputs.secrets.get(&name) {
                    add(source.pointer("/secret/items"), kube::secret_data(s), true);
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
    use std::collections::HashMap;

    use super::*;
    use crate::local::tests::fixture;

    #[test]
    fn expansion_follows_kubernetes() {
        let defined = HashMap::from([("A".to_string(), "1".to_string())]);
        assert_eq!(expand("$(A)-$(B)-$$(A)-$$-$x-$(", |n| defined.get(n).map(String::as_str)), "1-$(B)-$(A)-$-$x-$(");
    }

    #[test]
    fn quantities_read_like_kubernetes() {
        assert_eq!(quantity("1500m"), Some(1.5));
        assert_eq!(quantity("2Gi"), Some(2147483648.0));
    }

    #[test]
    fn needed_sources_are_listed() {
        let f = fixture();
        let (cms, secrets) = sources(&f.workload, f.container());
        assert_eq!(cms.into_iter().collect::<Vec<_>>(), vec!["checkout-config", "checkout-files", "missing-optional"]);
        assert_eq!(secrets.into_iter().collect::<Vec<_>>(), vec!["certs", "checkout-secrets", "db"]);
    }
}
