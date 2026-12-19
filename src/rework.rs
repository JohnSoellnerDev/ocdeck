//! Reworking workloads and bringing them back. Debugging (`debug`), redirecting (`takeover`) and
//! exposing the loggers (`actuator`) each change a workload with a single strategic merge patch.
//! ocdeck remembers the state from before in the same patch, as an annotation on the workload. The
//! patch that brings the workload back is built from it, also after ocdeck restarted, from another
//! ocdeck, and when someone has changed the workload in the meantime.

use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::{json, Value};

use crate::{
    kube::{self, list, WorkloadRef},
    oc::Oc,
    Error,
};

/// The redirect annotation (`takeover`). It is here because `debug` refuses redirected workloads and
/// must not need `takeover` for that, which in turn checks for `debug`. For `debug` it is enough that
/// the annotation is there. Even where it can't be read, ocdeck doesn't debug.
pub const REDIRECT: &str = "ocdeck/local-before";

/// Who redirected a workload, as written in `REDIRECT`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RedirectOwner {
    User(String),
    /// The annotation is there but names no readable user.
    Unknown,
}

/// Who redirected the workload, or `None` if it is not redirected. Only the user is read, so this
/// doesn't need `takeover`.
pub fn redirect_owner(workload: &Value) -> Option<RedirectOwner> {
    let text = kube::annotation(workload, REDIRECT)?;
    let user = serde_json::from_str::<Value>(text).ok().and_then(|v| v.pointer("/user").and_then(Value::as_str).map(str::to_string));
    Some(match user.filter(|u| !u.is_empty()) {
        Some(u) => RedirectOwner::User(u),
        None => RedirectOwner::Unknown,
    })
}

/// Which reworks of the workload are in effect right now.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Active {
    pub debug: bool,
    pub loggers_exposed: bool,
    pub redirect: Option<RedirectOwner>,
}

/// A rework someone wants to make to the workload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action<'a> {
    Debug,
    /// Redirect by `user`.
    Redirect {
        user: &'a str,
    },
    /// Expose the loggers, take that back or set a level, as `user` (`None` means unknown).
    Loggers {
        user: Option<&'a str>,
    },
}

/// May `action` run alongside the reworks in `active`? The rules for how debugging, redirecting and
/// the loggers go together are only here.
pub fn allow(active: &Active, action: Action<'_>) -> Result<(), Error> {
    match action {
        Action::Debug if active.redirect.is_some() => {
            Err(Error::invalid("The service is running on a machine right now. Bring it back to the cluster first, then debug."))
        }
        Action::Debug => Ok(()),
        Action::Redirect { .. } if active.debug => {
            Err(Error::invalid("The debugger is running in the service right now. Stop debugging first."))
        }
        Action::Redirect { user } => match &active.redirect {
            Some(RedirectOwner::User(owner)) if owner != user => {
                Err(Error::invalid(format!("The service is already running on {owner}'s machine.")))
            }
            Some(RedirectOwner::Unknown) => Err(Error::invalid("The service is already running on another machine.")),
            Some(RedirectOwner::User(_)) | None => Ok(()),
        },
        Action::Loggers { user } => match &active.redirect {
            None => Ok(()),
            Some(RedirectOwner::User(owner)) if user == Some(owner.as_str()) => Ok(()),
            Some(RedirectOwner::User(owner)) => Err(Error::invalid(format!(
                "The service is running on {owner}'s machine right now. Only {owner} may change the loggers there."
            ))),
            Some(RedirectOwner::Unknown) => {
                Err(Error::invalid("The service is running on a machine right now. The loggers there can't be changed at the moment."))
            }
        },
    }
}

const CONTAINERS: &str = "/spec/template/spec/containers";

/// The state from before a rework, as far as the rework changes it, and how it is written in its annotation.
pub trait Remembered: Sized {
    /// The name of the annotation. It stays as it is. Workloads in the cluster carry it already, and
    /// every version of ocdeck must recognize it.
    const KEY: &'static str;
    fn decode(text: &str) -> Option<Self>;
    fn encode(&self) -> String;

    /// The state the workload remembered, or `None` while the rework is not in effect.
    fn of(workload: &Value) -> Option<Self> {
        Self::decode(kube::annotation(workload, Self::KEY)?)
    }

    /// Writes the state into the patch that does the rework.
    fn remember(&self, patch: &mut Value) {
        patch["metadata"]["annotations"][Self::KEY] = Value::String(self.encode());
    }

    /// Takes the annotation out with the patch that brings the workload back.
    fn forget(patch: &mut Value) {
        patch["metadata"]["annotations"][Self::KEY] = Value::Null;
    }
}

/// `Remembered::encode` for a state that is stored as JSON in its annotation.
pub fn to_json(state: &impl Serialize) -> String {
    serde_json::to_string(state).expect("text and JSON values can always be written as JSON")
}

/// The reworked container in the pod template. It is the one with the remembered name, otherwise the
/// first one where the rework still shows (`shows`). So it can still be found when it has been
/// renamed in the meantime or its name is not in the annotation.
pub fn container<'a>(workload: &'a Value, name: Option<&str>, shows: fn(&Value) -> bool) -> Option<&'a Value> {
    name.and_then(|n| kube::named(workload, CONTAINERS, n)).or_else(|| list(workload, CONTAINERS).find(|c| shows(c)))
}

/// The fields `keys` of the container as they are before the rework. What is missing there is missing here too.
pub fn save_fields(container: &Value, keys: &[&str]) -> BTreeMap<String, Value> {
    keys.iter().filter_map(|key| Some((key.to_string(), container.get(*key)?.clone()))).collect()
}

/// Sets the fields `keys` in the container `c` of the patch that brings the workload back to the
/// state from before (`saved`, see `restore`). `current` is the container as it is right now.
pub fn restore_fields(c: &mut Value, keys: &[&str], saved: &BTreeMap<String, Value>, current: &Value) {
    for key in keys {
        c[*key] = restore(saved.get(*key), current.get(*key));
    }
}

/// A field of the container for the patch that brings the workload back. It becomes what it was
/// before (`saved`), in place of what is there right now (`current`). If it was missing before, it is
/// deleted.
fn restore(saved: Option<&Value>, current: Option<&Value>) -> Value {
    saved.map_or(Value::Null, |v| replacing(v, current))
}

/// A value for a strategic merge patch that replaces `current` completely instead of merging with
/// it. If a `tcpSocket` of another probe stayed, for example, the probe would have two handlers. The
/// cluster silently drops `$patch: replace` on a field that is missing, so there the value comes
/// without it.
pub fn replacing(value: &Value, current: Option<&Value>) -> Value {
    match value {
        Value::Object(map) if current.is_some_and(Value::is_object) => {
            let mut map = map.clone();
            map.insert("$patch".into(), json!("replace"));
            Value::Object(map)
        }
        other => other.clone(),
    }
}

/// The `env` entry in the patch that sets the variable `name` to `value`, also in place of a
/// `valueFrom`, or removes it without `value`.
pub fn set_env(name: &str, value: Option<&str>) -> Value {
    match value {
        Some(v) => json!({"name": name, "value": v, "valueFrom": null}),
        None => json!({"name": name, "$patch": "delete"}),
    }
}

/// Strategic, so the patch only names what it changes. The cluster merges `containers` and `env` by
/// name instead of replacing the lists.
pub async fn apply(oc: &Oc, w: &WorkloadRef, patch: &Value) -> Result<(), Error> {
    oc.run(&w.args(&["patch"], &["--type=strategic", "-p", &patch.to_string()])).await.map(|_| ())
}

/// Brings a rework back. `stop` builds the patch for it from the workload as it is right now. `None`
/// means there is nothing to bring back.
pub async fn undo(oc: &Oc, w: &WorkloadRef, stop: fn(&Value) -> Option<Value>) -> Result<(), Error> {
    match stop(&w.get(oc).await?) {
        Some(patch) => apply(oc, w, &patch).await,
        None => Ok(()),
    }
}

#[cfg(test)]
#[path = "../tests/unit/rework.tests.rs"]
mod tests;
