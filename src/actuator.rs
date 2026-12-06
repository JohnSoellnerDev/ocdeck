//! Log-Level zur Laufzeit ändern, über Spring Boot Actuator (`/actuator/loggers`).
//!
//! ocdeck öffnet je Pod einen kurzen `oc port-forward` und schickt die Anfrage darüber an
//! localhost; nichts geht an andere Adressen. Ein geänderter Level gilt in jedem Pod, bis er neu
//! startet.
//!
//! Gibt der Dienst `/loggers` nicht frei, kann ocdeck das nachholen: Die Umgebungsvariable
//! `MANAGEMENT_ENDPOINTS_WEB_EXPOSURE_INCLUDE` am Workload geht in Spring Boot vor `application.yml`.
//! Ihr Wert sind die schon freigegebenen Endpunkte (aus `GET /actuator`) und `loggers`. Das startet
//! die Pods neu. Eine Annotation am Workload (`ocdeck/exposure-before`) merkt sich den vorigen
//! Wert, bis „Freigabe beenden“ ihn zurückschreibt. Solange ist `/loggers` für alle offen, die den
//! Pod im Cluster erreichen; deshalb nur in Dev-Umgebungen.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use futures_util::future::join_all;
use serde::Serialize;
use serde_json::{json, Value};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpStream,
    process::Child,
};

use crate::{
    kube::{self, is_true, list, port_at, str_at, text, WorkloadRef},
    oc::{classify, tidy_stderr, LogEntry, Oc},
    rework::{self, Remembered},
    Error, ErrorKind,
};

/// Spring Boot liest daraus, welche Endpunkte über HTTP erreichbar sind.
const EXPOSURE_VAR: &str = "MANAGEMENT_ENDPOINTS_WEB_EXPOSURE_INCLUDE";

/// Die Level von Spring Boot; FATAL kennen nur manche Log-Systeme (Log4j2), die übrigen lehnen es ab.
const LEVELS: [&str; 7] = ["TRACE", "DEBUG", "INFO", "WARN", "ERROR", "FATAL", "OFF"];
const TUNNEL_TIMEOUT: Duration = Duration::from_secs(15);
const HTTP_TIMEOUT: Duration = Duration::from_secs(10);
/// Die Liste aller Logger kann groß werden; mehr ist sicher keine Antwort des Actuators.
const MAX_RESPONSE: usize = 16 * 1024 * 1024;
/// Jeder Port bekommt beim Suchen einen eigenen Forward, alle zugleich; mehr probiert ocdeck nicht aus.
const MAX_CANDIDATES: usize = 5;
/// So viele Pods bekommen einen neuen Level zugleich, jeder über einen eigenen Forward.
const PODS_AT_ONCE: usize = 5;

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Logger {
    name: String,
    /// Ausdrücklich gesetzter Level; sonst erbt der Logger.
    configured: Option<String>,
    effective: Option<String>,
    /// Eine Gruppe von Spring Boot wie `web` oder `sql`.
    group: bool,
}

/// Wo der Actuator eines Dienstes antwortet.
#[derive(Clone, Debug, PartialEq)]
struct Endpoint {
    port: u16,
    /// Pfad bis vor `/loggers`, meist `/actuator`.
    base: String,
}

/// Wo die Actuators der Workloads antworten, sobald sie einmal gefunden wurden.
#[derive(Default)]
pub struct Endpoints(Mutex<HashMap<String, Endpoint>>);

impl Endpoints {
    fn remember(&self, w: &WorkloadRef, endpoint: Endpoint) {
        self.0.lock().unwrap().insert(w.key(), endpoint);
    }

    /// Der gemerkte Endpunkt des Workloads, sonst der in `pod` gefundene.
    async fn get_or_find(&self, oc: &Oc, w: &WorkloadRef, pod: &Value) -> Result<Endpoint, Error> {
        let known = self.0.lock().unwrap().get(&w.key()).cloned();
        if let Some(endpoint) = known {
            return Ok(endpoint);
        }
        match find(oc, &w.context, &w.namespace, pod).await? {
            Actuator::Loggers(endpoint, _) => {
                self.remember(w, endpoint.clone());
                Ok(endpoint)
            }
            Actuator::Hidden { .. } => Err(Error::invalid("Der Dienst gibt /actuator/loggers nicht frei.")),
        }
    }
}

/// Die Antwort von `GET …/loggers`.
#[derive(Debug)]
struct Loggers {
    levels: Vec<String>,
    loggers: Vec<Logger>,
}

/// Was der Actuator eines Pods bietet.
enum Actuator {
    Loggers(Endpoint, Loggers),
    /// Den Actuator gibt es auf `port`, `/loggers` ist aber nicht freigegeben. `exposed`: die Endpunkte,
    /// die er sonst freigibt.
    Hidden { port: u16, exposed: Vec<String> },
}

pub fn valid_logger(name: &str) -> bool {
    !name.is_empty() && name.len() <= 300 && name.chars().all(|c| c.is_ascii_alphanumeric() || "._$-".contains(c))
}

pub fn valid_level(level: &str) -> bool {
    LEVELS.contains(&level)
}

/// Liest die Antwort von `GET /actuator/loggers`. `None`, wenn sie nicht von dort stammt.
fn parse_loggers(body: &str) -> Option<Loggers> {
    let v: Value = serde_json::from_str(body).ok()?;
    let levels: Vec<String> = v.get("levels")?.as_array()?.iter().filter_map(|l| l.as_str().map(str::to_string)).collect();
    let mut loggers: Vec<Logger> = v
        .get("loggers")?
        .as_object()?
        .iter()
        .map(|(name, l)| Logger {
            name: name.clone(),
            configured: text(l, "/configuredLevel"),
            effective: text(l, "/effectiveLevel"),
            group: false,
        })
        .collect();
    loggers.sort_by(|a, b| (a.name != "ROOT").cmp(&(b.name != "ROOT")).then_with(|| a.name.cmp(&b.name)));
    for (name, g) in v.get("groups").and_then(Value::as_object).into_iter().flatten() {
        loggers.push(Logger { name: name.clone(), configured: text(g, "/configuredLevel"), effective: None, group: true });
    }
    Some(Loggers { levels, loggers })
}

/// Die freigegebenen Endpunkte aus `GET /actuator`, etwa `health` und `info`. `None`, wenn die
/// Antwort nicht vom Actuator stammt.
fn parse_exposure(body: &str) -> Option<Vec<String>> {
    let v: Value = serde_json::from_str(body).ok()?;
    let links = v.get("_links")?.as_object()?;
    // Neben jedem Endpunkt stehen Vorlagen wie `health-path`; die sind keine eigenen Endpunkte.
    Some(
        links
            .iter()
            .filter(|(id, link)| *id != "self" && !is_true(link, "/templated"))
            .map(|(id, _)| id.clone())
            .filter(|id| id.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c)))
            .collect(),
    )
}

/// Der Wert für `EXPOSURE_VAR`: was schon freigegeben ist, und `loggers`.
fn exposure_with_loggers(exposed: &[String]) -> String {
    let mut ids: Vec<&str> = exposed.iter().map(String::as_str).filter(|id| *id != "loggers").collect();
    ids.push("loggers");
    ids.join(",")
}

/// Der Wert von `EXPOSURE_VAR` am Container vor der Freigabe; `None`, wenn die Variable dort nicht
/// stand. In der Annotation steht er als bloßer Text, leer für `None`.
#[derive(Debug, PartialEq)]
struct Before(Option<String>);

impl Remembered for Before {
    const KEY: &'static str = "ocdeck/exposure-before";

    fn decode(text: &str) -> Option<Self> {
        Some(Self(Some(text).filter(|v| !v.is_empty()).map(str::to_string)))
    }

    fn encode(&self) -> String {
        self.0.clone().unwrap_or_default()
    }
}

/// Gilt die Freigabe von ocdeck am Workload? Die Annotation allein reicht nicht: Nach
/// `oc rollout undo` steht sie ohne die Variable da.
pub fn exposed(workload: &Value) -> bool {
    Before::of(workload).is_some() && workload.pointer("/spec/template").is_some_and(pod_exposes)
}

/// Der Container im Pod-Template, an dem die Variable gesetzt wird: der mit dem Port des
/// Actuators, sonst der erste.
fn container_for(workload: &Value, port: u16) -> Option<&Value> {
    list(workload, "/spec/template/spec/containers")
        .find(|c| list(c, "/ports").any(|p| port_at(p, "/containerPort") == Some(port)))
        .or_else(|| kube::app_container(workload))
}

/// Gibt ein Container im Pod `/loggers` über `EXPOSURE_VAR` frei? Nach der Freigabe kommen nur noch
/// solche Pods in Frage; die alten verschwinden mit dem Neustart.
fn pod_exposes(pod: &Value) -> bool {
    list(pod, "/spec/containers").any(container_exposes)
}

fn container_exposes(container: &Value) -> bool {
    kube::named(container, "/env", EXPOSURE_VAR)
        .and_then(|e| str_at(e, "/value"))
        .is_some_and(|v| v.split(',').any(|id| matches!(id.trim(), "loggers" | "*")))
}

/// `EXPOSURE_VAR`, wie es am Container steht. Kommt der Wert aus einer ConfigMap oder einem Secret,
/// ändert ocdeck ihn nicht: Zurückschreiben ließe sich nur der Wert, nicht die Quelle.
fn exposure_var(container: &Value) -> Result<Option<String>, Error> {
    match kube::named(container, "/env", EXPOSURE_VAR) {
        None => Ok(None),
        Some(e) if e.get("valueFrom").is_some() => {
            Err(Error::invalid(format!("{EXPOSURE_VAR} kommt am Container aus einer ConfigMap oder einem Secret. Dort loggers ergänzen.")))
        }
        Some(e) => Ok(text(e, "/value").filter(|v| !v.is_empty())),
    }
}

fn no_ready_pod() -> Error {
    Error::new(ErrorKind::NoPod, "Gerade ist kein Pod bereit.")
}

/// Die bereiten Pods, deren Logger ocdeck ändern kann. Hat ocdeck `/loggers` freigegeben, nur die
/// mit der Freigabe; die übrigen gehen mit dem Neustart.
async fn logger_pods(oc: &Oc, w: &WorkloadRef, workload: &Value) -> Result<Vec<Value>, Error> {
    let mut pods = kube::ready_pods(oc, &w.context, &w.namespace, workload).await?;
    if exposed(workload) {
        pods.retain(pod_exposes);
    }
    Ok(pods)
}

/// Was die Oberfläche über die Logger eines Dienstes erfährt. `exposed`: Die Freigabe von ocdeck
/// gilt; nur dann gibt es `starting` und `error`.
#[derive(Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum View {
    /// Die Logger aus dem neuesten bereiten Pod; ein neuer Level gilt in allen `pods`.
    Ready { exposed: bool, pods: usize, levels: Vec<String>, loggers: Vec<Logger> },
    /// Der Actuator gibt `/loggers` nicht frei. `outside` nennt Routes und Ingresses, über die eine
    /// Freigabe auch von außerhalb des Clusters erreichbar wäre.
    Hidden { exposed: bool, outside: Vec<String> },
    /// Nach der Freigabe ist noch kein neuer Pod bereit.
    Starting { exposed: bool },
    /// Das Lesen scheiterte. Das kommt nicht als Fehler, damit die Oberfläche die Freigabe trotzdem
    /// beenden kann.
    Error { exposed: bool, message: String },
}

/// Die Logger eines Dienstes, gelesen aus seinem neuesten bereiten Pod.
pub async fn view(oc: &Oc, endpoints: &Endpoints, w: &WorkloadRef) -> Result<View, Error> {
    let workload = w.get(oc).await?;
    let exposed = exposed(&workload);
    let pods = logger_pods(oc, w, &workload).await?;
    let Some(pod) = pods.first() else {
        let wanted = kube::u64_at(&workload, "/spec/replicas").unwrap_or(1);
        return match (exposed, wanted) {
            (true, 0) => Ok(View::Error { exposed, message: "Der Dienst hat keine Pods.".into() }),
            (true, _) => Ok(View::Starting { exposed }),
            _ => Err(no_ready_pod()),
        };
    };
    match find(oc, &w.context, &w.namespace, pod).await {
        Ok(Actuator::Loggers(endpoint, list)) => {
            endpoints.remember(w, endpoint);
            Ok(View::Ready { exposed, pods: pods.len(), levels: list.levels, loggers: list.loggers })
        }
        Ok(Actuator::Hidden { port, .. }) => {
            let outside = if exposed { Vec::new() } else { kube::outside(oc, &w.context, &w.namespace, pod, port).await };
            Ok(View::Hidden { exposed, outside })
        }
        Err(e) if exposed => Ok(View::Error { exposed, message: e.message }),
        Err(e) => Err(e),
    }
}

/// Gibt `/loggers` am Workload frei; seine Pods starten dabei neu.
pub async fn expose(oc: &Oc, w: &WorkloadRef) -> Result<(), Error> {
    let workload = w.get(oc).await?;
    if exposed(&workload) {
        return Ok(());
    }
    let pods = kube::ready_pods(oc, &w.context, &w.namespace, &workload).await?;
    let pod = pods.first().ok_or_else(no_ready_pod)?;
    let (port, others) = match find(oc, &w.context, &w.namespace, pod).await? {
        Actuator::Hidden { port, exposed } => (port, exposed),
        // Schon freigegeben; nichts zu tun.
        Actuator::Loggers(..) => return Ok(()),
    };
    let container = container_for(&workload, port).ok_or_else(|| Error::other("Der Workload hat keinen Container."))?;
    rework::apply(oc, w, &expose_patch(container, &others)?).await
}

/// Nimmt die Freigabe von `/loggers` zurück; die Pods starten dabei neu.
pub async fn conceal(oc: &Oc, w: &WorkloadRef) -> Result<(), Error> {
    rework::undo(oc, w, conceal_patch).await
}

/// Der Patch zum Freigeben: `EXPOSURE_VAR` am Container mit den schon freigegebenen Endpunkten
/// (`exposed`) und `loggers`, dazu der vorige Wert in der Annotation.
fn expose_patch(container: &Value, exposed: &[String]) -> Result<Value, Error> {
    let before = Before(exposure_var(container)?);
    let c = json!({
        "name": text(container, "/name").unwrap_or_default(),
        "env": [rework::set_env(EXPOSURE_VAR, Some(&exposure_with_loggers(exposed)))]
    });
    let mut patch = json!({"spec": {"template": {"spec": {"containers": [c]}}}});
    before.remember(&mut patch);
    Ok(patch)
}

/// Der Patch zum Zurücknehmen: der Wert von vor der Freigabe am Container, der `/loggers` freigibt
/// (stand dort keiner, ohne die Variable), und die Annotation weg. Gibt kein Container mehr frei,
/// geht nur die Annotation. `None`: Es ist nicht freigegeben.
fn conceal_patch(workload: &Value) -> Option<Value> {
    let Before(before) = Before::of(workload)?;
    let mut patch = json!({});
    if let Some(container) = rework::container(workload, None, container_exposes) {
        let c = json!({"name": text(container, "/name").unwrap_or_default(), "env": [rework::set_env(EXPOSURE_VAR, before.as_deref())]});
        patch["spec"]["template"] = json!({"spec": {"containers": [c]}});
    }
    Before::forget(&mut patch);
    Some(patch)
}

/// Was das Setzen eines Levels ergab: in wie vielen Pods versucht und wo es scheiterte.
#[derive(Serialize)]
pub struct Applied {
    pods: usize,
    failed: Vec<Failure>,
}

#[derive(Serialize)]
struct Failure {
    pod: String,
    message: String,
}

/// Setzt den Level eines Loggers in allen bereiten Pods des Dienstes; `level: None` setzt ihn
/// zurück. Scheitert es überall, ist das der Fehler.
pub async fn set_level(oc: &Oc, endpoints: &Endpoints, w: &WorkloadRef, logger: &str, level: Option<&str>) -> Result<Applied, Error> {
    let workload = w.get(oc).await?;
    let pods = logger_pods(oc, w, &workload).await?;
    let first = pods.first().ok_or_else(no_ready_pod)?;
    let endpoint = endpoints.get_or_find(oc, w, first).await?;
    let names: Vec<String> = pods.iter().filter_map(|p| text(p, "/metadata/name")).collect();
    let mut results = Vec::with_capacity(names.len());
    for batch in names.chunks(PODS_AT_ONCE) {
        let set = batch.iter().map(|pod| set_level_in(oc, &w.context, &w.namespace, pod, &endpoint, logger, level));
        results.extend(join_all(set).await);
    }
    let mut failed: Vec<(&String, Error)> = names.iter().zip(results).filter_map(|(pod, r)| Some((pod, r.err()?))).collect();
    if !failed.is_empty() && failed.len() == names.len() {
        return Err(failed.remove(0).1);
    }
    let failed = failed.into_iter().map(|(pod, e)| Failure { pod: pod.clone(), message: e.message }).collect();
    Ok(Applied { pods: names.len(), failed })
}

/// Ports und Pfade, unter denen der Actuator liegen kann, die wahrscheinlichsten zuerst.
/// Grundlage sind die Ports der Container und die üblichen Umgebungsvariablen von Spring Boot.
fn candidates(pod: &Value) -> Vec<Endpoint> {
    let containers: Vec<&Value> = list(pod, "/spec/containers").collect();
    let env = |name: &str| containers.iter().find_map(|c| kube::named(c, "/env", name)).and_then(|e| str_at(e, "/value"));
    // Der Pfad landet in der Anfragezeile: nur sichtbare Zeichen, kein Leerzeichen, kein Zeilenumbruch.
    let path = |v: Option<&str>| {
        v.filter(|p| p.starts_with('/') && p.chars().all(|c| c.is_ascii_graphic())).map(|p| p.trim_end_matches('/').to_string())
    };
    let base = path(env("MANAGEMENT_ENDPOINTS_WEB_BASE_PATH")).unwrap_or_else(|| "/actuator".into());
    let context = path(env("SERVER_SERVLET_CONTEXT_PATH").or_else(|| env("SERVER_SERVLET_CONTEXTPATH"))).unwrap_or_default();
    let management = env("MANAGEMENT_SERVER_PORT").and_then(|p| p.trim().parse::<u16>().ok());

    // (Rang, Port): je kleiner der Rang, desto eher ist es der Actuator.
    let mut ports: Vec<(u8, u16)> = management.map(|p| (0, p)).into_iter().collect();
    for port in containers.iter().flat_map(|c| list(c, "/ports")) {
        let Some(number) = port_at(port, "/containerPort") else { continue };
        let name = str_at(port, "/name").unwrap_or_default().to_lowercase();
        let protocol = str_at(port, "/protocol").unwrap_or("TCP");
        // Kein HTTP: Debug-Agent, gRPC, TLS (dafür hat ocdeck keinen Client).
        if protocol != "TCP" || number == crate::debug::REMOTE_PORT || ["debug", "jdwp", "grpc", "https", "tls"].iter().any(|n| name.contains(n)) {
            continue;
        }
        let rank = if ["management", "actuator", "mgmt", "admin"].iter().any(|n| name.contains(n)) {
            1
        } else if ["http", "web", "rest", "api"].iter().any(|n| name.contains(n)) {
            2
        } else {
            3
        };
        ports.push((rank, number));
    }
    // 8080 ist der Standardport von Spring Boot; 8081 und 9090 sind verbreitete Management-Ports.
    ports.extend([8080, 8081, 9090].map(|p| (4, p)));
    ports.sort_by_key(|(rank, _)| *rank);
    let mut seen = Vec::new();
    ports.retain(|(_, p)| !seen.contains(p) && {
        seen.push(*p);
        true
    });

    let mut out = Vec::new();
    for (_, port) in ports.into_iter().take(MAX_CANDIDATES) {
        // Ein eigener Management-Port kennt den Kontextpfad der App nicht.
        if Some(port) != management && !context.is_empty() {
            out.push(Endpoint { port, base: format!("{context}{base}") });
        }
        out.push(Endpoint { port, base: base.clone() });
    }
    out
}

/// Ein `oc port-forward` auf einen Pod, solange er gebraucht wird.
struct Tunnel {
    child: Child,
    local: u16,
    /// Der Eintrag im Befehlsprotokoll; er endet mit dem Tunnel.
    _entry: LogEntry,
}

/// Liest die lokale Seite aus "Forwarding from 127.0.0.1:41234 -> 8080".
fn forwarded_port(line: &str) -> Option<u16> {
    let rest = line.strip_prefix("Forwarding from 127.0.0.1:")?;
    rest.split_once(" -> ")?.0.parse().ok()
}

async fn open_tunnel(oc: &Oc, context: &str, namespace: &str, pod: &str, remote: u16) -> Result<Tunnel, Error> {
    let (target, ports) = (format!("pod/{pod}"), format!(":{remote}"));
    let args = Oc::in_namespace(context, namespace, &["port-forward"], &["--address=127.0.0.1", &target, &ports]);
    let (mut child, mut entry) = oc.start(&args, |_| {})?;
    // Beide Ausgaben müssen gelesen werden, solange oc läuft: Schreibt es in eine geschlossene Leitung, endet es.
    let mut out = BufReader::new(child.stdout.take().expect("stdout ist umgeleitet")).lines();
    let errors = Arc::new(Mutex::new(String::new()));
    let mut err = BufReader::new(child.stderr.take().expect("stderr ist umgeleitet")).lines();
    let collected = errors.clone();
    let err_task = tokio::spawn(async move {
        while let Ok(Some(line)) = err.next_line().await {
            let mut all = collected.lock().unwrap();
            if all.len() < 4096 {
                all.push_str(&line);
                all.push('\n');
            }
        }
    });
    let ready = tokio::time::timeout(TUNNEL_TIMEOUT, async {
        while let Ok(Some(line)) = out.next_line().await {
            if let Some(port) = forwarded_port(&line) {
                return Some(port);
            }
        }
        None
    })
    .await;
    if let Ok(Some(local)) = ready {
        tokio::spawn(async move { while let Ok(Some(_)) = out.next_line().await {} });
        return Ok(Tunnel { child, local, _entry: entry });
    }
    let _ = child.kill().await;
    // Nach dem Ende von oc liest die Aufgabe noch den Rest der Fehlerausgabe.
    let _ = tokio::time::timeout(Duration::from_secs(1), err_task).await;
    let stderr = errors.lock().unwrap().clone();
    let error = match tidy_stderr(&stderr) {
        m if !m.is_empty() => Error::new(classify(&stderr), m),
        _ if ready.is_err() => Error::new(ErrorKind::Unreachable, "Der Forward kam nicht zustande."),
        _ => Error::other("Der Forward endete sofort."),
    };
    entry.finish(None, Some(error.message.clone()));
    Err(error)
}

impl Tunnel {
    async fn close(mut self) {
        let _ = self.child.kill().await;
    }
}

/// Eine Anfrage an localhost. HTTP/1.0, damit der Server die Verbindung nach der Antwort schließt
/// und nicht in Stücken (chunked) antwortet; das hält diesen Client klein.
async fn http(port: u16, method: &str, path: &str, body: Option<&str>) -> Result<(u16, String), String> {
    let exchange = async {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).await.map_err(|e| e.to_string())?;
        let mut request = format!("{method} {path} HTTP/1.0\r\nHost: localhost\r\nAccept: application/json\r\nConnection: close\r\n");
        if let Some(body) = body {
            request.push_str(&format!("Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len()));
        } else {
            request.push_str("\r\n");
        }
        stream.write_all(request.as_bytes()).await.map_err(|e| e.to_string())?;
        let mut raw = Vec::new();
        (&mut stream).take(MAX_RESPONSE as u64 + 1).read_to_end(&mut raw).await.map_err(|e| e.to_string())?;
        if raw.len() > MAX_RESPONSE {
            return Err("Die Antwort ist zu groß.".to_string());
        }
        parse_response(&raw)
    };
    tokio::time::timeout(HTTP_TIMEOUT, exchange).await.map_err(|_| "Keine Antwort in der Zeit.".to_string())?
}

fn parse_response(raw: &[u8]) -> Result<(u16, String), String> {
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n").ok_or("Keine vollständige HTTP-Antwort.")?;
    let head = String::from_utf8_lossy(&raw[..split]);
    let status = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|c| c.parse().ok())
        .ok_or("Keine HTTP-Antwort.")?;
    let chunked = head.lines().any(|l| {
        let l = l.to_ascii_lowercase();
        l.starts_with("transfer-encoding:") && l.contains("chunked")
    });
    let body = &raw[split + 4..];
    let body = if chunked { dechunk(body)? } else { body.to_vec() };
    Ok((status, String::from_utf8_lossy(&body).into_owned()))
}

/// Setzt einen in Stücken übertragenen Körper zusammen. Auf eine Anfrage nach HTTP/1.0 darf ein Server
/// so nicht antworten; ocdeck verlässt sich nicht darauf.
fn dechunk(mut rest: &[u8]) -> Result<Vec<u8>, String> {
    let broken = || "Die Antwort ist unvollständig.".to_string();
    let mut out = Vec::new();
    loop {
        let end = rest.windows(2).position(|w| w == b"\r\n").ok_or_else(broken)?;
        let size_line = String::from_utf8_lossy(&rest[..end]);
        let size = usize::from_str_radix(size_line.split(';').next().unwrap_or_default().trim(), 16).map_err(|_| broken())?;
        rest = &rest[end + 2..];
        if size == 0 {
            return Ok(out);
        }
        if rest.len() < size + 2 {
            return Err(broken());
        }
        out.extend_from_slice(&rest[..size]);
        rest = &rest[size + 2..];
    }
}

/// Was ein Port über den Actuator verrät.
enum Probe {
    Found(Endpoint, Loggers),
    /// Den Actuator gibt es, aber `/loggers` ist nicht freigegeben. Dabei: was freigegeben ist.
    Hidden(u16, Vec<String>),
    /// Der Actuator verlangt eine Anmeldung.
    Locked,
    Nothing,
    /// Der Forward kam nicht zustande, etwa ohne Recht auf `pods/portforward`.
    Failed(Error),
}

async fn probe(oc: &Oc, context: &str, namespace: &str, pod: &str, port: u16, bases: Vec<String>) -> Probe {
    let tunnel = match open_tunnel(oc, context, namespace, pod, port).await {
        Ok(t) => t,
        Err(e) => return Probe::Failed(e),
    };
    let mut outcome = Probe::Nothing;
    for base in bases {
        match http(tunnel.local, "GET", &format!("{base}/loggers"), None).await {
            Ok((200, body)) => {
                if let Some(loggers) = parse_loggers(&body) {
                    outcome = Probe::Found(Endpoint { port, base }, loggers);
                    break;
                }
            }
            Ok((401 | 403, _)) => outcome = Probe::Locked,
            Ok((404, _)) => {
                if let Ok((200, body)) = http(tunnel.local, "GET", &base, None).await {
                    if let Some(exposed) = parse_exposure(&body) {
                        outcome = Probe::Hidden(port, exposed);
                    }
                }
            }
            // Port geschlossen, kein HTTP oder etwas anderes: der nächste Kandidat.
            _ => {}
        }
    }
    tunnel.close().await;
    outcome
}

/// Sucht den Actuator in `pod` (JSON des Pods) und liefert ihn mit der Liste der Logger.
/// Alle Ports werden zugleich ausprobiert, jeder über einen eigenen Forward.
async fn find(oc: &Oc, context: &str, namespace: &str, pod: &Value) -> Result<Actuator, Error> {
    let name = text(pod, "/metadata/name").unwrap_or_default();
    let candidates = candidates(pod);
    let mut ports: Vec<u16> = Vec::new();
    for c in &candidates {
        if !ports.contains(&c.port) {
            ports.push(c.port);
        }
    }
    let probes = ports.iter().map(|&port| {
        let bases = candidates.iter().filter(|c| c.port == port).map(|c| c.base.clone()).collect();
        probe(oc, context, namespace, &name, port, bases)
    });
    let results = join_all(probes).await;
    let (mut hidden, mut locked, mut reached) = (None, false, false);
    let mut failure: Option<Error> = None;
    for result in results {
        match result {
            Probe::Found(endpoint, loggers) => return Ok(Actuator::Loggers(endpoint, loggers)),
            Probe::Hidden(port, exposed) => hidden = Some((port, exposed)),
            Probe::Locked => locked = true,
            Probe::Nothing => reached = true,
            Probe::Failed(e) => failure = failure.or(Some(e)),
        }
    }
    if let Some((port, exposed)) = hidden {
        return Ok(Actuator::Hidden { port, exposed });
    }
    // Kam kein einziger Forward zustande, liegt es daran und nicht am Dienst.
    if let (false, false, Some(e)) = (locked, reached, failure) {
        return Err(e);
    }
    let message = if locked {
        "Der Actuator verlangt eine Anmeldung; ocdeck kommt an /loggers nicht heran.".to_string()
    } else {
        let tried = ports.iter().map(u16::to_string).collect::<Vec<_>>().join(", ");
        format!("Kein Spring Boot Actuator gefunden (Ports {tried}).")
    };
    Err(Error::other(message))
}

/// Setzt den Level eines Loggers in einem Pod. `level: None` setzt ihn zurück.
async fn set_level_in(
    oc: &Oc,
    context: &str,
    namespace: &str,
    pod: &str,
    endpoint: &Endpoint,
    logger: &str,
    level: Option<&str>,
) -> Result<(), Error> {
    let tunnel = open_tunnel(oc, context, namespace, pod, endpoint.port).await?;
    let body = json!({ "configuredLevel": level }).to_string();
    let result = http(tunnel.local, "POST", &format!("{}/loggers/{logger}", endpoint.base), Some(&body)).await;
    tunnel.close().await;
    match result.map_err(Error::other)? {
        (200 | 204, _) => Ok(()),
        (status, _) => Err(Error::other(format!("Der Actuator antwortete mit {status}."))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[test]
    fn the_logger_list_puts_root_first_and_groups_last() {
        let body = r#"{"levels":["OFF","ERROR","WARN","INFO","DEBUG","TRACE"],
            "loggers":{"com.example":{"effectiveLevel":"INFO"},"ROOT":{"configuredLevel":"INFO","effectiveLevel":"INFO"},
                "com.example.payment":{"configuredLevel":"DEBUG","effectiveLevel":"DEBUG"},"org.hibernate.SQL":{"configuredLevel":null,"effectiveLevel":"INFO"}},
            "groups":{"web":{"configuredLevel":null,"members":["org.springframework.web"]}}}"#;
        let l = parse_loggers(body).unwrap();
        assert_eq!(l.levels.len(), 6);
        let names: Vec<&str> = l.loggers.iter().map(|x| x.name.as_str()).collect();
        assert_eq!(names, ["ROOT", "com.example", "com.example.payment", "org.hibernate.SQL", "web"]);
        assert_eq!(l.loggers[2].configured.as_deref(), Some("DEBUG"));
        assert_eq!(l.loggers[3].configured, None);
        assert!(l.loggers[4].group);
        assert!(parse_loggers(r#"{"status":"UP"}"#).is_none());
    }

    #[test]
    fn candidates_follow_names_and_spring_settings() {
        let pod = serde_json::json!({"spec": {"containers": [{"name": "app",
            "ports": [{"name": "http", "containerPort": 8080}, {"name": "management", "containerPort": 8081},
                      {"name": "jdwp", "containerPort": 5005}, {"containerPort": 7000, "protocol": "UDP"}],
            "env": [{"name": "SERVER_SERVLET_CONTEXT_PATH", "value": "/api/"}]}]}});
        let c = candidates(&pod);
        let pairs: Vec<(u16, &str)> = c.iter().map(|e| (e.port, e.base.as_str())).collect();
        assert_eq!(pairs[..4], [(8081, "/api/actuator"), (8081, "/actuator"), (8080, "/api/actuator"), (8080, "/actuator")]);
        assert!(!c.iter().any(|e| e.port == 5005 || e.port == 7000));
        assert!(c.iter().any(|e| e.port == 9090));

        let own_port = serde_json::json!({"spec": {"containers": [{"name": "app", "env": [
            {"name": "MANAGEMENT_SERVER_PORT", "value": "9000"}, {"name": "SERVER_SERVLET_CONTEXT_PATH", "value": "/api"},
            {"name": "MANAGEMENT_ENDPOINTS_WEB_BASE_PATH", "value": "/manage"}]}]}});
        let c = candidates(&own_port);
        assert_eq!((c[0].port, c[0].base.as_str()), (9000, "/manage"));
        assert_eq!((c[1].port, c[1].base.as_str()), (8080, "/api/manage"));

        let odd = serde_json::json!({"spec": {"containers": [{"name": "app", "env": [
            {"name": "MANAGEMENT_ENDPOINTS_WEB_BASE_PATH", "value": "/a b\r\nX: 1"}]}]}});
        assert!(candidates(&odd).iter().all(|e| e.base == "/actuator"));
    }

    #[test]
    fn the_exposure_keeps_what_is_there_and_adds_loggers() {
        let body = r#"{"_links":{"self":{"href":"http://localhost:8081/actuator","templated":false},
            "health":{"href":"http://localhost:8081/actuator/health","templated":false},
            "health-path":{"href":"http://localhost:8081/actuator/health/{*path}","templated":true},
            "info":{"href":"http://localhost:8081/actuator/info"},"prometheus":{"href":"/actuator/prometheus","templated":false}}}"#;
        let exposed = parse_exposure(body).unwrap();
        assert_eq!(exposed, ["health", "info", "prometheus"]);
        assert_eq!(exposure_with_loggers(&exposed), "health,info,prometheus,loggers");
        assert_eq!(exposure_with_loggers(&["loggers".into(), "health".into()]), "health,loggers");
        assert!(parse_exposure(r#"{"status":"UP"}"#).is_none());
    }

    #[test]
    fn the_previous_value_and_new_pods_are_recognized() {
        let workload = |before: &str| json!({"metadata": {"annotations": {Before::KEY: before}}});
        assert_eq!(Before::of(&workload("")), Some(Before(None)));
        assert_eq!(Before::of(&workload("health,info")), Some(Before(Some("health,info".into()))));
        assert_eq!(Before::of(&json!({"metadata": {}})), None);

        let container = |env: Value| serde_json::json!({"name": "app", "env": env});
        assert_eq!(exposure_var(&container(serde_json::json!([]))), Ok(None));
        assert_eq!(exposure_var(&container(serde_json::json!([{"name": EXPOSURE_VAR, "value": "health"}]))), Ok(Some("health".into())));
        assert!(exposure_var(&container(serde_json::json!([{"name": EXPOSURE_VAR, "valueFrom": {"configMapKeyRef": {"name": "m", "key": "k"}}}]))).is_err());

        let pod = |value: &str| serde_json::json!({"spec": {"containers": [{"name": "app", "env": [{"name": EXPOSURE_VAR, "value": value}]}]}});
        assert!(pod_exposes(&pod("health,loggers")) && pod_exposes(&pod("*")));
        assert!(!pod_exposes(&pod("health,info")) && !pod_exposes(&serde_json::json!({"spec": {"containers": [{"name": "app"}]}})));

        // Die Annotation ohne die Variable (etwa nach `oc rollout undo`) gilt nicht als Freigabe.
        let workload = |env: Value| serde_json::json!({"metadata": {"annotations": {Before::KEY: ""}}, "spec": {"template": {"spec": {"containers": [
            {"name": "proxy", "ports": [{"containerPort": 15000}]},
            {"name": "app", "ports": [{"containerPort": 8080}], "env": env}]}}}});
        let on = workload(serde_json::json!([{"name": EXPOSURE_VAR, "value": "health,loggers"}]));
        assert!(exposed(&on) && !exposed(&workload(serde_json::json!([]))));
        // Die Variable kommt an den Container mit dem Port des Actuators.
        assert_eq!(container_for(&on, 8080).and_then(|c| str_at(c, "/name")), Some("app"));
        assert_eq!(container_for(&on, 9999).and_then(|c| str_at(c, "/name")), Some("proxy"));
    }

    /// Variable und Annotation gehen in einem Patch hin und in einem zurück; dazwischen kann nichts
    /// halb geschrieben stehen bleiben.
    #[test]
    fn exposing_and_concealing_are_one_patch_each() {
        let containers = |c: Value| json!({"spec": {"template": {"spec": {"containers": [c]}}}});
        let app = json!({"name": "app", "env": [{"name": EXPOSURE_VAR, "value": "health"}]});
        let mut expose = containers(json!({"name": "app", "env": [{"name": EXPOSURE_VAR, "value": "health,info,loggers", "valueFrom": null}]}));
        expose["metadata"] = json!({"annotations": {Before::KEY: "health"}});
        assert_eq!(expose_patch(&app, &["health".into(), "info".into()]).unwrap(), expose);
        let unset = expose_patch(&json!({"name": "app"}), &[]).unwrap();
        assert_eq!(unset["metadata"]["annotations"][Before::KEY], "");
        let from_map = json!({"name": "app", "env": [{"name": EXPOSURE_VAR, "valueFrom": {"configMapKeyRef": {"name": "m", "key": "k"}}}]});
        assert!(expose_patch(&from_map, &[]).is_err());

        // Zurück: am freigebenden Container der vorige Wert, ohne einen die Variable heraus, und
        // die Annotation weg.
        let exposing = |before: &str| json!({"metadata": {"annotations": {Before::KEY: before}}, "spec": {"template": {"spec": {"containers": [
            {"name": "proxy"}, {"name": "app", "env": [{"name": EXPOSURE_VAR, "value": "health,loggers"}]}]}}}});
        let mut back = containers(json!({"name": "app", "env": [{"name": EXPOSURE_VAR, "value": "health", "valueFrom": null}]}));
        back["metadata"] = json!({"annotations": {Before::KEY: null}});
        assert_eq!(conceal_patch(&exposing("health")), Some(back));
        let unset = conceal_patch(&exposing("")).unwrap();
        assert_eq!(unset["spec"]["template"]["spec"]["containers"][0]["env"], json!([{"name": EXPOSURE_VAR, "$patch": "delete"}]));
        // Gibt kein Container mehr frei, geht nur die Annotation; ohne Annotation ist nichts zu tun.
        let undone = json!({"metadata": {"annotations": {Before::KEY: ""}}, "spec": {"template": {"spec": {"containers": [{"name": "app"}]}}}});
        assert_eq!(conceal_patch(&undone), Some(json!({"metadata": {"annotations": {Before::KEY: null}}})));
        assert_eq!(conceal_patch(&containers(json!({"name": "app"}))), None);
    }

    #[test]
    fn the_view_names_its_state_as_the_interface_expects() {
        let ready = View::Ready { exposed: false, pods: 2, levels: vec!["INFO".into()], loggers: Vec::new() };
        assert_eq!(serde_json::to_value(ready).unwrap(), json!({"state": "ready", "exposed": false, "pods": 2, "levels": ["INFO"], "loggers": []}));
        assert_eq!(serde_json::to_value(View::Starting { exposed: true }).unwrap(), json!({"state": "starting", "exposed": true}));
        let hidden = View::Hidden { exposed: false, outside: vec!["Route shop".into()] };
        assert_eq!(serde_json::to_value(hidden).unwrap(), json!({"state": "hidden", "exposed": false, "outside": ["Route shop"]}));
        let error = View::Error { exposed: true, message: "kaputt".into() };
        assert_eq!(serde_json::to_value(error).unwrap(), json!({"state": "error", "exposed": true, "message": "kaputt"}));
    }

    #[test]
    fn names_and_levels_are_checked() {
        assert!(valid_logger("ROOT") && valid_logger("com.example.Foo$Bar") && valid_logger("web"));
        assert!(!valid_logger("") && !valid_logger("a/b") && !valid_logger("a b") && !valid_logger("x?y=1"));
        assert!(valid_level("DEBUG") && valid_level("FATAL") && !valid_level("debug") && !valid_level("VERBOSE"));
        assert_eq!(forwarded_port("Forwarding from 127.0.0.1:41234 -> 8080"), Some(41234));
        assert_eq!(forwarded_port("Forwarding from [::1]:41234 -> 8080"), None);
    }

    #[test]
    fn responses_are_read_with_and_without_chunks() {
        assert_eq!(parse_response(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n").unwrap(), (204, String::new()));
        let chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\n{\"a\"\r\n3\r\n:1}\r\n0\r\n\r\n";
        assert_eq!(parse_response(chunked).unwrap(), (200, "{\"a\":1}".to_string()));
        assert!(parse_response(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nff\r\nkurz").is_err());
        assert!(parse_response(b"Unsinn").is_err());
    }

    #[tokio::test]
    async fn a_request_reaches_a_local_server() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let n = socket.read(&mut buf).await.unwrap();
            let request = String::from_utf8_lossy(&buf[..n]).to_string();
            socket.write_all(b"HTTP/1.1 204 No Content\r\n\r\n").await.unwrap();
            request
        });
        let (status, _) = http(port, "POST", "/actuator/loggers/com.example", Some(r#"{"configuredLevel":"DEBUG"}"#)).await.unwrap();
        assert_eq!(status, 204);
        let request = server.await.unwrap();
        assert!(request.starts_with("POST /actuator/loggers/com.example HTTP/1.0\r\n"));
        assert!(request.contains("Content-Type: application/json\r\n"));
        assert!(request.ends_with("\r\n\r\n{\"configuredLevel\":\"DEBUG\"}"));
    }
}
