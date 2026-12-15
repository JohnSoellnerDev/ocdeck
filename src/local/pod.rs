//! The container as it runs in the pod. This covers its variables from `env` and `envFrom`, facts
//! about the pod and the files from ConfigMap and Secret volumes.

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

/// The container's variables as in the pod. First `envFrom`, then `env`, which overrides them.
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
                None => report.note(format!("ConfigMap {name}"), "is missing or can't be read"),
            }
        }
        if let Some(name) = text(source, "/secretRef/name") {
            match inputs.secret(&name, &mut report.missing) {
                Some(secret) => {
                    for (k, v) in secret_texts(secret) {
                        match v {
                            Some(v) => put(&mut vars, Var::new(format!("{prefix}{k}"), v, Origin::Secret { name: name.clone() })),
                            None => report.skip(format!("{prefix}{k}"), format!("binary, from Secret {name}")),
                        }
                    }
                }
                None if optional("secretRef") => {}
                None => report.note(format!("Secret {name}"), "is missing or can't be read"),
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

/// The variable `name` with the value from `valueFrom`. `Ok(None)` means optional and not there.
fn value_from(inputs: &Inputs, name: &str, e: &Value, missing: &mut Missing) -> Result<Option<Var>, String> {
    let from = &e["valueFrom"];
    let optional = |kind: &str| is_true(from, &format!("/{kind}/optional"));
    if let (Some(cm), Some(key)) = (text(from, "/configMapKeyRef/name"), text(from, "/configMapKeyRef/key")) {
        let found = inputs.configmap(&cm, missing).and_then(|c| kube::text_pairs(c, "/data").into_iter().find(|(k, _)| *k == key));
        return match found {
            Some((_, v)) => Ok(Some(Var::new(name, v, Origin::ConfigMap { name: cm }))),
            None if optional("configMapKeyRef") => Ok(None),
            None => Err(format!("ConfigMap {cm}/{key} is missing or can't be read")),
        };
    }
    if let (Some(secret), Some(key)) = (text(from, "/secretKeyRef/name"), text(from, "/secretKeyRef/key")) {
        let found = inputs.secret(&secret, missing).and_then(|s| secret_texts(s).remove(&key));
        return match found {
            Some(Some(v)) => Ok(Some(Var::new(name, v, Origin::Secret { name: secret }))),
            Some(None) => Err(format!("binary, from Secret {secret}/{key}")),
            None if optional("secretKeyRef") => Ok(None),
            None => Err(format!("Secret {secret}/{key} is missing or can't be read")),
        };
    }
    if let Some(path) = text(from, "/fieldRef/fieldPath") {
        return field_value(inputs, &path).map(|v| Some(Var::new(name, v, Origin::Pod)));
    }
    if text(from, "/resourceFieldRef/resource").is_some() {
        return resource_value(inputs, from).map(|v| Some(Var::new(name, v, Origin::Pod)));
    }
    Err("ocdeck doesn't know this kind of valueFrom".into())
}

/// The entries of a secret as text, with `None` where a value is binary.
fn secret_texts(secret: &Value) -> BTreeMap<String, Option<String>> {
    kube::secret_data(secret).into_iter().map(|(k, v)| (k, String::from_utf8(v).ok())).collect()
}

/// Facts about the pod, as they make sense on the machine.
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
        "metadata.name" => format!("{name}-local"),
        "metadata.namespace" => inputs.namespace.to_string(),
        "metadata.uid" => "local".into(),
        "spec.nodeName" => "local".into(),
        "spec.serviceAccountName" => template["spec"]["serviceAccountName"].as_str().unwrap_or("default").to_string(),
        "status.podIP" | "status.podIPs" | "status.hostIP" | "status.hostIPs" => "127.0.0.1".into(),
        other => return Err(format!("ocdeck doesn't know fieldRef {other}")),
    })
}

/// For `resourceFieldRef`, the container's limit or request, divided by `divisor` and rounded up.
fn resource_value(inputs: &Inputs, from: &Value) -> Result<String, String> {
    let resource = text(from, "/resourceFieldRef/resource").unwrap_or_default();
    let container = match text(from, "/resourceFieldRef/containerName") {
        Some(n) => kube::named(inputs.workload, "/spec/template/spec/containers", &n),
        None => Some(inputs.container),
    }
    .ok_or("the container doesn't exist")?;
    let (section, kind) = resource.split_once('.').ok_or("unknown resource")?;
    let raw = str_at(container, &format!("/resources/{section}/{kind}"))
        .ok_or_else(|| format!("{resource} is not set in the Deployment, so the pod gets a value from the node"))?;
    let value = quantity(raw).ok_or("unreadable quantity")?;
    let divisor = text(from, "/resourceFieldRef/divisor").and_then(|d| quantity(&d)).filter(|d| *d > 0.0).unwrap_or(1.0);
    Ok(((value / divisor) - 1e-9).ceil().max(0.0).to_string())
}

/// A Kubernetes quantity (`500m`, `512Mi`, `1G`, `2`) as a number.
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

/// `$(NAME)` the way Kubernetes does it. A variable set before replaces it, or else it stays as is.
/// `$$` stands for a `$`. The second value says whether a secret variable was put in.
pub(super) fn expand(s: &str, defined: &BTreeMap<String, Var>) -> (String, bool) {
    let mut out = String::with_capacity(s.len());
    let mut secret = false;
    let mut rest = s;
    while let Some(pos) = rest.find('$') {
        out.push_str(&rest[..pos]);
        let after = &rest[pos..];
        if let Some(stripped) = after.strip_prefix("$$") {
            out.push('$');
            rest = stripped;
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

/// A file in a volume, under its path in the volume.
struct VolumeFile {
    path: String,
    content: Vec<u8>,
    secret: bool,
}

/// The files from ConfigMap and Secret volumes and the mounts they are under.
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
        // The volume itself or the sources of a projected volume. They name the secret under
        // different keys.
        let sources =
            std::iter::once((volume, "/secret/secretName")).chain(list(volume, "/projected/sources").map(|s| (s, "/secret/name")));
        for (source, secret_name) in sources {
            if let Some(name) = text(source, "/configMap/name") {
                known = true;
                match inputs.configmap(&name, &mut report.missing) {
                    Some(cm) => add(source.pointer("/configMap/items"), kube::configmap_data(cm), false),
                    None if is_true(source, "/configMap/optional") => {}
                    None => report.note(mount_path.clone(), format!("ConfigMap {name} is missing or can't be read")),
                }
            }
            if let Some(name) = text(source, secret_name) {
                known = true;
                match inputs.secret(&name, &mut report.missing) {
                    Some(s) => add(source.pointer("/secret/items"), kube::secret_data(s), true),
                    None if is_true(source, "/secret/optional") => {}
                    None => report.note(mount_path.clone(), format!("Secret {name} is missing or can't be read")),
                }
            }
        }
        if !known {
            continue;
        }
        match text(mount, "/subPath").filter(|s| !s.is_empty()) {
            // Only one entry, and the mount path is the file itself.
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
            ("S".to_string(), Var::new("S", "secret", Origin::Secret { name: "s".into() })),
        ]);
        assert_eq!(expand("$(A)-$(B)-$$(A)-$$-$x-$(", &defined), ("1-$(B)-$(A)-$-$x-$(".to_string(), false));
        // What puts in a secret variable is secret itself. `$$(S)` puts in nothing.
        assert_eq!(expand("pw=$(S)", &defined), ("pw=secret".to_string(), true));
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
            {"configMap": {"name": "maybe", "optional": true}},
            {"secret": {"name": "present"}},
            {"serviceAccountToken": {"path": "token"}}
        ]}}]);
        let secrets = HashMap::from([("present".to_string(), json!({"data": {"x": b64("1")}}))]);
        let p = plan_of(&workload, &secrets);
        assert_eq!(p.files.iter().map(|f| f.pod_path.as_str()).collect::<Vec<_>>(), vec!["/all/x"]);
        // An optional source may be missing.
        let notes: Vec<&str> = p.notes.iter().filter(|n| n.about == "/all").map(|n| n.text.as_str()).collect();
        assert_eq!(notes, vec!["ConfigMap extra is missing or can't be read"]);
        assert!(p.missing.configmaps.contains("extra") && p.missing.secrets.is_empty());
    }
}
