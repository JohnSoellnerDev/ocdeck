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
    assert_eq!(restore(Some(&probe), Some(&json!({"httpGet": {"port": 8081}}))), json!({"tcpSocket": {"port": 8080}, "$patch": "replace"}));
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
