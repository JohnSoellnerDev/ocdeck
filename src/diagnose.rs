//! Warum läuft der Pod nicht? Aus dem Zustand eines Pods und seinen Ereignissen die
//! wahrscheinliche Ursache, in einem Satz.
//!
//! Die Regeln decken die häufigen Fälle ab: Image nicht ladbar, Secret oder ConfigMap fehlt,
//! Absturz, zu wenig Speicher, fehlschlagende Proben, kein Platz im Cluster, Volume hängt,
//! Quota erschöpft. Passt keine Regel, gibt es keine Diagnose, und die Oberfläche zeigt nur
//! Zustand und Ereignisse.

use serde::Serialize;
use serde_json::Value;

use crate::cluster::{list, text, EventInfo};

#[derive(Debug, PartialEq, Serialize)]
pub struct Diagnosis {
    /// Was los ist.
    pub cause: String,
    /// Was hilft, wenn es nicht schon aus der Ursache folgt.
    pub hint: Option<String>,
    /// Die Meldung des Clusters, wenn die Ursache sie nicht schon wiedergibt.
    pub detail: Option<String>,
    /// Container, dessen letzte Log-Zeilen den Grund zeigen dürften.
    pub logs: Option<LogsRef>,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct LogsRef {
    pub container: String,
    /// Der Lauf vor dem letzten Neustart statt des aktuellen.
    pub previous: bool,
}

impl Diagnosis {
    fn new(cause: impl Into<String>) -> Self {
        Self { cause: cause.into(), hint: None, detail: None, logs: None }
    }

    fn hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    fn detail(mut self, detail: &str) -> Self {
        let detail = detail.trim();
        self.detail = (!detail.is_empty()).then(|| detail.to_string());
        self
    }

    fn logs(mut self, container: &str, previous: bool) -> Self {
        self.logs = Some(LogsRef { container: container.to_string(), previous });
        self
    }
}

/// Diagnose für einen Pod (`oc get pod NAME -o json`). `events` sind seine Ereignisse, neueste zuerst.
pub fn pod(pod: &Value, events: &[EventInfo]) -> Option<Diagnosis> {
    if pod.pointer("/metadata/deletionTimestamp").is_some() {
        return None;
    }
    evicted(pod)
        .or_else(|| unschedulable(pod, events))
        .or_else(|| containers(pod, events))
        .or_else(|| creating(pod, events))
        .or_else(|| not_ready(pod, events))
}

/// Warum ein Deployment keine Pods anlegen kann. Dann gibt es keinen Pod, an dem man es sehen könnte;
/// der Grund steht in der Bedingung `ReplicaFailure` des Deployments.
pub fn workload(w: &Value) -> Option<Diagnosis> {
    let failure = list(w, "/status/conditions").find(|c| {
        c.get("type").and_then(Value::as_str) == Some("ReplicaFailure") && c.get("status").and_then(Value::as_str) == Some("True")
    })?;
    let message = text(failure, "/message").unwrap_or_default();
    if let Some((_, rest)) = message.split_once("exceeded quota: ") {
        // "pods "x-1" is forbidden: exceeded quota: compute, requested: limits.memory=1Gi, used: …, limited: …"
        let (quota, usage) = rest.split_once(", ").unwrap_or((rest, ""));
        return Some(Diagnosis::new(format!("Neue Pods scheitern an der Quota „{quota}“ des Namespace.")).detail(usage));
    }
    if message.contains("must specify") {
        return Some(Diagnosis::new("Die Quota des Namespace verlangt Ressourcen-Angaben, die den Pods fehlen.").detail(&message));
    }
    Some(Diagnosis::new("Neue Pods lassen sich nicht anlegen.").detail(&message))
}

fn evicted(pod: &Value) -> Option<Diagnosis> {
    if text(pod, "/status/reason")? != "Evicted" {
        return None;
    }
    let d = Diagnosis::new("Der Node hat den Pod verdrängt (Evicted).").detail(&text(pod, "/status/message").unwrap_or_default());
    let replaced = list(pod, "/metadata/ownerReferences").next().is_some();
    Some(if replaced { d.hint("Ein neuer Pod ersetzt ihn, diesen kannst du löschen.") } else { d })
}

fn unschedulable(pod: &Value, events: &[EventInfo]) -> Option<Diagnosis> {
    let condition = list(pod, "/status/conditions").find(|c| {
        c.get("type").and_then(Value::as_str) == Some("PodScheduled") && c.get("status").and_then(Value::as_str) == Some("False")
    })?;
    let message = text(condition, "/message")
        .or_else(|| newest(events, "FailedScheduling").map(|e| e.message.clone()))
        .unwrap_or_default();
    let lower = message.to_lowercase();
    let (memory, cpu) = (lower.contains("insufficient memory"), lower.contains("insufficient cpu"));
    if memory || cpu {
        let what = match (memory, cpu) {
            (true, true) => "Speicher und CPU",
            (true, false) => "Speicher",
            _ => "CPU",
        };
        let mut asked = Vec::new();
        if memory {
            asked.extend(requests(pod, "memory").map(|m| format!("{m} Speicher")));
        }
        if cpu {
            asked.extend(requests(pod, "cpu").map(|c| format!("{c} CPU")));
        }
        let cause = if asked.is_empty() {
            format!("Kein Node hat genug {what} frei für den Pod.")
        } else {
            format!("Kein Node hat genug {what} frei: Der Pod fordert {} an.", asked.join(" und "))
        };
        return Some(Diagnosis::new(cause).hint("Weniger anfordern (resources.requests) oder warten, bis Platz frei wird."));
    }
    let cause = if let Some(claim) = between(&message, "persistentvolumeclaim \"", "\" not found") {
        format!("Das Volume „{claim}“ (PVC) gibt es nicht.")
    } else if lower.contains("unbound immediate persistentvolumeclaims") {
        "Das Volume (PVC) des Pods ist noch nicht bereitgestellt.".to_string()
    } else if lower.contains("node affinity") || lower.contains("node selector") {
        "Kein Node passt zu nodeSelector oder Affinity des Pods.".to_string()
    } else if lower.contains("taint") {
        "Die Nodes haben Taints, die der Pod nicht toleriert.".to_string()
    } else {
        return Some(Diagnosis::new("Der Cluster findet keinen Node für den Pod.").detail(&message));
    };
    Some(Diagnosis::new(cause))
}

/// Ein Eintrag aus dem Zustand des Pods, mit der Spezifikation des gleichnamigen Containers.
struct Container<'a> {
    name: String,
    init: bool,
    spec: Option<&'a Value>,
    status: &'a Value,
}

impl Container<'_> {
    /// "Der Container „app“" bzw. "Der Init-Container „migrate“".
    fn subject(&self) -> String {
        if self.init {
            format!("Der Init-Container „{}“", self.name)
        } else {
            format!("Der Container „{}“", self.name)
        }
    }

    fn image(&self) -> String {
        self.spec.and_then(|s| text(s, "/image")).or_else(|| text(self.status, "/image")).unwrap_or_default()
    }

    /// Ein Init-Container, der neben der App weiterläuft (`restartPolicy: Always`).
    fn is_sidecar(&self) -> bool {
        self.init && self.spec.and_then(|s| text(s, "/restartPolicy")).as_deref() == Some("Always")
    }
}

/// Init-Container der Reihe nach, dann die übrigen; der erste mit einem Problem zählt.
fn containers(pod: &Value, events: &[EventInfo]) -> Option<Diagnosis> {
    for (init, spec_path, status_path) in
        [(true, "/spec/initContainers", "/status/initContainerStatuses"), (false, "/spec/containers", "/status/containerStatuses")]
    {
        for status in list(pod, status_path) {
            let name = text(status, "/name").unwrap_or_default();
            let spec = list(pod, spec_path).find(|s| text(s, "/name").as_deref() == Some(name.as_str()));
            let c = Container { name, init, spec, status };
            if let Some(d) = container(&c, events) {
                return Some(d);
            }
        }
    }
    None
}

fn container(c: &Container, events: &[EventInfo]) -> Option<Diagnosis> {
    if let Some(waiting) = c.status.pointer("/state/waiting") {
        let message = text(waiting, "/message").unwrap_or_default();
        return match text(waiting, "/reason").unwrap_or_default().as_str() {
            "ErrImagePull" | "ImagePullBackOff" => Some(image(c, &message, events)),
            "InvalidImageName" => Some(Diagnosis::new(format!("Der Image-Name „{}“ ist ungültig.", c.image()))),
            "CreateContainerConfigError" => Some(config(c, &message)),
            "CreateContainerError" | "RunContainerError" => Some(start_error(c, &message)),
            "CrashLoopBackOff" => Some(crash(c, events)),
            // ContainerCreating, PodInitializing: Das klärt `creating` oder es dauert einfach.
            _ => None,
        };
    }
    if let Some(t) = c.status.pointer("/state/terminated") {
        let failed = t.get("exitCode").and_then(Value::as_i64).is_some_and(|code| code != 0);
        return failed.then(|| crash(c, events));
    }
    if c.init && !c.is_sidecar() && c.status.pointer("/state/running").is_some() {
        return Some(Diagnosis::new(format!("Der Pod wartet auf den Init-Container „{}“.", c.name)).logs(&c.name, false));
    }
    None
}

fn image(c: &Container, waiting: &str, events: &[EventInfo]) -> Diagnosis {
    let image = c.image();
    // Bei ImagePullBackOff sagt der Zustand nur "Back-off pulling image"; den Grund nennt das Ereignis davor.
    let message = events
        .iter()
        .find(|e| e.reason == "Failed" && e.message.contains(image.as_str()) && !e.message.contains("Back-off"))
        .map(|e| e.message.as_str())
        .unwrap_or(waiting);
    let lower = message.to_lowercase();
    if has_any(&lower, &["manifest unknown", "not found", "name unknown"]) {
        Diagnosis::new(format!("Das Image „{image}“ gibt es nicht."))
    } else if has_any(&lower, &["unauthorized", "authentication required", "403 forbidden"]) {
        Diagnosis::new(format!("Kein Zugriff auf das Image „{image}“."))
            .hint("Das Pull-Secret fehlt oder gilt nicht für diese Registry.")
    } else if has_any(&lower, &["denied", "may require"]) {
        Diagnosis::new(format!("Das Image „{image}“ gibt es nicht, oder der Zugriff darauf fehlt."))
    } else if has_any(&lower, &["no such host", "i/o timeout", "connection refused", "dial tcp", "handshake timeout"]) {
        Diagnosis::new(format!("Die Registry von „{image}“ ist nicht erreichbar.")).detail(message)
    } else {
        Diagnosis::new(format!("Das Image „{image}“ lässt sich nicht laden.")).detail(message)
    }
}

fn config(c: &Container, message: &str) -> Diagnosis {
    if let Some(name) = between(message, "secret \"", "\" not found") {
        return Diagnosis::new(format!("Das Secret „{name}“ fehlt."));
    }
    if let Some(name) = between(message, "configmap \"", "\" not found") {
        return Diagnosis::new(format!("Die ConfigMap „{name}“ fehlt."));
    }
    // "couldn't find key password in Secret orders-dev/invoice-db"
    if let Some((key, place)) = message.strip_prefix("couldn't find key ").and_then(|r| r.split_once(" in ")) {
        let (kind, full) = place.split_once(' ').unwrap_or((place, ""));
        let name = full.rsplit('/').next().unwrap_or(full).trim();
        match kind {
            "Secret" => return Diagnosis::new(format!("Im Secret „{name}“ fehlt der Schlüssel „{key}“.")),
            "ConfigMap" => return Diagnosis::new(format!("In der ConfigMap „{name}“ fehlt der Schlüssel „{key}“.")),
            _ => {}
        }
    }
    if message.contains("runAsNonRoot") {
        return Diagnosis::new("Das Image läuft als root, der Pod verlangt aber runAsNonRoot.");
    }
    Diagnosis::new(format!("{} lässt sich nicht einrichten.", c.subject())).detail(message)
}

fn start_error(c: &Container, message: &str) -> Diagnosis {
    let lower = message.to_lowercase();
    if has_any(&lower, &["executable file not found", "no such file or directory"]) {
        Diagnosis::new(format!("{} findet seinen Startbefehl nicht.", c.subject())).detail(message)
    } else {
        Diagnosis::new(format!("{} lässt sich nicht starten.", c.subject())).detail(message)
    }
}

/// Der Container endet und wird neu gestartet.
fn crash(c: &Container, events: &[EventInfo]) -> Diagnosis {
    // Wartet er auf den Neustart, steht das Ende im vorherigen Lauf; ist er gerade beendet, im aktuellen.
    let (ended, previous) = match c.status.pointer("/state/terminated") {
        Some(t) => (Some(t), false),
        None => (c.status.pointer("/lastState/terminated"), true),
    };
    let subject = c.subject();
    let Some(t) = ended else {
        return Diagnosis::new(format!("{subject} startet immer wieder neu.")).logs(&c.name, previous);
    };
    let reason = text(t, "/reason").unwrap_or_default();
    let code = t.get("exitCode").and_then(Value::as_i64);
    if reason == "OOMKilled" {
        let cause = match limit(c, "memory") {
            Some(l) => format!("Zu wenig Speicher: {subject} wurde am Limit von {l} beendet (OOMKilled)."),
            None => format!("Zu wenig Speicher: {subject} wurde beendet (OOMKilled)."),
        };
        return Diagnosis::new(cause).hint("Das Limit erhöhen oder den Speicherbedarf senken.");
    }
    if matches!(reason.as_str(), "StartError" | "ContainerCannotRun") {
        return start_error(c, &text(t, "/message").unwrap_or_default());
    }
    // Eine fehlschlagende Probe beendet den Container von außen: SIGTERM (143) oder SIGKILL (137).
    if matches!(code, Some(137 | 143)) {
        if let Some(d) = killed_by_probe(c, events) {
            return d;
        }
    }
    let cause = match code {
        Some(0) => format!("{subject} beendet sich ohne Fehler, sollte aber weiterlaufen."),
        Some(126) => format!("{subject} kann seinen Startbefehl nicht ausführen (Exit-Code 126)."),
        Some(127) => format!("{subject} findet seinen Startbefehl nicht (Exit-Code 127)."),
        Some(137) => format!("{subject} wurde hart beendet (Exit-Code 137)."),
        Some(n) => format!("{subject} stürzt ab (Exit-Code {n})."),
        None => format!("{subject} stürzt ab."),
    };
    Diagnosis::new(cause).logs(&c.name, previous)
}

fn killed_by_probe(c: &Container, events: &[EventInfo]) -> Option<Diagnosis> {
    for (kind, field, label) in [("Liveness", "livenessProbe", "Liveness-Probe"), ("Startup", "startupProbe", "Startup-Probe")] {
        let prefix = format!("{kind} probe failed");
        let Some(e) = events.iter().find(|e| e.reason == "Unhealthy" && e.message.starts_with(&prefix)) else { continue };
        let why = probe_failure(&e.message);
        let target = c.spec.and_then(|s| s.get(field)).and_then(probe_target).map(|t| format!(" ({t})")).unwrap_or_default();
        let restart = format!("OpenShift startet „{}“ deshalb neu.", c.name);
        let slow = matches!(why.as_str(), "Verbindung abgelehnt" | "keine Antwort in der Zeit");
        let hint = if slow { format!("{restart} Braucht die App länger zum Start, gib ihr mit einer startupProbe mehr Zeit.") } else { restart };
        return Some(Diagnosis::new(format!("Die {label}{target} schlägt fehl: {why}.")).hint(hint).logs(&c.name, true));
    }
    None
}

/// Ein Container hängt beim Anlegen, meist an einem Volume.
fn creating(pod: &Value, events: &[EventInfo]) -> Option<Diagnosis> {
    let stuck = list(pod, "/status/initContainerStatuses")
        .chain(list(pod, "/status/containerStatuses"))
        .any(|s| text(s, "/state/waiting/reason").as_deref() == Some("ContainerCreating"));
    if !stuck {
        return None;
    }
    // Ein Volume, das beim Start kurz fehlte, ist erledigt, sobald es danach weiterging (Image wird geladen usw.).
    let progress = events.iter().position(|e| matches!(e.reason.as_str(), "Pulling" | "Pulled" | "Created" | "Started"));
    let failed = events.iter().position(|e| e.reason == "FailedMount" || e.reason == "FailedAttachVolume");
    if let Some(e) = failed.filter(|f| progress.is_none_or(|p| p > *f)).map(|f| &events[f]) {
        let volume = between(&e.message, "for volume \"", "\"").map(|v| format!(" „{v}“")).unwrap_or_default();
        let missing = between(&e.message, "secret \"", "\" not found")
            .map(|s| format!("Das Secret „{s}“ fehlt."))
            .or_else(|| between(&e.message, "configmap \"", "\" not found").map(|m| format!("Die ConfigMap „{m}“ fehlt.")));
        return Some(match missing {
            Some(missing) => Diagnosis::new(format!("Das Volume{volume} lässt sich nicht einhängen: {missing}")),
            None => Diagnosis::new(format!("Das Volume{volume} lässt sich nicht einhängen.")).detail(&e.message),
        });
    }
    newest(events, "FailedCreatePodSandBox")
        .map(|e| Diagnosis::new("Das Netzwerk für den Pod lässt sich nicht einrichten.").detail(&e.message))
}

/// Der Container läuft, ist aber nicht bereit.
fn not_ready(pod: &Value, events: &[EventInfo]) -> Option<Diagnosis> {
    let status = list(pod, "/status/containerStatuses")
        .find(|s| s.pointer("/state/running").is_some() && s.get("ready").and_then(Value::as_bool) != Some(true))?;
    let name = text(status, "/name").unwrap_or_default();
    let e = events.iter().find(|e| e.reason == "Unhealthy" && e.message.starts_with("Readiness probe failed"))?;
    let target = list(pod, "/spec/containers")
        .find(|s| text(s, "/name").as_deref() == Some(name.as_str()))
        .and_then(|s| s.get("readinessProbe"))
        .and_then(probe_target)
        .map(|t| format!(" ({t})"))
        .unwrap_or_default();
    Some(
        Diagnosis::new(format!("Die Readiness-Probe{target} schlägt fehl: {}.", probe_failure(&e.message)))
            .hint("Solange bekommt der Pod keine Anfragen.")
            .logs(&name, false),
    )
}

/// Was eine Probe prüft, etwa "GET /ready auf Port 8080".
fn probe_target(probe: &Value) -> Option<String> {
    let port = |v: &Value| match v.get("port") {
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::String(s)) => s.clone(),
        _ => "?".into(),
    };
    if let Some(h) = probe.get("httpGet") {
        return Some(format!("GET {} auf Port {}", text(h, "/path").unwrap_or_else(|| "/".into()), port(h)));
    }
    if let Some(t) = probe.get("tcpSocket") {
        return Some(format!("TCP auf Port {}", port(t)));
    }
    if let Some(g) = probe.get("grpc") {
        return Some(format!("gRPC auf Port {}", port(g)));
    }
    let command: Vec<&str> = list(probe, "/exec/command").filter_map(Value::as_str).collect();
    (!command.is_empty()).then(|| format!("Befehl „{}“", shorten(&command.join(" "), 60)))
}

/// Der Grund aus "Readiness probe failed: …", kurz gefasst.
fn probe_failure(message: &str) -> String {
    let rest = message.split_once("probe failed:").map(|(_, r)| r.trim()).unwrap_or(message);
    let lower = rest.to_lowercase();
    if let Some(code) = lower.split_once("statuscode: ").map(|(_, c)| c.chars().take_while(char::is_ascii_digit).collect::<String>()) {
        if !code.is_empty() {
            return format!("Antwort {code}");
        }
    }
    if lower.contains("connection refused") {
        return "Verbindung abgelehnt".into();
    }
    if has_any(&lower, &["context deadline exceeded", "timeout", "timed out"]) {
        return "keine Antwort in der Zeit".into();
    }
    shorten(rest.lines().next().unwrap_or_default(), 120)
}

/// Angeforderte Menge einer Ressource; bei mehreren Containern alle, mit + verbunden.
fn requests(pod: &Value, resource: &str) -> Option<String> {
    let values: Vec<String> = list(pod, "/spec/containers").filter_map(|c| quantity(c, "requests", resource)).collect();
    (!values.is_empty()).then(|| values.join(" + "))
}

fn limit(c: &Container, resource: &str) -> Option<String> {
    c.spec.and_then(|s| quantity(s, "limits", resource))
}

fn quantity(container: &Value, kind: &str, resource: &str) -> Option<String> {
    match container.pointer(&format!("/resources/{kind}/{resource}"))? {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn newest<'a>(events: &'a [EventInfo], reason: &str) -> Option<&'a EventInfo> {
    events.iter().find(|e| e.reason == reason)
}

fn has_any(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|n| haystack.contains(n))
}

/// Der Text zwischen `start` und dem nächsten `end`.
fn between<'a>(s: &'a str, start: &str, end: &str) -> Option<&'a str> {
    let rest = &s[s.find(start)? + start.len()..];
    let value = &rest[..rest.find(end)?];
    (!value.is_empty()).then_some(value)
}

fn shorten(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((cut, _)) => format!("{}…", s[..cut].trim_end()),
        None => s.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn event(reason: &str, message: &str) -> EventInfo {
        EventInfo { warning: true, reason: reason.into(), message: message.into(), count: 1, time: None }
    }

    /// Ein Pod mit einem Container "app"; `status` ist der Zustand dieses Containers.
    fn pod_with(spec: Value, status: Value) -> Value {
        let mut spec = spec;
        spec["name"] = json!("app");
        let mut status = status;
        status["name"] = json!("app");
        json!({
            "metadata": {"name": "orders-api-1", "ownerReferences": [{"kind": "ReplicaSet", "name": "orders-api-7c9"}]},
            "spec": {"containers": [spec]},
            "status": {"phase": "Running", "containerStatuses": [status]}
        })
    }

    fn cause(pod: &Value, events: &[EventInfo]) -> String {
        super::pod(pod, events).map(|d| d.cause).unwrap_or_default()
    }

    #[test]
    fn a_healthy_pod_has_no_diagnosis() {
        let p = pod_with(json!({"image": "x"}), json!({"ready": true, "state": {"running": {}},
            "lastState": {"terminated": {"reason": "OOMKilled", "exitCode": 137}}}));
        assert_eq!(super::pod(&p, &[event("Unhealthy", "Readiness probe failed: HTTP probe failed with statuscode: 503")]), None);
        let mut leaving = pod_with(json!({}), json!({"ready": false, "state": {"waiting": {"reason": "CrashLoopBackOff"}}}));
        leaving["metadata"]["deletionTimestamp"] = json!("2026-12-02T10:00:00Z");
        assert_eq!(super::pod(&leaving, &[]), None);
    }

    #[test]
    fn a_missing_image_is_named() {
        let p = pod_with(
            json!({"image": "hashicorp/http-echo:9.9.9"}),
            json!({"ready": false, "state": {"waiting": {"reason": "ImagePullBackOff", "message": "Back-off pulling image \"hashicorp/http-echo:9.9.9\""}}}),
        );
        let events = [
            event("Failed", "Error: ImagePullBackOff"),
            event("Failed", "Failed to pull image \"hashicorp/http-echo:9.9.9\": rpc error: code = NotFound desc = failed to pull and unpack image \"docker.io/hashicorp/http-echo:9.9.9\": failed to resolve reference \"docker.io/hashicorp/http-echo:9.9.9\": docker.io/hashicorp/http-echo:9.9.9: not found"),
        ];
        assert_eq!(cause(&p, &events), "Das Image „hashicorp/http-echo:9.9.9“ gibt es nicht.");

        let denied = [event("Failed", "Failed to pull image \"registry.example/app:1\": unauthorized: authentication required")];
        let p = pod_with(json!({"image": "registry.example/app:1"}), json!({"state": {"waiting": {"reason": "ErrImagePull"}}}));
        let d = super::pod(&p, &denied).unwrap();
        assert_eq!(d.cause, "Kein Zugriff auf das Image „registry.example/app:1“.");
        assert!(d.hint.unwrap().contains("Pull-Secret"));

        let offline = [event("Failed", "Failed to pull image \"registry.example/app:1\": dial tcp: lookup registry.example: no such host")];
        assert_eq!(cause(&p, &offline), "Die Registry von „registry.example/app:1“ ist nicht erreichbar.");
    }

    #[test]
    fn missing_config_is_named() {
        let waiting = |message: &str| {
            pod_with(json!({}), json!({"state": {"waiting": {"reason": "CreateContainerConfigError", "message": message}}}))
        };
        assert_eq!(cause(&waiting("secret \"invoice-db\" not found"), &[]), "Das Secret „invoice-db“ fehlt.");
        assert_eq!(cause(&waiting("configmap \"invoice-config\" not found"), &[]), "Die ConfigMap „invoice-config“ fehlt.");
        assert_eq!(
            cause(&waiting("couldn't find key password in Secret orders-dev/invoice-db"), &[]),
            "Im Secret „invoice-db“ fehlt der Schlüssel „password“."
        );
        let other = super::pod(&waiting("something new"), &[]).unwrap();
        assert_eq!(other.cause, "Der Container „app“ lässt sich nicht einrichten.");
        assert_eq!(other.detail.as_deref(), Some("something new"));
    }

    #[test]
    fn a_crash_points_to_the_logs_of_the_last_run() {
        let p = pod_with(json!({}), json!({"ready": false, "restartCount": 7, "state": {"waiting": {"reason": "CrashLoopBackOff"}},
            "lastState": {"terminated": {"reason": "Error", "exitCode": 1}}}));
        let d = super::pod(&p, &[]).unwrap();
        assert_eq!(d.cause, "Der Container „app“ stürzt ab (Exit-Code 1).");
        assert_eq!(d.logs, Some(LogsRef { container: "app".into(), previous: true }));

        let just_ended = pod_with(json!({}), json!({"state": {"terminated": {"reason": "Error", "exitCode": 127}}}));
        let d = super::pod(&just_ended, &[]).unwrap();
        assert_eq!(d.cause, "Der Container „app“ findet seinen Startbefehl nicht (Exit-Code 127).");
        assert_eq!(d.logs, Some(LogsRef { container: "app".into(), previous: false }));
    }

    #[test]
    fn out_of_memory_names_the_limit() {
        let p = pod_with(
            json!({"resources": {"limits": {"memory": "16Mi"}}}),
            json!({"state": {"waiting": {"reason": "CrashLoopBackOff"}}, "lastState": {"terminated": {"reason": "OOMKilled", "exitCode": 137}}}),
        );
        let d = super::pod(&p, &[]).unwrap();
        assert_eq!(d.cause, "Zu wenig Speicher: Der Container „app“ wurde am Limit von 16Mi beendet (OOMKilled).");
        assert_eq!(d.logs, None);
    }

    #[test]
    fn a_failing_liveness_probe_explains_the_restarts() {
        let p = pod_with(
            json!({"livenessProbe": {"httpGet": {"path": "/actuator/health/liveness", "port": 8080}}}),
            json!({"state": {"waiting": {"reason": "CrashLoopBackOff"}}, "lastState": {"terminated": {"reason": "Error", "exitCode": 137}}}),
        );
        let events = [
            event("Killing", "Container app failed liveness probe, will be restarted"),
            event("Unhealthy", "Liveness probe failed: Get \"http://10.244.0.9:8080/actuator/health/liveness\": dial tcp 10.244.0.9:8080: connect: connection refused"),
        ];
        let d = super::pod(&p, &events).unwrap();
        assert_eq!(d.cause, "Die Liveness-Probe (GET /actuator/health/liveness auf Port 8080) schlägt fehl: Verbindung abgelehnt.");
        assert!(d.hint.unwrap().starts_with("OpenShift startet „app“ deshalb neu. Braucht die App"));
        // Ohne Ereignis zur Probe bleibt es ein gewöhnlicher Absturz.
        assert_eq!(cause(&p, &[]), "Der Container „app“ wurde hart beendet (Exit-Code 137).");
    }

    #[test]
    fn a_failing_readiness_probe_is_why_no_traffic_arrives() {
        let p = pod_with(
            json!({"readinessProbe": {"httpGet": {"path": "/ready", "port": "http"}}}),
            json!({"ready": false, "state": {"running": {}}}),
        );
        let d = super::pod(&p, &[event("Unhealthy", "Readiness probe failed: HTTP probe failed with statuscode: 503")]).unwrap();
        assert_eq!(d.cause, "Die Readiness-Probe (GET /ready auf Port http) schlägt fehl: Antwort 503.");
        assert_eq!(d.hint.as_deref(), Some("Solange bekommt der Pod keine Anfragen."));
        // Ohne Ereignis gibt es nichts zu sagen; der Container startet vielleicht nur noch.
        assert_eq!(super::pod(&p, &[]), None);
    }

    #[test]
    fn a_pod_without_a_node_says_what_is_missing() {
        let mut p = pod_with(json!({"resources": {"requests": {"memory": "64Gi"}}}), json!({}));
        p["status"] = json!({"phase": "Pending", "conditions": [{"type": "PodScheduled", "status": "False", "reason": "Unschedulable",
            "message": "0/1 nodes are available: 1 Insufficient memory. preemption: 0/1 nodes are available: 1 No preemption victims found for incoming pod."}]});
        let d = super::pod(&p, &[]).unwrap();
        assert_eq!(d.cause, "Kein Node hat genug Speicher frei: Der Pod fordert 64Gi Speicher an.");

        p["status"]["conditions"][0]["message"] = json!("0/3 nodes are available: 3 node(s) didn't match Pod's node affinity/selector.");
        assert_eq!(cause(&p, &[]), "Kein Node passt zu nodeSelector oder Affinity des Pods.");
        p["status"]["conditions"][0]["message"] = json!("0/1 nodes are available: persistentvolumeclaim \"data\" not found.");
        assert_eq!(cause(&p, &[]), "Das Volume „data“ (PVC) gibt es nicht.");
        p["status"]["conditions"][0]["message"] = json!("0/1 nodes are available: persistentvolumeclaim \"data\" is being deleted.");
        assert_eq!(cause(&p, &[]), "Der Cluster findet keinen Node für den Pod.");
    }

    #[test]
    fn a_failed_init_container_comes_first() {
        let p = json!({
            "metadata": {"name": "orders-api-1"},
            "spec": {"initContainers": [{"name": "migrate"}], "containers": [{"name": "app"}]},
            "status": {"phase": "Pending",
                "initContainerStatuses": [{"name": "migrate", "state": {"waiting": {"reason": "CrashLoopBackOff"}},
                    "lastState": {"terminated": {"reason": "Error", "exitCode": 3}}}],
                "containerStatuses": [{"name": "app", "state": {"waiting": {"reason": "PodInitializing"}}}]}
        });
        assert_eq!(cause(&p, &[]), "Der Init-Container „migrate“ stürzt ab (Exit-Code 3).");

        let mut waiting = p.clone();
        waiting["status"]["initContainerStatuses"][0] = json!({"name": "migrate", "state": {"running": {}}});
        let d = super::pod(&waiting, &[]).unwrap();
        assert_eq!(d.cause, "Der Pod wartet auf den Init-Container „migrate“.");
        assert_eq!(d.logs, Some(LogsRef { container: "migrate".into(), previous: false }));

        // Ein Sidecar läuft dauerhaft und hält nichts auf.
        waiting["spec"]["initContainers"][0]["restartPolicy"] = json!("Always");
        waiting["status"]["containerStatuses"][0] = json!({"name": "app", "ready": true, "state": {"running": {}}});
        assert_eq!(super::pod(&waiting, &[]), None);
    }

    #[test]
    fn a_volume_that_cannot_be_mounted_is_named() {
        let p = pod_with(json!({}), json!({"state": {"waiting": {"reason": "ContainerCreating"}}}));
        let events = [event("FailedMount", "MountVolume.SetUp failed for volume \"certs\" : secret \"payment-tls\" not found")];
        assert_eq!(cause(&p, &events), "Das Volume „certs“ lässt sich nicht einhängen: Das Secret „payment-tls“ fehlt.");
        assert_eq!(super::pod(&p, &[]), None);
        // Danach wird schon das Image geladen: Der Fehler beim Einhängen ist vorbei.
        let later = [event("Pulling", "Pulling image \"app:1\""), events[0].clone()];
        assert_eq!(super::pod(&p, &later), None);
    }

    #[test]
    fn an_evicted_pod_can_go() {
        let mut p = pod_with(json!({}), json!({}));
        p["status"] = json!({"phase": "Failed", "reason": "Evicted", "message": "The node was low on resource: memory."});
        let d = super::pod(&p, &[]).unwrap();
        assert_eq!(d.cause, "Der Node hat den Pod verdrängt (Evicted).");
        assert_eq!(d.detail.as_deref(), Some("The node was low on resource: memory."));
        assert!(d.hint.is_some());
    }

    #[test]
    fn a_deployment_without_pods_names_the_quota() {
        let w = json!({"status": {"conditions": [
            {"type": "Available", "status": "False"},
            {"type": "ReplicaFailure", "status": "True", "reason": "FailedCreate",
             "message": "pods \"batch-export-7d9f8c-x2\" is forbidden: exceeded quota: no-besteffort, requested: pods=1, used: pods=0, limited: pods=0"}
        ]}});
        let d = workload(&w).unwrap();
        assert_eq!(d.cause, "Neue Pods scheitern an der Quota „no-besteffort“ des Namespace.");
        assert_eq!(d.detail.as_deref(), Some("requested: pods=1, used: pods=0, limited: pods=0"));
        assert_eq!(workload(&json!({"status": {"conditions": [{"type": "Available", "status": "True"}]}})), None);
    }

    #[test]
    fn probe_texts_stay_short() {
        assert_eq!(probe_failure("Liveness probe failed: Get \"http://x/health\": context deadline exceeded (Client.Timeout exceeded while awaiting headers)"), "keine Antwort in der Zeit");
        assert_eq!(probe_target(&json!({"exec": {"command": ["cat", "/tmp/ready"]}})).unwrap(), "Befehl „cat /tmp/ready“");
        assert_eq!(probe_target(&json!({"tcpSocket": {"port": 5432}})).unwrap(), "TCP auf Port 5432");
        assert_eq!(shorten("abcdef", 3), "abc…");
        assert_eq!(between("secret \"x\" not found", "secret \"", "\""), Some("x"));
    }
}
