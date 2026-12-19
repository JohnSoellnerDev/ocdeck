//! Redirecting traffic from the cluster to the app on the machine.
//!
//! For this ocdeck changes the deployment, much like for debugging. The container runs the relay
//! (`relay/OcdeckRelay.java`) instead of the app, with the same image, labels and ports. Service,
//! route and other pods stay as they are. The relay hands every connection to ocdeck through
//! `oc port-forward`, and ocdeck passes it on to the app on `localhost`.
//!
//! The relay's class gets into the pod through a ConfigMap and runs with the Java from the image, so
//! no other image is needed. The readiness probe asks the relay whether the local app answers. Until
//! it runs, the old pod serves the requests, after that the new one. Liveness and startup probes are
//! taken out, so a breakpoint on the machine doesn't cause a restart. One pod runs. If the container
//! has no ports (a queue consumer, for example), the workload goes to 0 pods instead.
//!
//! The old state is in the annotation `ocdeck/local-before`, with the user who redirected. “Back to
//! the cluster” restores it, also from another ocdeck.

pub mod live;
pub mod tunnel;

use std::{collections::BTreeMap, path::Path};

use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{
    kube::{self, i64_at, list, port_at, str_at, text, u64_at, PortRef, WorkloadKind, WorkloadRef},
    local::JVM_VARS,
    oc::{now_ms, Oc},
    rework::{self, Remembered},
    Error,
};

/// The compiled class of the relay (see `relay/OcdeckRelay.java`).
const RELAY_CLASS: &[u8] = include_bytes!("../../relay/OcdeckRelay.class");
const CLASS_NAME: &str = "OcdeckRelay";
const VOLUME: &str = "ocdeck-relay";
const MOUNT: &str = "/ocdeck-relay";
/// First candidate for the tunnel and health port in the pod.
const FIRST_PORT: u16 = 47990;
/// The container fields the relay replaces or takes out. `Relay` remembers what they were, and they
/// come back like that when the workload is brought back.
const REPLACED: [&str; 6] = ["command", "args", "readinessProbe", "livenessProbe", "startupProbe", "lifecycle"];

/// The state before the redirect, as far as ocdeck changes it, stored as JSON in `rework::REDIRECT`.
/// The fields of `Relay` are flat next to it there, the way every version of ocdeck reads and writes
/// them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Before {
    container: String,
    /// Who redirected (`oc whoami`).
    pub user: String,
    /// Since when, in milliseconds since 1970.
    pub since: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    replicas: Option<u64>,
    /// `None` means the container has no ports and the workload is only at 0 pods.
    #[serde(flatten)]
    pub relay: Option<Relay>,
}

/// The relay in the pod, with its ports and what it replaces in the container.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Relay {
    /// Ports of the app the relay listens on.
    pub ports: Vec<u16>,
    /// Port where the readiness of the local app is measured.
    pub ready: u16,
    pub tunnel: u16,
    health: u16,
    /// The `env` entries for `JVM_VARS` as they were before.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    env: Vec<Value>,
    /// The fields from `REPLACED` as they were before.
    #[serde(flatten)]
    replaced: BTreeMap<String, Value>,
}

impl Remembered for Before {
    const KEY: &'static str = rework::REDIRECT;

    fn decode(text: &str) -> Option<Self> {
        let before: Self = serde_json::from_str(text).ok()?;
        // Without a relay the ports are missing or empty. Every version of ocdeck reads both as
        // “only stopped”.
        Some(Self { relay: before.relay.filter(|r| !r.ports.is_empty()), ..before })
    }

    fn encode(&self) -> String {
        rework::to_json(self)
    }
}

/// Who has redirected right now, for the list of workloads.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Mark {
    pub user: String,
    pub since: u64,
    /// Without ports, the pods are only stopped.
    pub stopped_only: bool,
}

pub fn mark(workload: &Value) -> Option<Mark> {
    Before::of(workload).map(|b| Mark { user: b.user, since: b.since, stopped_only: b.relay.is_none() })
}

/// Name of the ConfigMap with the relay for a workload.
fn configmap_name(workload_name: &str) -> String {
    let mut name = format!("ocdeck-relay-{workload_name}");
    // A name in the cluster has at most 253 characters. The limit here stays as it is, because ocdeck
    // finds the ConfigMap of a running redirect again by its name.
    name.truncate(240);
    name.trim_end_matches(['-', '.']).to_string()
}

/// The ConfigMap with the class. It belongs to the workload and goes away with it.
fn configmap(workload: &Value) -> Value {
    let name = text(workload, "/metadata/name").unwrap_or_default();
    let mut metadata = json!({"name": configmap_name(&name), "labels": {"app.kubernetes.io/managed-by": "ocdeck"}});
    if let (Some(api), Some(kind), Some(uid)) = (text(workload, "/apiVersion"), text(workload, "/kind"), text(workload, "/metadata/uid")) {
        metadata["ownerReferences"] = json!([{"apiVersion": api, "kind": kind, "name": name, "uid": uid}]);
    }
    json!({
        "apiVersion": "v1",
        "kind": "ConfigMap",
        "metadata": metadata,
        "binaryData": {format!("{CLASS_NAME}.class"): base64::engine::general_purpose::STANDARD.encode(RELAY_CLASS)},
    })
}

/// Port of a probe as a number. Named ports are resolved through the container's ports.
fn probe_port(probe: &Value, container: &Value) -> Option<u16> {
    let port = ["/httpGet/port", "/tcpSocket/port", "/grpc/port"].iter().find_map(|p| PortRef::at(probe, p))?;
    port.resolve(list(container, "/ports"))
}

/// The app's ports. These are all TCP ports of the container and the ports of its probes.
pub fn app_ports(container: &Value) -> Vec<u16> {
    let mut ports: Vec<u16> = list(container, "/ports")
        .filter(|p| str_at(p, "/protocol").is_none_or(|proto| proto == "TCP"))
        .filter_map(|p| port_at(p, "/containerPort"))
        .collect();
    for key in ["readinessProbe", "livenessProbe", "startupProbe"] {
        if let Some(port) = container.get(key).and_then(|p| probe_port(p, container)) {
            if !ports.contains(&port) {
                ports.push(port);
            }
        }
    }
    ports
}

/// Port where ocdeck measures whether the app is ready. It is the readiness probe's port, otherwise
/// the startup probe's, then the liveness probe's, otherwise `fallback`.
fn ready_port(container: &Value, fallback: u16) -> u16 {
    ["readinessProbe", "startupProbe", "livenessProbe"]
        .iter()
        .find_map(|k| container.get(*k).and_then(|p| probe_port(p, container)))
        .unwrap_or(fallback)
}

/// Java from the app's command if a path is there, otherwise `java` from the image's PATH.
fn java_of(container: &Value) -> &str {
    str_at(container, "/command/0").filter(|c| *c == "java" || c.ends_with("/java")).unwrap_or("java")
}

/// Is this `env` entry for one of the `JVM_VARS`?
fn is_jvm_var(entry: &Value) -> bool {
    str_at(entry, "/name").is_some_and(|n| JVM_VARS.contains(&n))
}

impl Relay {
    /// The relay in place of `container`, listening on `ports` (not empty).
    fn new(container: &Value, ports: Vec<u16>) -> Self {
        let mut free = (FIRST_PORT..u16::MAX).filter(|p| !ports.contains(p));
        Self {
            tunnel: free.next().unwrap_or(FIRST_PORT),
            health: free.next().unwrap_or(FIRST_PORT + 1),
            ready: ready_port(container, ports[0]),
            env: list(container, "/env").filter(|e| is_jvm_var(e)).cloned().collect(),
            replaced: rework::save_fields(container, &REPLACED),
            ports,
        }
    }

    /// The container in the redirect patch. It starts the relay instead of the app.
    fn in_place_of(&self, container: &Value) -> Value {
        // The relay should be up fast and cost the pod little. So it gets a small heap, a small stack
        // per thread (it has one thread per connection), a simple GC and only the fast JIT. Without
        // PerfData the JVM writes nothing to /tmp.
        let mut command: Vec<String> = [
            java_of(container),
            "-XX:+UseSerialGC",
            "-Xmx32m",
            "-Xss512k",
            "-XX:TieredStopAtLevel=1",
            "-XX:-UsePerfData",
            "-cp",
            MOUNT,
            CLASS_NAME,
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        command.extend([self.tunnel, self.health, self.ready].iter().chain(&self.ports).map(u16::to_string));
        // Not ready only after three failures. A single slow answer (when the node is busy or tunnels
        // break off, for example, see `notReady` in `OcdeckRelay`) should not interrupt the service
        // for everyone.
        let readiness = json!({
            "httpGet": {"path": "/ocdeck/ready", "port": self.health},
            "periodSeconds": 2,
            "timeoutSeconds": 5,
            "failureThreshold": 3,
            "successThreshold": 1
        });
        let mut c = json!({
            "name": text(container, "/name").unwrap_or_default(),
            // The relay's JVM reads these variables too. Another GC or an agent of the app would make it
            // crash. Empty also hides values from `envFrom` and the image.
            "env": JVM_VARS.iter().map(|n| rework::set_env(n, Some(""))).collect::<Vec<_>>(),
            "volumeMounts": [{"name": VOLUME, "mountPath": MOUNT, "readOnly": true}]
        });
        // Of `REPLACED` the relay only sets the command and the readiness probe. The rest belongs to the
        // app and is dropped.
        for key in REPLACED {
            c[key] = Value::Null;
        }
        c["command"] = json!(command);
        c["readinessProbe"] = rework::replacing(&readiness, container.get("readinessProbe"));
        c
    }

    /// The entries for `JVM_VARS` as before, as part of a strategic merge patch. What was there comes
    /// back exactly like that, and what was missing is deleted.
    fn original_env(&self) -> Vec<Value> {
        JVM_VARS
            .iter()
            .map(|name| match self.env.iter().find(|e| str_at(e, "/name") == Some(*name)) {
                Some(entry) => {
                    let mut e = entry.clone();
                    for key in ["value", "valueFrom"] {
                        if e.get(key).is_none() {
                            e[key] = Value::Null;
                        }
                    }
                    e
                }
                None => rework::set_env(name, None),
            })
            .collect()
    }
}

/// The patch (strategic merge) for the redirect, and the old state. `Ok(None)` as the patch means this
/// user has redirected it already.
fn start_patch(workload: &Value, user: &str, now: u64) -> Result<(Option<Value>, Before), Error> {
    let active =
        rework::Active { debug: crate::debug::is_active(workload), redirect: rework::redirect_owner(workload), ..Default::default() };
    rework::allow(&active, rework::Action::Redirect { user })?;
    if let Some(b) = Before::of(workload) {
        return Ok((None, b));
    }
    let container = kube::app_container(workload)?;
    let ports = app_ports(container);
    let relay = (!ports.is_empty()).then(|| Relay::new(container, ports));
    let mut patch = json!({"spec": {"replicas": 0}});
    if let Some(relay) = &relay {
        let cm = configmap_name(&text(workload, "/metadata/name").unwrap_or_default());
        patch["spec"] = json!({"replicas": 1, "template": {"spec": {
            "containers": [relay.in_place_of(container)],
            "volumes": [{"name": VOLUME, "configMap": {"name": cm}}]
        }}});
    }
    let old = Before {
        container: text(container, "/name").unwrap_or_default(),
        user: user.to_string(),
        since: now,
        replicas: u64_at(workload, "/spec/replicas").or(Some(1)),
        relay,
    };
    old.remember(&mut patch);
    Ok((Some(patch), old))
}

/// The patch that brings the workload back. Everything is as before, and the annotation goes. If
/// neither the remembered container nor one with the relay can be found, the replica count, volume
/// and annotation still come back. `None` means it is not redirected.
fn stop_patch(workload: &Value) -> Option<Value> {
    let old = Before::of(workload)?;
    let mut patch = json!({"spec": {}});
    if let Some(r) = old.replicas {
        patch["spec"]["replicas"] = json!(r);
    }
    if let Some(relay) = &old.relay {
        let mut spec = json!({"volumes": [{"name": VOLUME, "$patch": "delete"}]});
        if let Some(current) = rework::container(workload, Some(&old.container), runs_relay) {
            let mut c = json!({
                "name": text(current, "/name").unwrap_or_default(),
                "env": relay.original_env(),
                "volumeMounts": [{"mountPath": MOUNT, "$patch": "delete"}]
            });
            rework::restore_fields(&mut c, &REPLACED, &relay.replaced, current);
            spec["containers"] = json!([c]);
        }
        patch["spec"]["template"] = json!({"spec": spec});
    }
    Before::forget(&mut patch);
    Some(patch)
}

/// The container as it looks without the redirect, with command, arguments and JVM variables from the annotation.
pub fn original_container(workload: &Value) -> Result<Value, Error> {
    let mut container = kube::app_container(workload)?.clone();
    let relay = Before::of(workload).and_then(|b| b.relay);
    if let (Some(relay), Some(obj)) = (relay, container.as_object_mut()) {
        for key in ["command", "args"] {
            match relay.replaced.get(key) {
                Some(v) => obj.insert(key.into(), v.clone()),
                None => obj.remove(key),
            };
        }
        if let Some(mounts) = obj.get_mut("volumeMounts").and_then(Value::as_array_mut) {
            mounts.retain(|m| str_at(m, "/mountPath") != Some(MOUNT));
        }
        if let Some(env) = obj.get_mut("env").and_then(Value::as_array_mut) {
            env.retain(|e| !is_jvm_var(e));
            env.extend(relay.env.iter().cloned());
        }
    }
    Ok(container)
}

/// Does the relay run in this pod? It doesn't have to be ready. It only becomes ready when ocdeck is
/// connected and the local app answers.
pub fn is_relay_pod(pod: &Value) -> bool {
    kube::runs_container(pod, runs_relay)
}

/// Why the relay doesn't start in the pods, for example because the image has no Java.
pub fn relay_problem(pods: &[Value]) -> Option<String> {
    for pod in pods {
        for status in kube::containers(pod).filter(|c| !c.init && runs_relay(c.spec)).filter_map(|c| c.status) {
            let waiting = str_at(status, "/state/waiting/reason").unwrap_or_default();
            let message = str_at(status, "/state/waiting/message").unwrap_or_default();
            if matches!(waiting, "CreateContainerError" | "RunContainerError" | "StartError") {
                return Some(if message.contains("java") {
                    "The service's image has no Java. ocdeck's relay needs it.".into()
                } else {
                    format!("The relay doesn't start: {message}")
                });
            }
            let restarts = u64_at(status, "/restartCount").unwrap_or(0);
            if restarts >= 2 {
                let code = i64_at(status, "/lastState/terminated/exitCode").unwrap_or(0);
                return Some(format!("The relay crashes in the pod (exit code {code}). The pod's logs give the reason."));
            }
        }
    }
    None
}

/// Redirects the workload as it is in the cluster right now. First comes the ConfigMap with the
/// relay, then the patch. If the same user redirected already, everything stays as it is. Returns the
/// state from before.
pub async fn redirect(oc: &Oc, w: &WorkloadRef, user: &str, scratch: &Path) -> Result<Before, Error> {
    // Read fresh. By now someone may have started debugging, redirected or rolled out again.
    let workload = w.get(oc).await?;
    let (patch, old) = start_patch(&workload, user, now_ms())?;
    if let Some(patch) = patch {
        if old.relay.is_some() {
            put_configmap(oc, w, &workload, scratch).await?;
        }
        rework::apply(oc, w, &patch).await?;
    }
    Ok(old)
}

/// Creates the ConfigMap with the relay or brings it up to date with this version.
async fn put_configmap(oc: &Oc, w: &WorkloadRef, workload: &Value, scratch: &Path) -> Result<(), Error> {
    let file = scratch.join(format!("relay-{}.json", uuid::Uuid::new_v4().simple()));
    crate::disk::write_private(&file, configmap(workload).to_string().as_bytes())?;
    let path = file.display().to_string();
    let result = oc.run(&Oc::in_namespace(w.context(), w.namespace(), &["apply"], &["-f", &path])).await;
    let _ = std::fs::remove_file(&file);
    result.map(|_| ())
}

async fn delete_configmap(oc: &Oc, w: &WorkloadRef) {
    let name = configmap_name(w.name());
    let _ = oc
        .run(&Oc::in_namespace(w.context(), w.namespace(), &["delete", "configmap", &name], &["--ignore-not-found", "--wait=false"]))
        .await;
}

/// Brings a workload back into the cluster, with patch and ConfigMap. With `expected` (user, time)
/// it brings back only its own redirect, not one that someone else started in the meantime. If the
/// workload was not (or no longer) redirected like that, nothing happens. An error means it is still
/// redirected, except for `NotFound` (it no longer exists).
/// If afterwards only the pods with the relay can't be deleted, that comes back as a hint.
pub async fn restore(oc: &Oc, w: &WorkloadRef, expected: Option<(&str, u64)>) -> Result<Option<String>, Error> {
    let workload = w.get(oc).await?;
    let Some(old) = Before::of(&workload) else { return Ok(None) };
    if expected.is_some_and(|(user, since)| old.user != user || old.since != since) {
        return Ok(None);
    }
    let Some(patch) = stop_patch(&workload) else { return Ok(None) };
    rework::apply(oc, w, &patch).await?;
    delete_configmap(oc, w).await;
    // A StatefulSet doesn't replace a pod that isn't ready with the old template on its own, and the
    // relay is never ready without ocdeck. So delete its pods.
    if w.kind() == WorkloadKind::StatefulSet && old.relay.is_some() {
        if let Err(e) = delete_relay_pods(oc, w, &workload).await {
            return Ok(Some(format!(
                "{} is back in the cluster, but the pods with the relay could not be deleted. The StatefulSet doesn't replace them on its own. {}",
                w.name(), e.message
            )));
        }
    }
    Ok(None)
}

/// Deletes all pods with the relay, even if one fails. The error is the first one.
async fn delete_relay_pods(oc: &Oc, w: &WorkloadRef, workload: &Value) -> Result<(), Error> {
    let pods = w.pods(oc, workload).await?;
    let mut result = Ok(());
    for name in pods.iter().filter(|p| carries_relay(p)).filter_map(|p| str_at(p, "/metadata/name")) {
        let deleted =
            oc.run(&Oc::in_namespace(w.context(), w.namespace(), &["delete", "pod", name], &["--ignore-not-found", "--wait=false"])).await;
        result = result.and(deleted.map(|_| ()));
    }
    result
}

/// Does the relay still run in one of the pods? A pod that is shutting down counts too, because
/// requests can still reach it until it is gone.
pub fn has_relay_pods(pods: &[Value]) -> bool {
    pods.iter().any(carries_relay)
}

/// Is the pod built for the relay, whether the relay runs or not?
fn carries_relay(pod: &Value) -> bool {
    list(pod, "/spec/containers").any(runs_relay)
}

/// Does the container (from the spec) start the relay?
fn runs_relay(container: &Value) -> bool {
    list(container, "/command").any(|a| a.as_str() == Some(CLASS_NAME))
}

#[cfg(test)]
#[path = "../../tests/unit/takeover/takeover.tests.rs"]
mod tests;

#[cfg(test)]
#[path = "../../tests/property/takeover/takeover.proptests.rs"]
mod proptests;
