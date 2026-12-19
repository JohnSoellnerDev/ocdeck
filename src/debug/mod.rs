//! Debugging Java code in the pod, with breakpoints from the IDE.
//!
//! `JAVA_TOOL_OPTIONS` turns on the JVM's debug agent (JDWP). Every JVM reads it at start, no matter
//! how the image calls it. The agent only listens on 127.0.0.1 in the pod. Other pods can't reach
//! it, only `oc port-forward` (permission `pods/portforward`) and containers in the same pod can.
//! Whoever connects can run any code in the JVM, so this is for dev environments only.
//!
//! The IDE waits on localhost (IntelliJ: Remote JVM Debug, “Listen to remote JVM”, “Auto
//! restart”). ocdeck keeps a forward to the agent open and joins the two as soon as both are there,
//! and again on its own after the pod restarts. For this ocdeck only talks to localhost.
//!
//! Debugging is turned on at the deployment (StatefulSet, DeploymentConfig), which restarts its pods.
//! It starts at startup, like locally. The JVM waits for the debugger before the first line
//! (`suspend=y`), so breakpoints in startup code hold too. So that OpenShift doesn't restart the pod
//! meanwhile or at breakpoints, ocdeck takes out the liveness and startup probes. It goes down to one
//! pod, otherwise every further pod would wait for a debugger of its own. The old state is in the
//! annotation `ocdeck/debug-before`. “Stop” restores it, also after ocdeck has ended. Everything goes
//! in one patch, so with one restart.
//!
//! If `JAVA_TOOL_OPTIONS` is set somewhere else already (ConfigMap, `envFrom`, image), ocdeck leaves
//! it alone, because a value of its own on the container would hide the existing one.

mod session;

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{
    forward::ForwardManager,
    kube::{self, list, str_at, text, valid_resource_name, WorkloadRef},
    oc::Oc,
    rework::{self, Remembered},
    settings::SettingsStore,
    Error,
};

pub use session::{Session, Sessions};

/// Port of the agent in the pod.
pub const REMOTE_PORT: u16 = 5005;
/// This is how the agent is written in `JAVA_TOOL_OPTIONS`. `suspend=y` makes the JVM wait for the
/// debugger at start. Only 127.0.0.1, so from outside only through `oc port-forward`. The port is
/// `REMOTE_PORT`.
pub const AGENT: &str = "-agentlib:jdwp=transport=dt_socket,server=y,suspend=y,address=127.0.0.1:5005";
/// The form up to 0.6.0, without waiting. ocdeck recognizes it, takes it out and replaces it.
const OLD_AGENT: &str = "-agentlib:jdwp=transport=dt_socket,server=y,suspend=n,address=127.0.0.1:5005";
const VAR: &str = "JAVA_TOOL_OPTIONS";
/// The probes ocdeck takes out for debugging. `Before` remembers what they were.
const PROBES: [&str; 2] = ["livenessProbe", "startupProbe"];

/// How `JAVA_TOOL_OPTIONS` is set in a container.
#[derive(Debug, PartialEq)]
enum ToolOptions {
    Unset,
    Value(String),
    /// From a ConfigMap or a Secret (`valueFrom`). ocdeck changes nothing about it.
    FromSource,
}

fn tool_options(container: &Value) -> ToolOptions {
    match kube::named(container, "/env", VAR) {
        None => ToolOptions::Unset,
        Some(e) if e.get("valueFrom").is_some() => ToolOptions::FromSource,
        Some(e) => ToolOptions::Value(text(e, "/value").unwrap_or_default()),
    }
}

fn is_ours(option: &str) -> bool {
    option == AGENT || option == OLD_AGENT
}

/// Does the container have ocdeck's agent, also in the form up to 0.6.0?
pub fn has_agent(container: &Value) -> bool {
    matches!(tool_options(container), ToolOptions::Value(v) if v.split_whitespace().any(is_ours))
}

/// The value with the agent. `Ok(None)` means it is in there like that already.
fn with_agent(current: &ToolOptions) -> Result<Option<String>, Error> {
    let value = match current {
        ToolOptions::FromSource => {
            return Err(Error::invalid(format!(
                "{VAR} comes from a ConfigMap or a Secret in this container. ocdeck doesn't change it there."
            )))
        }
        ToolOptions::Value(v) => v.as_str(),
        ToolOptions::Unset => "",
    };
    if value.split_whitespace().any(|o| o.contains("jdwp") && !is_ours(o)) {
        return Err(Error::invalid(format!("{VAR} already has another debug agent. Remove it first.")));
    }
    let mut options: Vec<&str> = value.split_whitespace().filter(|o| !is_ours(o)).collect();
    options.push(AGENT);
    let next = options.join(" ");
    Ok((next != value.trim()).then_some(next))
}

/// The value without the agent. `None` means nothing to do, `Some(None)` means remove the variable.
fn without_agent(current: &ToolOptions) -> Option<Option<String>> {
    let ToolOptions::Value(v) = current else { return None };
    if !v.split_whitespace().any(is_ours) {
        return None;
    }
    let rest = v.split_whitespace().filter(|o| !is_ours(o)).collect::<Vec<_>>().join(" ");
    Some((!rest.is_empty()).then_some(rest))
}

/// The state before debugging, as far as ocdeck changes it, stored as JSON in the annotation.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Before {
    /// The container with the agent.
    container: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    replicas: Option<u64>,
    /// The probes from `PROBES` as they were before.
    #[serde(flatten)]
    probes: BTreeMap<String, Value>,
}

impl Remembered for Before {
    const KEY: &'static str = "ocdeck/debug-before";

    fn decode(text: &str) -> Option<Self> {
        serde_json::from_str(text).ok()
    }

    fn encode(&self) -> String {
        rework::to_json(self)
    }
}

/// Is ocdeck debugging in the workload right now? This is also true without an annotation if ocdeck
/// up to 0.6.0 turned on the agent.
pub fn is_active(workload: &Value) -> bool {
    Before::of(workload).is_some() || list(workload, "/spec/template/spec/containers").any(has_agent)
}

/// Starts debugging. Turns on the agent in the workload and opens the session. What can fail about
/// the session (IDE port, settings) comes first, so the workload stays untouched if the session could
/// not be set up. If turning on fails, the IDE port is back in the settings as before (see
/// `Sessions::rollback`).
pub async fn start(
    oc: &Oc,
    sessions: &Sessions,
    forwards: &ForwardManager,
    settings: &SettingsStore,
    w: &WorkloadRef,
) -> Result<Session, Error> {
    let prepared = sessions.prepare(settings, w)?;
    if let Err(e) = enable(oc, w).await {
        sessions.rollback(settings, w, prepared);
        return Err(e);
    }
    Ok(sessions.attach(forwards, w, prepared))
}

/// Stops debugging. Closes the session, then restores the state from before debugging.
pub async fn stop(oc: &Oc, sessions: &Sessions, forwards: &ForwardManager, w: &WorkloadRef) -> Result<(), Error> {
    sessions.disconnect(forwards, w).await;
    disable(oc, w).await
}

/// Turns on the agent in the workload. Its pods restart, and the JVM waits for the debugger.
async fn enable(oc: &Oc, w: &WorkloadRef) -> Result<(), Error> {
    let workload = w.get(oc).await?;
    allow_debug(&workload)?;
    let container = kube::app_container(&workload)?;
    let current = tool_options(container);
    if current != ToolOptions::Unset {
        let options = with_agent(&current)?;
        return rework::apply(oc, w, &start_patch(&workload, container, options.as_deref())).await;
    }
    let pods = w.ready_pods(oc, &workload).await.unwrap_or_default();
    if set_elsewhere(oc, w, container, pods.first()).await {
        return Err(Error::invalid(
            "JAVA_TOOL_OPTIONS in the container comes from the image or through envFrom. A value of ocdeck's own would hide it, so ocdeck changes nothing.",
        ));
    }
    // Checking takes a while. The patch builds on the workload as it is afterwards, so the annotation
    // doesn't remember a state that something like a deploy or a redirect has changed in the meantime.
    let workload = w.get(oc).await?;
    allow_debug(&workload)?;
    let container = kube::app_container(&workload)?;
    let options = with_agent(&tool_options(container))?;
    rework::apply(oc, w, &start_patch(&workload, container, options.as_deref())).await
}

/// May ocdeck debug in the workload as it is right now?
fn allow_debug(workload: &Value) -> Result<(), Error> {
    rework::allow(&rework::Active { redirect: rework::redirect_owner(workload), ..Default::default() }, rework::Action::Debug)
}

/// Takes the agent out and restores the state from before debugging. The pods restart.
async fn disable(oc: &Oc, w: &WorkloadRef) -> Result<(), Error> {
    rework::undo(oc, w, stop_patch).await
}

/// The patch (strategic merge) that turns debugging on. It puts the agent into `JAVA_TOOL_OPTIONS`
/// (`options`, if it is still missing), removes the liveness and startup probes, goes to one pod and
/// puts the old state into the annotation. If the annotation is there already, it stays, because it
/// holds the state from before debugging was first turned on.
fn start_patch(workload: &Value, container: &Value, options: Option<&str>) -> Value {
    let name = text(container, "/name").unwrap_or_default();
    let replicas = kube::u64_at(workload, "/spec/replicas");
    let mut c = json!({"name": name});
    for key in PROBES {
        c[key] = Value::Null;
    }
    if let Some(v) = options {
        c["env"] = json!([rework::set_env(VAR, Some(v))]);
    }
    let mut patch = json!({"spec": {"template": {"spec": {"containers": [c]}}}});
    if replicas.is_some_and(|r| r != 1) {
        patch["spec"]["replicas"] = json!(1);
    }
    if Before::of(workload).is_none() {
        let old = Before { container: name, replicas: replicas.filter(|r| *r != 1), probes: rework::save_fields(container, &PROBES) };
        old.remember(&mut patch);
    }
    patch
}

/// The patch that stops debugging. It takes the agent out, brings back the probes and the pod count,
/// and removes the annotation. Without an annotation (turned on by ocdeck up to 0.6.0) it only takes
/// the agent out. If neither the remembered container nor one with the agent can be found, the pod
/// count and the annotation still come back. `None` means there is nothing to do.
fn stop_patch(workload: &Value) -> Option<Value> {
    let old = Before::of(workload);
    let container = rework::container(workload, old.as_ref().map(|b| b.container.as_str()), has_agent);
    if old.is_none() && container.is_none() {
        return None;
    }
    let mut patch = json!({});
    if let Some(b) = &old {
        if let Some(r) = b.replicas {
            patch["spec"]["replicas"] = json!(r);
        }
        Before::forget(&mut patch);
    }
    if let Some(container) = container {
        let mut c = json!({"name": text(container, "/name").unwrap_or_default()});
        if let Some(rest) = without_agent(&tool_options(container)) {
            c["env"] = json!([rework::set_env(VAR, rest.as_deref())]);
        }
        if let Some(b) = &old {
            rework::restore_fields(&mut c, &PROBES, &b.probes, container);
        }
        patch["spec"]["template"] = json!({"spec": {"containers": [c]}});
    }
    Some(patch)
}

/// Does `JAVA_TOOL_OPTIONS` in the container come from somewhere other than `env`, like a ConfigMap or
/// Secret through `envFrom` or the image? ocdeck asks the running pod itself first. If that doesn't
/// work (no `printenv` in the image, no permission for `oc exec`), it looks through the sources of
/// `envFrom`. A value in the image then goes unnoticed.
async fn set_elsewhere(oc: &Oc, w: &WorkloadRef, container: &Value, pod: Option<&Value>) -> bool {
    let name = str_at(container, "/name").unwrap_or_default();
    if let Some(target) = pod.and_then(|pod| w.pod(pod, Some(name)).ok()) {
        match oc.run(&target.exec(&[], &["printenv", VAR])).await {
            Ok(value) => return !value.trim().is_empty(),
            // printenv exits with 1 if the variable doesn't exist.
            Err(e) if e.message.ends_with("exit code 1") => return false,
            // Otherwise it could not be checked. Then at least check the sources of envFrom.
            Err(_) => {}
        }
    }
    for source in list(container, "/envFrom") {
        let Some(key) = VAR.strip_prefix(str_at(source, "/prefix").unwrap_or_default()) else { continue };
        let (kind, source_name) = match (text(source, "/configMapRef/name"), text(source, "/secretRef/name")) {
            (Some(n), _) => ("configmap", n),
            (None, Some(n)) => ("secret", n),
            _ => continue,
        };
        // Check names from the cluster too. As an argument to `oc`, a name starting with `-` would count as an option.
        if !valid_resource_name(&source_name) {
            continue;
        }
        // Only the keys. Values from Secrets are not needed for this.
        let keys = r#"go-template={{range $k, $v := .data}}{{$k}}{{"\n"}}{{end}}"#;
        if let Ok(out) = oc.run(&Oc::in_namespace(w.context(), w.namespace(), &["get", kind, &source_name], &["-o", keys])).await {
            if out.lines().any(|l| l.trim() == key) {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
#[path = "../../tests/unit/debug/debug.tests.rs"]
mod tests;

#[cfg(test)]
#[path = "../../tests/property/debug/debug.proptests.rs"]
mod proptests;
