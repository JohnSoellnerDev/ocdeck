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
    collections::{BTreeMap, HashMap},
    sync::Mutex,
    time::Duration,
};

use futures_util::{future::join_all, stream, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::Child,
};

use crate::{
    http,
    kube::{self, list, port_at, str_at, text, PodContainer, WorkloadRef},
    oc::{explain_or, LogEntry, Oc, Stderr},
    rework::{self, Remembered},
    Error, ErrorKind,
};

/// Spring Boot liest daraus, welche Endpunkte über HTTP erreichbar sind.
const EXPOSURE_VAR: &str = "MANAGEMENT_ENDPOINTS_WEB_EXPOSURE_INCLUDE";

/// Die Level von Spring Boot; FATAL kennen nur manche Log-Systeme (Log4j2), die übrigen lehnen es ab.
const LEVELS: [&str; 7] = ["TRACE", "DEBUG", "INFO", "WARN", "ERROR", "FATAL", "OFF"];
const TUNNEL_TIMEOUT: Duration = Duration::from_secs(15);
const HTTP_TIMEOUT: Duration = Duration::from_secs(10);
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
        match find(oc, w, pod).await? {
            Actuator::Loggers(endpoint, _) => {
                self.remember(w, endpoint.clone());
                Ok(endpoint)
            }
            Actuator::Hidden { .. } => Err(Error::invalid("Der Dienst gibt /actuator/loggers nicht frei.")),
        }
    }
}

/// Die Logger eines Dienstes, wie die Oberfläche sie zeigt.
#[derive(Debug)]
struct Loggers {
    levels: Vec<String>,
    loggers: Vec<Logger>,
}

/// Die Antwort von `GET …/loggers`, wie Spring Boot sie schickt.
#[derive(Deserialize)]
struct LoggersBody {
    levels: Vec<String>,
    loggers: BTreeMap<String, Levels>,
    #[serde(default)]
    groups: BTreeMap<String, Levels>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Levels {
    configured_level: Option<String>,
    effective_level: Option<String>,
}

/// Die Antwort von `GET /actuator`: ein Verweis je freigegebenem Endpunkt.
#[derive(Deserialize)]
struct Index {
    #[serde(rename = "_links")]
    links: BTreeMap<String, Link>,
}

#[derive(Deserialize)]
struct Link {
    #[serde(default)]
    templated: bool,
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
    let body: LoggersBody = serde_json::from_str(body).ok()?;
    let logger = |(name, l): (String, Levels), group| Logger { name, configured: l.configured_level, effective: l.effective_level, group };
    let mut loggers: Vec<Logger> = body.loggers.into_iter().map(|l| logger(l, false)).collect();
    // Nach Namen, ROOT zuerst; die Gruppen dahinter.
    loggers.sort_by_key(|l| l.name != "ROOT");
    loggers.extend(body.groups.into_iter().map(|g| logger(g, true)));
    Some(Loggers { levels: body.levels, loggers })
}

/// Die freigegebenen Endpunkte aus `GET /actuator`, etwa `health` und `info`. `None`, wenn die
/// Antwort nicht vom Actuator stammt.
fn parse_exposure(body: &str) -> Option<Vec<String>> {
    let index: Index = serde_json::from_str(body).ok()?;
    // Neben jedem Endpunkt stehen Vorlagen wie `health-path`; die sind keine eigenen Endpunkte.
    let endpoints = index.links.into_iter().filter(|(id, link)| id != "self" && !link.templated).map(|(id, _)| id);
    Some(endpoints.filter(|id| id.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))).collect())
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
fn container_for(workload: &Value, port: u16) -> Result<&Value, Error> {
    match list(workload, "/spec/template/spec/containers").find(|c| list(c, "/ports").any(|p| port_at(p, "/containerPort") == Some(port))) {
        Some(container) => Ok(container),
        None => kube::app_container(workload),
    }
}

/// Gibt ein Container im Pod `/loggers` über `EXPOSURE_VAR` frei?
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
    let mut pods = w.ready_pods(oc, workload).await?;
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
    match find(oc, w, pod).await {
        Ok(Actuator::Loggers(endpoint, list)) => {
            endpoints.remember(w, endpoint);
            Ok(View::Ready { exposed, pods: pods.len(), levels: list.levels, loggers: list.loggers })
        }
        Ok(Actuator::Hidden { port, .. }) => {
            let outside = if exposed { Vec::new() } else { kube::outside(oc, w.context(), w.namespace(), pod, port).await };
            Ok(View::Hidden { exposed, outside })
        }
        Err(e) if exposed => Ok(View::Error { exposed, message: e.message }),
        Err(e) => Err(e),
    }
}

/// Gibt `/loggers` am Workload frei; seine Pods starten dabei neu.
pub async fn expose(oc: &Oc, w: &WorkloadRef) -> Result<(), Error> {
    let workload = w.get(oc).await?;
    ensure_loggers_allowed(oc, w, &workload).await?;
    if exposed(&workload) {
        return Ok(());
    }
    let pods = w.ready_pods(oc, &workload).await?;
    let pod = pods.first().ok_or_else(no_ready_pod)?;
    let (port, others) = match find(oc, w, pod).await? {
        Actuator::Hidden { port, exposed } => (port, exposed),
        // Schon freigegeben; nichts zu tun.
        Actuator::Loggers(..) => return Ok(()),
    };
    // Die Suche dauert. Der Patch baut auf dem Workload danach auf, damit sich die Annotation keinen
    // Wert merkt, den inzwischen etwa ein Deploy geändert hat.
    let workload = w.get(oc).await?;
    ensure_loggers_allowed(oc, w, &workload).await?;
    if exposed(&workload) {
        return Ok(());
    }
    rework::apply(oc, w, &expose_patch(container_for(&workload, port)?, &others)?).await
}

/// Nimmt die Freigabe von `/loggers` zurück; die Pods starten dabei neu.
pub async fn conceal(oc: &Oc, w: &WorkloadRef) -> Result<(), Error> {
    let workload = w.get(oc).await?;
    ensure_loggers_allowed(oc, w, &workload).await?;
    match conceal_patch(&workload) {
        Some(patch) => rework::apply(oc, w, &patch).await,
        None => Ok(()),
    }
}

/// Darf der angemeldete Nutzer die Logger des Workloads gerade ändern? Ist er umgeleitet, nur wer
/// umgeleitet hat: Die Pods im Cluster sind dann nur der Weiterleiter, die App läuft bei ihm.
/// Nach dem Nutzer fragt ocdeck nur, wenn es darauf ankommt.
async fn ensure_loggers_allowed(oc: &Oc, w: &WorkloadRef, workload: &Value) -> Result<(), Error> {
    let Some(owner) = rework::redirect_owner(workload) else { return Ok(()) };
    let user = match owner {
        rework::RedirectOwner::User(_) => Some(crate::cluster::whoami(oc, w.context()).await?),
        rework::RedirectOwner::Unknown => None,
    };
    rework::allow(&rework::Active { redirect: Some(owner), ..Default::default() }, rework::Action::Loggers { user: user.as_deref() })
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
    ensure_loggers_allowed(oc, w, &workload).await?;
    let pods = logger_pods(oc, w, &workload).await?;
    let first = pods.first().ok_or_else(no_ready_pod)?;
    let endpoint = endpoints.get_or_find(oc, w, first).await?;
    let targets = pods.iter().map(|p| w.pod(p, None)).collect::<Result<Vec<_>, _>>()?;
    // Erst sammeln, dann streamen: Eine Closure im Strom macht den Future für axum zu wenig allgemein.
    let set: Vec<_> = targets.iter().map(|pod| set_level_in(oc, pod, &endpoint, logger, level)).collect();
    let results: Vec<Result<(), Error>> = stream::iter(set).buffered(PODS_AT_ONCE).collect().await;
    let mut failed: Vec<(&PodContainer, Error)> = targets.iter().zip(results).filter_map(|(pod, r)| Some((pod, r.err()?))).collect();
    if !failed.is_empty() && failed.len() == targets.len() {
        return Err(failed.remove(0).1);
    }
    let failed = failed.into_iter().map(|(pod, e)| Failure { pod: pod.pod().to_string(), message: e.message }).collect();
    Ok(Applied { pods: targets.len(), failed })
}

/// Ein Port, auf dem der Actuator liegen kann, mit den Pfaden bis vor `/loggers`, der
/// wahrscheinlichste zuerst.
#[derive(Debug, PartialEq)]
struct Candidate {
    port: u16,
    bases: Vec<String>,
}

/// Wo der Actuator liegen kann, die wahrscheinlichsten Ports zuerst. Grundlage sind die Ports der
/// Container und die üblichen Umgebungsvariablen von Spring Boot.
fn candidates(pod: &Value) -> Vec<Candidate> {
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

    let mut out: Vec<Candidate> = Vec::new();
    for (_, port) in ports {
        if out.len() == MAX_CANDIDATES {
            break;
        }
        if out.iter().any(|c| c.port == port) {
            continue;
        }
        // Ein eigener Management-Port kennt den Kontextpfad der App nicht.
        let in_context = (Some(port) != management && !context.is_empty()).then(|| format!("{context}{base}"));
        out.push(Candidate { port, bases: in_context.into_iter().chain([base.clone()]).collect() });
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

async fn open_tunnel(oc: &Oc, pod: &PodContainer, remote: u16) -> Result<Tunnel, Error> {
    let (target, ports) = (pod.target(), format!(":{remote}"));
    let args = Oc::in_namespace(pod.context(), pod.namespace(), &["port-forward"], &["--address=127.0.0.1", &target, &ports]);
    let (mut child, mut entry) = oc.start(&args, |_| {})?;
    // Beide Ausgaben müssen gelesen werden, solange oc läuft: Schreibt es in eine geschlossene Leitung, endet es.
    let mut out = BufReader::new(child.stdout.take().expect("stdout ist umgeleitet")).lines();
    let mut stderr = Stderr::drain(child.stderr.take().expect("stderr ist umgeleitet"));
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
    let silent = if ready.is_err() { Error::new(ErrorKind::Unreachable, "Der Forward kam nicht zustande.") } else { Error::other("Der Forward endete sofort.") };
    Err(entry.fail(None, explain_or(&stderr.text().await, silent)))
}

impl Tunnel {
    async fn close(mut self) {
        let _ = self.child.kill().await;
    }
}

/// Was ein Port über den Actuator verrät.
enum Probe {
    /// Der Actuator antwortet: mit den Loggern oder ohne Freigabe für `/loggers`.
    Answer(Actuator),
    /// Der Actuator verlangt eine Anmeldung.
    Locked,
    Nothing,
    /// Der Forward kam nicht zustande, etwa ohne Recht auf `pods/portforward`.
    Failed(Error),
}

async fn probe(oc: &Oc, pod: &PodContainer, candidate: &Candidate) -> Probe {
    let port = candidate.port;
    let tunnel = match open_tunnel(oc, pod, port).await {
        Ok(t) => t,
        Err(e) => return Probe::Failed(e),
    };
    let mut outcome = Probe::Nothing;
    for base in &candidate.bases {
        match http::request(tunnel.local, "GET", &format!("{base}/loggers"), &[], None, Some(HTTP_TIMEOUT)).await {
            Ok((200, body)) => {
                if let Some(loggers) = parse_loggers(&body) {
                    outcome = Probe::Answer(Actuator::Loggers(Endpoint { port, base: base.clone() }, loggers));
                    break;
                }
            }
            Ok((401 | 403, _)) => outcome = Probe::Locked,
            Ok((404, _)) => {
                if let Ok((200, body)) = http::request(tunnel.local, "GET", base, &[], None, Some(HTTP_TIMEOUT)).await {
                    if let Some(exposed) = parse_exposure(&body) {
                        outcome = Probe::Answer(Actuator::Hidden { port, exposed });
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

/// Sucht den Actuator in `pod`, einem Pod des Workloads, und liefert ihn mit der Liste der Logger.
/// Alle Ports werden zugleich ausprobiert, jeder über einen eigenen Forward.
async fn find(oc: &Oc, w: &WorkloadRef, pod: &Value) -> Result<Actuator, Error> {
    let target = w.pod(pod, None)?;
    let candidates = candidates(pod);
    let probes = join_all(candidates.iter().map(|c| probe(oc, &target, c))).await;
    judge(probes, &candidates)
}

/// Was die Proben der `candidates` (in derselben Reihenfolge) ergeben. Ein Actuator mit Loggern geht
/// vor einem ohne Freigabe; sonst gilt der wahrscheinlichste Port.
fn judge(probes: Vec<Probe>, candidates: &[Candidate]) -> Result<Actuator, Error> {
    let (mut hidden, mut locked, mut reached, mut failure) = (None, false, false, None);
    for result in probes {
        match result {
            Probe::Answer(found @ Actuator::Loggers(..)) => return Ok(found),
            Probe::Answer(answer) => hidden = hidden.or(Some(answer)),
            Probe::Locked => locked = true,
            Probe::Nothing => reached = true,
            Probe::Failed(e) => failure = failure.or(Some(e)),
        }
    }
    if let Some(hidden) = hidden {
        return Ok(hidden);
    }
    // Kam kein einziger Forward zustande, liegt es daran und nicht am Dienst.
    if let (false, false, Some(e)) = (locked, reached, failure) {
        return Err(e);
    }
    let message = if locked {
        "Der Actuator verlangt eine Anmeldung; ocdeck kommt an /loggers nicht heran.".to_string()
    } else {
        let tried = candidates.iter().map(|c| c.port.to_string()).collect::<Vec<_>>().join(", ");
        format!("Kein Spring Boot Actuator gefunden (Ports {tried}).")
    };
    Err(Error::other(message))
}

/// Setzt den Level eines Loggers in einem Pod. `level: None` setzt ihn zurück.
async fn set_level_in(oc: &Oc, pod: &PodContainer, endpoint: &Endpoint, logger: &str, level: Option<&str>) -> Result<(), Error> {
    let tunnel = open_tunnel(oc, pod, endpoint.port).await?;
    let body = json!({ "configuredLevel": level }).to_string();
    let result = http::request(tunnel.local, "POST", &format!("{}/loggers/{logger}", endpoint.base), &[], Some(&body), Some(HTTP_TIMEOUT)).await;
    tunnel.close().await;
    match result? {
        (200 | 204, _) => Ok(()),
        (status, _) => Err(Error::other(format!("Der Actuator antwortete mit {status}."))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::oc::FakeReply;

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
        let pod = json!({"spec": {"containers": [{"name": "app",
            "ports": [{"name": "http", "containerPort": 8080}, {"name": "management", "containerPort": 8081},
                      {"name": "jdwp", "containerPort": 5005}, {"containerPort": 7000, "protocol": "UDP"}],
            "env": [{"name": "SERVER_SERVLET_CONTEXT_PATH", "value": "/api/"}]}]}});
        let c = candidates(&pod);
        let ports: Vec<u16> = c.iter().map(|c| c.port).collect();
        assert_eq!(ports, [8081, 8080, 9090], "ohne Debug-Agent, UDP und doppelte Ports");
        assert_eq!(c[0].bases, ["/api/actuator", "/actuator"]);

        let own_port = json!({"spec": {"containers": [{"name": "app", "env": [
            {"name": "MANAGEMENT_SERVER_PORT", "value": "9000"}, {"name": "SERVER_SERVLET_CONTEXT_PATH", "value": "/api"},
            {"name": "MANAGEMENT_ENDPOINTS_WEB_BASE_PATH", "value": "/manage"}]}]}});
        let c = candidates(&own_port);
        assert_eq!(c[0], Candidate { port: 9000, bases: vec!["/manage".into()] });
        assert_eq!(c[1], Candidate { port: 8080, bases: vec!["/api/manage".into(), "/manage".into()] });

        let odd = json!({"spec": {"containers": [{"name": "app", "env": [
            {"name": "MANAGEMENT_ENDPOINTS_WEB_BASE_PATH", "value": "/a b\r\nX: 1"}]}]}});
        assert!(candidates(&odd).iter().all(|c| c.bases == ["/actuator"]));
    }

    #[test]
    fn loggers_win_and_otherwise_the_likeliest_port() {
        let ports = |ports: &[u16]| ports.iter().map(|&port| Candidate { port, bases: vec!["/actuator".into()] }).collect::<Vec<_>>();
        let three = ports(&[8081, 8080, 9090]);
        let hidden = |port| Probe::Answer(Actuator::Hidden { port, exposed: vec!["health".into()] });
        let endpoint = Endpoint { port: 9090, base: "/actuator".into() };
        let loggers = Probe::Answer(Actuator::Loggers(endpoint, Loggers { levels: Vec::new(), loggers: Vec::new() }));
        assert!(matches!(judge(vec![hidden(8081), Probe::Nothing, loggers], &three), Ok(Actuator::Loggers(e, _)) if e.port == 9090));
        assert!(matches!(judge(vec![Probe::Locked, hidden(8080), hidden(9090)], &three), Ok(Actuator::Hidden { port: 8080, .. })));

        // Kam kein Forward zustande, ist das der Fehler; sonst fehlt der Actuator.
        let failed = |why: &str| Probe::Failed(Error::other(why));
        let two = ports(&[8080, 9090]);
        assert_eq!(judge(vec![failed("erster"), failed("zweiter")], &two).err().unwrap().message, "erster");
        let missing = judge(vec![failed("erster"), Probe::Nothing], &two).err().unwrap();
        assert_eq!(missing.message, "Kein Spring Boot Actuator gefunden (Ports 8080, 9090).");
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

        let container = |env: Value| json!({"name": "app", "env": env});
        assert_eq!(exposure_var(&container(json!([]))), Ok(None));
        assert_eq!(exposure_var(&container(json!([{"name": EXPOSURE_VAR, "value": "health"}]))), Ok(Some("health".into())));
        assert!(exposure_var(&container(json!([{"name": EXPOSURE_VAR, "valueFrom": {"configMapKeyRef": {"name": "m", "key": "k"}}}]))).is_err());

        let pod = |value: &str| json!({"spec": {"containers": [{"name": "app", "env": [{"name": EXPOSURE_VAR, "value": value}]}]}});
        assert!(pod_exposes(&pod("health,loggers")) && pod_exposes(&pod("*")));
        assert!(!pod_exposes(&pod("health,info")) && !pod_exposes(&json!({"spec": {"containers": [{"name": "app"}]}})));

        // Die Annotation ohne die Variable (etwa nach `oc rollout undo`) gilt nicht als Freigabe.
        let workload = |env: Value| json!({"metadata": {"annotations": {Before::KEY: ""}}, "spec": {"template": {"spec": {"containers": [
            {"name": "proxy", "ports": [{"containerPort": 15000}]},
            {"name": "app", "ports": [{"containerPort": 8080}], "env": env}]}}}});
        let on = workload(json!([{"name": EXPOSURE_VAR, "value": "health,loggers"}]));
        assert!(exposed(&on) && !exposed(&workload(json!([]))));
        // Die Variable kommt an den Container mit dem Port des Actuators.
        assert_eq!(str_at(container_for(&on, 8080).unwrap(), "/name"), Some("app"));
        assert_eq!(str_at(container_for(&on, 9999).unwrap(), "/name"), Some("proxy"));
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

    /// Ein Workload mit freigegebenen Loggern; `redirect` steht, falls gegeben, als Umleitung daneben.
    fn exposed_workload(redirect: Option<&str>) -> Value {
        let mut annotations = json!({Before::KEY: "health"});
        if let Some(r) = redirect {
            annotations[rework::REDIRECT] = json!(r);
        }
        json!({"metadata": {"name": "orders-api", "annotations": annotations}, "spec": {"replicas": 1,
            "selector": {"matchLabels": {"app": "orders-api"}},
            "template": {"spec": {"containers": [{"name": "app", "ports": [{"containerPort": 8080}],
                "env": [{"name": EXPOSURE_VAR, "value": "health,loggers"}]}]}}}})
    }

    /// Ein `oc` mit `workload`, einem bereiten Pod und `me` als angemeldetem Nutzer; daneben, was es
    /// ausführte.
    fn cluster(workload: Value, me: &'static str) -> (Oc, std::sync::Arc<Mutex<Vec<Vec<String>>>>) {
        let calls = std::sync::Arc::new(Mutex::new(Vec::new()));
        let seen = calls.clone();
        let oc = Oc::fake(tokio::sync::broadcast::channel(64).0, move |args| {
            seen.lock().unwrap().push(args.to_vec());
            let has = |a: &str| args.iter().any(|x| x == a);
            if has("whoami") {
                FakeReply::ok(format!("{me}\n"))
            } else if has("get") && has("deployment/orders-api") {
                FakeReply::json(&workload)
            } else if has("get") && has("pods") {
                let pod = json!({"metadata": {"name": "orders-api-1"}, "spec": {"containers": [{"name": "app", "ports": [{"containerPort": 8080}]}]},
                    "status": {"phase": "Running", "conditions": [{"type": "Ready", "status": "True"}]}});
                FakeReply::json(&json!({"items": [pod]}))
            } else {
                FakeReply::ok("")
            }
        });
        (oc, calls)
    }

    fn orders() -> WorkloadRef {
        WorkloadRef::new("dev", "shop", "deployment/orders-api").unwrap()
    }

    /// Die Befehle im Protokoll, auch die, die `oc.start` gar nicht erst startete (`port-forward`).
    fn commands(oc: &Oc) -> Vec<String> {
        oc.history().into_iter().map(|r| r.command).collect()
    }

    fn ran(oc: &Oc, word: &str) -> bool {
        commands(oc).iter().any(|c| c.split(' ').any(|w| w == word))
    }

    #[tokio::test]
    async fn the_loggers_of_someone_elses_redirect_stay_as_they_are() {
        let bens = r#"{"container":"app","user":"ben","since":1}"#;
        for redirect in [bens, "{kaputt"] {
            let (oc, _) = cluster(exposed_workload(Some(redirect)), "anna");
            let e = expose(&oc, &orders()).await.unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid, "{}", e.message);
            let e = conceal(&oc, &orders()).await.unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid, "{}", e.message);
            let e = set_level(&oc, &Endpoints::default(), &orders(), "ROOT", Some("DEBUG")).await.err().expect("abgelehnt");
            assert_eq!(e.kind, ErrorKind::Invalid, "{}", e.message);
            if redirect == bens {
                assert!(e.message.contains("Nur ben darf"), "{}", e.message);
            } else {
                assert!(e.message.contains("lassen sich dort gerade nicht ändern"), "{}", e.message);
                assert!(!ran(&oc, "whoami"), "ohne lesbaren Nutzer gibt es niemanden zu vergleichen");
            }
            assert!(!ran(&oc, "patch") && !ran(&oc, "port-forward") && !ran(&oc, "pods"), "{:?}", commands(&oc));
        }
    }

    #[tokio::test]
    async fn whoever_redirected_may_conceal_the_loggers() {
        let annas = r#"{"container":"app","user":"anna","since":1}"#;
        let (oc, calls) = cluster(exposed_workload(Some(annas)), "anna");
        conceal(&oc, &orders()).await.unwrap();
        assert!(ran(&oc, "whoami"));
        let calls = calls.lock().unwrap();
        let patches: Vec<&Vec<String>> = calls.iter().filter(|a| a.iter().any(|x| x == "patch")).collect();
        assert_eq!(patches.len(), 1);
        let patch: Value = serde_json::from_str(patches[0].last().unwrap()).unwrap();
        assert_eq!(Some(patch.clone()), conceal_patch(&exposed_workload(Some(annas))));
        assert!(patch["metadata"]["annotations"].get(rework::REDIRECT).is_none(), "die Umleitung bleibt: {patch}");
    }

    #[tokio::test]
    async fn concealing_without_a_redirect_does_not_ask_who_is_logged_in() {
        let (oc, _) = cluster(exposed_workload(None), "anna");
        conceal(&oc, &orders()).await.unwrap();
        assert!(!ran(&oc, "whoami"), "{:?}", commands(&oc));
        assert!(ran(&oc, "patch"));
    }

    /// Freigabe und Umleitung merken sich ihren Stand in getrennten Annotationen und Feldern: Die
    /// Patches der Logger berühren nichts von der Umleitung.
    #[test]
    fn the_patches_of_the_loggers_leave_the_redirect_alone() {
        let annas = r#"{"container":"app","user":"anna","since":1,"ports":[8080],"ready":8080,"tunnel":47990,"health":47991}"#;
        let w = exposed_workload(Some(annas));
        let container = &w["spec"]["template"]["spec"]["containers"][0];
        let expose = expose_patch(container, &["health".into()]).unwrap();
        let back = conceal_patch(&w).unwrap();
        for patch in [&expose, &back] {
            assert_eq!(patch["metadata"]["annotations"].as_object().unwrap().keys().collect::<Vec<_>>(), [Before::KEY]);
            let spec = &patch["spec"];
            assert_eq!(spec.as_object().unwrap().keys().collect::<Vec<_>>(), ["template"], "keine Anzahl der Pods: {patch}");
            assert_eq!(spec["template"]["spec"].as_object().unwrap().keys().collect::<Vec<_>>(), ["containers"], "kein Volume: {patch}");
            let c = &spec["template"]["spec"]["containers"][0];
            let mut keys: Vec<&String> = c.as_object().unwrap().keys().collect();
            keys.sort();
            assert_eq!(keys, ["env", "name"], "kein Befehl, keine Probe: {patch}");
            let names: Vec<&str> = list(c, "/env").filter_map(|e| str_at(e, "/name")).collect();
            assert_eq!(names, [EXPOSURE_VAR]);
        }
    }
}
