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
mod tests {
    use super::*;

    /// A state as plain text, like for exposing the loggers.
    #[derive(Debug, PartialEq)]
    struct Note(String);

    impl Remembered for Note {
        const KEY: &'static str = "ocdeck/note-before";
        fn decode(text: &str) -> Option<Self> {
            Some(Self(text.into()))
        }
        fn encode(&self) -> String {
            self.0.clone()
        }
    }

    fn redirected(text: &str) -> Value {
        json!({"metadata": {"annotations": {REDIRECT: text}}})
    }

    #[test]
    fn the_redirect_owner_is_read_from_the_annotation() {
        assert_eq!(redirect_owner(&json!({"metadata": {"annotations": {"other": "x"}}})), None);
        assert_eq!(redirect_owner(&json!({})), None);
        assert_eq!(redirect_owner(&redirected(r#"{"user":"anna","since":1}"#)), Some(RedirectOwner::User("anna".into())));
    }

    #[test]
    fn a_redirect_without_a_readable_user_has_an_unknown_owner() {
        assert_eq!(redirect_owner(&redirected(r#"{"user":"","since":1}"#)), Some(RedirectOwner::Unknown));
        assert_eq!(redirect_owner(&redirected(r#"{"since":1}"#)), Some(RedirectOwner::Unknown));
        assert_eq!(redirect_owner(&redirected(r#"{"user":7}"#)), Some(RedirectOwner::Unknown));
        assert_eq!(redirect_owner(&redirected("{broken")), Some(RedirectOwner::Unknown));
        assert_eq!(redirect_owner(&redirected("")), Some(RedirectOwner::Unknown));
    }

    #[test]
    fn every_combination_of_reworks_and_actions_follows_the_rules() {
        let anna = || Some(RedirectOwner::User("anna".into()));
        let actions = [
            Action::Debug,
            Action::Redirect { user: "anna" },
            Action::Redirect { user: "ben" },
            Action::Loggers { user: Some("anna") },
            Action::Loggers { user: Some("ben") },
            Action::Loggers { user: None },
        ];
        // Expected per action, in the order of `actions`. `None` means allowed, otherwise a part of the message.
        let debugger = Some("debugger");
        let on_machine = Some("is running on a machine right now. Bring it back");
        let at_anna = Some("already running on anna's machine.");
        let elsewhere = Some("already running on another machine.");
        let only_anna = Some("Only anna may change the loggers there.");
        let loggers_unknown = Some("The loggers there can't be changed at the moment.");
        let mut checked = 0;
        for debug in [false, true] {
            for loggers_exposed in [false, true] {
                for redirect in [None, anna(), Some(RedirectOwner::Unknown)] {
                    let expected: [Option<&str>; 6] = match (&redirect, debug) {
                        (None, false) => [None; 6],
                        (None, true) => [None, debugger, debugger, None, None, None],
                        (Some(RedirectOwner::User(_)), false) => [on_machine, None, at_anna, None, only_anna, only_anna],
                        (Some(RedirectOwner::User(_)), true) => [on_machine, debugger, debugger, None, only_anna, only_anna],
                        (Some(RedirectOwner::Unknown), false) => {
                            [on_machine, elsewhere, elsewhere, loggers_unknown, loggers_unknown, loggers_unknown]
                        }
                        (Some(RedirectOwner::Unknown), true) => {
                            [on_machine, debugger, debugger, loggers_unknown, loggers_unknown, loggers_unknown]
                        }
                    };
                    let active = Active { debug, loggers_exposed, redirect: redirect.clone() };
                    for (action, expected) in actions.iter().zip(expected) {
                        let result = allow(&active, *action);
                        match expected {
                            None => assert_eq!(result, Ok(()), "{active:?} {action:?}"),
                            Some(part) => {
                                let e = result.expect_err(&format!("{active:?} {action:?}"));
                                assert_eq!(e.kind, crate::ErrorKind::Invalid);
                                assert!(e.message.contains(part), "{active:?} {action:?}: {}", e.message);
                            }
                        }
                        checked += 1;
                    }
                }
            }
        }
        assert_eq!(checked, 2 * 2 * 3 * 6);
    }

    #[test]
    fn the_annotation_comes_with_the_patch_and_goes_with_the_one_back() {
        let mut patch = json!({"spec": {"replicas": 1}});
        Note("health".into()).remember(&mut patch);
        assert_eq!(patch, json!({"metadata": {"annotations": {Note::KEY: "health"}}, "spec": {"replicas": 1}}));
        assert_eq!(Note::of(&patch), Some(Note("health".into())));
        let mut back = json!({});
        Note::forget(&mut back);
        assert_eq!(back, json!({"metadata": {"annotations": {Note::KEY: null}}}));
        assert_eq!(Note::of(&back), None);
    }

    #[test]
    fn a_field_comes_back_as_it_was() {
        let probe = json!({"tcpSocket": {"port": 8080}});
        // If another probe is there right now, the old one replaces it completely instead of merging with it.
        assert_eq!(
            restore(Some(&probe), Some(&json!({"httpGet": {"port": 8081}}))),
            json!({"tcpSocket": {"port": 8080}, "$patch": "replace"})
        );
        assert_eq!(restore(Some(&probe), None), probe);
        assert_eq!(restore(Some(&json!(["java", "-jar"])), Some(&json!(["sh"]))), json!(["java", "-jar"]));
        assert_eq!(restore(None, Some(&probe)), Value::Null);
    }

    #[test]
    fn saved_fields_come_back_and_new_ones_go() {
        let keys = ["command", "livenessProbe", "startupProbe"];
        let saved = save_fields(&json!({"name": "app", "command": ["java"], "livenessProbe": {"tcpSocket": {"port": 8080}}}), &keys);
        assert_eq!(saved.keys().collect::<Vec<_>>(), ["command", "livenessProbe"]);
        let mut c = json!({"name": "app"});
        restore_fields(&mut c, &keys, &saved, &json!({"name": "app", "command": ["sh"], "startupProbe": {"exec": {}}}));
        assert_eq!(c, json!({"name": "app", "command": ["java"], "livenessProbe": {"tcpSocket": {"port": 8080}}, "startupProbe": null}));
    }

    #[test]
    fn the_reworked_container_is_found_by_name_or_by_what_shows_the_rework() {
        let workload = json!({"spec": {"template": {"spec": {"containers": [{"name": "proxy"}, {"name": "api", "args": ["reworked"]}]}}}});
        let (proxy, api) = (&workload["spec"]["template"]["spec"]["containers"][0], &workload["spec"]["template"]["spec"]["containers"][1]);
        let shows = |c: &Value| c.get("args").is_some();
        assert_eq!(container(&workload, Some("proxy"), shows), Some(proxy));
        assert_eq!(container(&workload, Some("app"), shows), Some(api));
        assert_eq!(container(&workload, None, shows), Some(api));
        assert_eq!(container(&workload, None, |_| false), None);
    }
}
