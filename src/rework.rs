//! Workloads umbauen und zurückholen. Debuggen (`debug`), Umleiten (`takeover`) und das Freigeben
//! der Logger (`actuator`) ändern einen Workload mit je einem einzigen Strategic-Merge-Patch. Den
//! Stand von vorher merkt sich ocdeck im selben Patch als Annotation am Workload. Daraus entsteht
//! der Patch zum Zurückholen, auch nach einem Neustart von ocdeck, von einem anderen ocdeck aus und
//! wenn jemand den Workload inzwischen geändert hat.

use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::{json, Value};

use crate::{
    kube::{self, list, WorkloadRef},
    oc::Oc,
    Error,
};

/// Die Annotation des Umleitens (`takeover`). Sie steht hier, weil `debug` umgeleitete Workloads
/// ablehnt und dafür nicht `takeover` brauchen darf, das seinerseits auf `debug` prüft. `debug`
/// reicht, dass sie dasteht: Auch wo sie unlesbar ist, debuggt ocdeck nicht.
pub const REDIRECT: &str = "ocdeck/local-before";

const CONTAINERS: &str = "/spec/template/spec/containers";

/// Der Stand von vor einem Umbau, soweit der Umbau ihn ändert, und wie er in seiner Annotation steht.
pub trait Remembered: Sized {
    /// Der Name der Annotation. Er bleibt, wie er ist: Workloads im Cluster tragen sie schon, und
    /// jede Version von ocdeck muss sie erkennen.
    const KEY: &'static str;
    fn decode(text: &str) -> Option<Self>;
    fn encode(&self) -> String;

    /// Der Stand, den sich der Workload gemerkt hat; `None`, solange der Umbau nicht gilt.
    fn of(workload: &Value) -> Option<Self> {
        Self::decode(kube::annotation(workload, Self::KEY)?)
    }

    /// Schreibt den Stand in den Patch, der umbaut.
    fn remember(&self, patch: &mut Value) {
        patch["metadata"]["annotations"][Self::KEY] = Value::String(self.encode());
    }

    /// Nimmt die Annotation mit dem Patch heraus, der zurückholt.
    fn forget(patch: &mut Value) {
        patch["metadata"]["annotations"][Self::KEY] = Value::Null;
    }
}

/// `Remembered::encode` für einen Stand, der als JSON in seiner Annotation steht.
pub fn to_json(state: &impl Serialize) -> String {
    serde_json::to_string(state).expect("Text und JSON-Werte lassen sich immer als JSON schreiben")
}

/// Der umgebaute Container im Pod-Template: der mit dem gemerkten Namen, sonst der erste, an dem
/// der Umbau noch zu sehen ist (`shows`). So bleibt er zu finden, wenn er inzwischen anders heißt
/// oder sein Name nicht in der Annotation steht.
pub fn container<'a>(workload: &'a Value, name: Option<&str>, shows: fn(&Value) -> bool) -> Option<&'a Value> {
    name.and_then(|n| kube::named(workload, CONTAINERS, n)).or_else(|| list(workload, CONTAINERS).find(|c| shows(c)))
}

/// Die Felder `keys` des Containers, wie sie vor dem Umbau stehen; was fehlt, fehlt auch hier.
pub fn save_fields(container: &Value, keys: &[&str]) -> BTreeMap<String, Value> {
    keys.iter().filter_map(|key| Some((key.to_string(), container.get(*key)?.clone()))).collect()
}

/// Setzt die Felder `keys` im Container `c` des Patches, der zurückholt, auf den Stand von vorher
/// (`saved`, siehe `restore`); `current` ist der Container, wie er gerade dasteht.
pub fn restore_fields(c: &mut Value, keys: &[&str], saved: &BTreeMap<String, Value>, current: &Value) {
    for key in keys {
        c[*key] = restore(saved.get(*key), current.get(*key));
    }
}

/// Ein Feld des Containers für den Patch, der zurückholt: wie es vorher war (`saved`), an Stelle
/// dessen, was gerade dasteht (`current`); fehlte es vorher, wird es gelöscht.
fn restore(saved: Option<&Value>, current: Option<&Value>) -> Value {
    saved.map_or(Value::Null, |v| replacing(v, current))
}

/// Ein Wert für einen Strategic-Merge-Patch, der `current` ganz ersetzt, statt sich mit ihm zu
/// mischen: Bliebe etwa ein `tcpSocket` einer anderen Probe stehen, hätte sie zwei Handler.
/// `$patch: replace` an einem Feld, das fehlt, ließe der Cluster stillschweigend aus; dort steht
/// der Wert deshalb ohne.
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

/// Der Eintrag für `env` im Patch, der die Variable `name` auf `value` setzt, auch an Stelle eines
/// `valueFrom`, oder sie ohne `value` entfernt.
pub fn set_env(name: &str, value: Option<&str>) -> Value {
    match value {
        Some(v) => json!({"name": name, "value": v, "valueFrom": null}),
        None => json!({"name": name, "$patch": "delete"}),
    }
}

/// Strategic, damit der Patch nur nennt, was er ändert: `containers` und `env` mischt der Cluster
/// nach Namen, statt die Listen zu ersetzen.
pub async fn apply(oc: &Oc, w: &WorkloadRef, patch: &Value) -> Result<(), Error> {
    oc.run(&w.args(&["patch"], &["--type=strategic", "-p", &patch.to_string()])).await.map(|_| ())
}

/// Holt einen Umbau zurück. `stop` baut den Patch dafür aus dem Workload, wie er gerade ist;
/// `None` heißt, es gibt nichts zurückzuholen.
pub async fn undo(oc: &Oc, w: &WorkloadRef, stop: fn(&Value) -> Option<Value>) -> Result<(), Error> {
    match stop(&w.get(oc).await?) {
        Some(patch) => apply(oc, w, &patch).await,
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Ein Stand als bloßer Text, wie bei der Freigabe der Logger.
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
        // Steht gerade eine andere Probe da, ersetzt die alte sie ganz, statt sich mit ihr zu mischen.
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
        let workload = json!({"spec": {"template": {"spec": {"containers": [{"name": "proxy"}, {"name": "api", "args": ["umgebaut"]}]}}}});
        let (proxy, api) = (&workload["spec"]["template"]["spec"]["containers"][0], &workload["spec"]["template"]["spec"]["containers"][1]);
        let shows = |c: &Value| c.get("args").is_some();
        assert_eq!(container(&workload, Some("proxy"), shows), Some(proxy));
        assert_eq!(container(&workload, Some("app"), shows), Some(api));
        assert_eq!(container(&workload, None, shows), Some(api));
        assert_eq!(container(&workload, None, |_| false), None);
    }
}
