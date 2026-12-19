//! Changing log levels at runtime through Spring Boot Actuator (`/actuator/loggers`).
//!
//! For each pod ocdeck opens a short `oc port-forward` and sends the request through it to
//! localhost. Nothing goes to other addresses. A changed level holds in each pod until the pod
//! restarts.
//!
//! If the service doesn't expose `/loggers`, ocdeck can do that. In Spring Boot the environment
//! variable `MANAGEMENT_ENDPOINTS_WEB_EXPOSURE_INCLUDE` on the workload wins over `application.yml`.
//! Its value is the endpoints exposed already (from `GET /actuator`) plus `loggers`. That restarts
//! the pods. An annotation on the workload (`ocdeck/exposure-before`) remembers the previous value
//! until “Stop exposing” writes it back. Until then `/loggers` is open to everyone who reaches the
//! pod in the cluster, so this is for dev environments only.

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

/// Spring Boot reads from this which endpoints can be reached over HTTP.
const EXPOSURE_VAR: &str = "MANAGEMENT_ENDPOINTS_WEB_EXPOSURE_INCLUDE";

/// Spring Boot's levels. Only some logging systems know FATAL (Log4j2), the others refuse it.
const LEVELS: [&str; 7] = ["TRACE", "DEBUG", "INFO", "WARN", "ERROR", "FATAL", "OFF"];
const TUNNEL_TIMEOUT: Duration = Duration::from_secs(15);
const HTTP_TIMEOUT: Duration = Duration::from_secs(10);
/// During the search every port gets its own forward, all at once. ocdeck doesn't try more than this.
const MAX_CANDIDATES: usize = 5;
/// This many pods get a new level at once, each through its own forward.
const PODS_AT_ONCE: usize = 5;

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Logger {
    name: String,
    /// Level set explicitly. Without one the logger inherits its level.
    configured: Option<String>,
    effective: Option<String>,
    /// A Spring Boot group like `web` or `sql`.
    group: bool,
}

/// Where a service's actuator answers.
#[derive(Clone, Debug, PartialEq)]
struct Endpoint {
    port: u16,
    /// Path up to `/loggers`, mostly `/actuator`.
    base: String,
}

/// Where the workloads' actuators answer, once they have been found.
#[derive(Default)]
pub struct Endpoints(Mutex<HashMap<String, Endpoint>>);

impl Endpoints {
    fn remember(&self, w: &WorkloadRef, endpoint: Endpoint) {
        self.0.lock().unwrap().insert(w.key(), endpoint);
    }

    /// The remembered endpoint of the workload, otherwise the one found in `pod`.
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
            Actuator::Hidden { .. } => Err(Error::invalid("The service doesn't expose /actuator/loggers.")),
        }
    }
}

/// A service's loggers, the way the UI shows them.
#[derive(Debug)]
pub(crate) struct Loggers {
    levels: Vec<String>,
    loggers: Vec<Logger>,
}

/// The answer to `GET …/loggers`, the way Spring Boot sends it.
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

/// The answer to `GET /actuator`, with one link per exposed endpoint.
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

/// What a pod's actuator offers.
enum Actuator {
    Loggers(Endpoint, Loggers),
    /// The actuator is there on `port`, but `/loggers` is not exposed. `exposed` lists the endpoints
    /// it does expose.
    Hidden {
        port: u16,
        exposed: Vec<String>,
    },
}

pub fn valid_logger(name: &str) -> bool {
    !name.is_empty() && name.len() <= 300 && name.chars().all(|c| c.is_ascii_alphanumeric() || "._$-".contains(c))
}

pub fn valid_level(level: &str) -> bool {
    LEVELS.contains(&level)
}

/// Reads the answer to `GET /actuator/loggers`. `None` if it doesn't come from there.
pub(crate) fn parse_loggers(body: &str) -> Option<Loggers> {
    let body: LoggersBody = serde_json::from_str(body).ok()?;
    let logger = |(name, l): (String, Levels), group| Logger { name, configured: l.configured_level, effective: l.effective_level, group };
    let mut loggers: Vec<Logger> = body.loggers.into_iter().map(|l| logger(l, false)).collect();
    // By name with ROOT first, and the groups after them.
    loggers.sort_by_key(|l| l.name != "ROOT");
    loggers.extend(body.groups.into_iter().map(|g| logger(g, true)));
    Some(Loggers { levels: body.levels, loggers })
}

/// The exposed endpoints from `GET /actuator`, like `health` and `info`. `None` if the answer doesn't
/// come from the actuator.
pub(crate) fn parse_exposure(body: &str) -> Option<Vec<String>> {
    let index: Index = serde_json::from_str(body).ok()?;
    // Next to each endpoint there are templates like `health-path`. They are not endpoints of their own.
    let endpoints = index.links.into_iter().filter(|(id, link)| id != "self" && !link.templated).map(|(id, _)| id);
    Some(endpoints.filter(|id| id.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))).collect())
}

/// The value for `EXPOSURE_VAR`. It is what is exposed already, plus `loggers`.
fn exposure_with_loggers(exposed: &[String]) -> String {
    let mut ids: Vec<&str> = exposed.iter().map(String::as_str).filter(|id| *id != "loggers").collect();
    ids.push("loggers");
    ids.join(",")
}

/// The value of `EXPOSURE_VAR` on the container before the exposure, or `None` if the variable was not
/// there. In the annotation it is plain text, empty for `None`.
#[derive(Debug, PartialEq)]
pub(crate) struct Before(Option<String>);

impl Remembered for Before {
    const KEY: &'static str = "ocdeck/exposure-before";

    fn decode(text: &str) -> Option<Self> {
        Some(Self(Some(text).filter(|v| !v.is_empty()).map(str::to_string)))
    }

    fn encode(&self) -> String {
        self.0.clone().unwrap_or_default()
    }
}

/// Is ocdeck's exposure in effect on the workload? The annotation alone is not enough, because after
/// `oc rollout undo` it is there without the variable.
pub fn exposed(workload: &Value) -> bool {
    Before::of(workload).is_some() && workload.pointer("/spec/template").is_some_and(pod_exposes)
}

/// The container in the pod template that gets the variable. It is the one with the actuator's port,
/// otherwise the first one.
fn container_for(workload: &Value, port: u16) -> Result<&Value, Error> {
    match list(workload, "/spec/template/spec/containers").find(|c| list(c, "/ports").any(|p| port_at(p, "/containerPort") == Some(port))) {
        Some(container) => Ok(container),
        None => kube::app_container(workload),
    }
}

/// Does a container in the pod expose `/loggers` through `EXPOSURE_VAR`?
fn pod_exposes(pod: &Value) -> bool {
    list(pod, "/spec/containers").any(container_exposes)
}

fn container_exposes(container: &Value) -> bool {
    kube::named(container, "/env", EXPOSURE_VAR)
        .and_then(|e| str_at(e, "/value"))
        .is_some_and(|v| v.split(',').any(|id| matches!(id.trim(), "loggers" | "*")))
}

/// `EXPOSURE_VAR` as it is on the container. If the value comes from a ConfigMap or a Secret, ocdeck
/// doesn't change it, because only the value could be written back, not the source.
fn exposure_var(container: &Value) -> Result<Option<String>, Error> {
    match kube::named(container, "/env", EXPOSURE_VAR) {
        None => Ok(None),
        Some(e) if e.get("valueFrom").is_some() => {
            Err(Error::invalid(format!("{EXPOSURE_VAR} on the container comes from a ConfigMap or a Secret. Add loggers there.")))
        }
        Some(e) => Ok(text(e, "/value").filter(|v| !v.is_empty())),
    }
}

fn no_ready_pod() -> Error {
    Error::new(ErrorKind::NoPod, "No pod is ready right now.")
}

/// The ready pods whose loggers ocdeck can change. If ocdeck exposed `/loggers`, these are only the
/// pods with the exposure. The others go away with the restart.
async fn logger_pods(oc: &Oc, w: &WorkloadRef, workload: &Value) -> Result<Vec<Value>, Error> {
    let mut pods = w.ready_pods(oc, workload).await?;
    if exposed(workload) {
        pods.retain(pod_exposes);
    }
    Ok(pods)
}

/// What the UI learns about a service's loggers. `exposed` means ocdeck's exposure is in effect. Only
/// then are there `starting` and `error`.
#[derive(Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum View {
    /// The loggers from the newest ready pod. A new level holds in all `pods`.
    Ready { exposed: bool, pods: usize, levels: Vec<String>, loggers: Vec<Logger> },
    /// The actuator doesn't expose `/loggers`. `outside` names routes and ingresses through which an
    /// exposure could also be reached from outside the cluster.
    Hidden { exposed: bool, outside: Vec<String> },
    /// After the exposure no new pod is ready yet.
    Starting { exposed: bool },
    /// Reading failed. This doesn't come as an error, so the UI can still stop the exposure.
    Error { exposed: bool, message: String },
}

/// A service's loggers, read from its newest ready pod.
pub async fn view(oc: &Oc, endpoints: &Endpoints, w: &WorkloadRef) -> Result<View, Error> {
    let workload = w.get(oc).await?;
    let exposed = exposed(&workload);
    let pods = logger_pods(oc, w, &workload).await?;
    let Some(pod) = pods.first() else {
        let wanted = kube::u64_at(&workload, "/spec/replicas").unwrap_or(1);
        return match (exposed, wanted) {
            (true, 0) => Ok(View::Error { exposed, message: "The service has no pods.".into() }),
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

/// Exposes `/loggers` on the workload. Its pods restart.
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
        // Exposed already, nothing to do.
        Actuator::Loggers(..) => return Ok(()),
    };
    // The search takes a while. The patch builds on the workload as it is afterwards, so the annotation
    // doesn't remember a value that something like a deploy has changed in the meantime.
    let workload = w.get(oc).await?;
    ensure_loggers_allowed(oc, w, &workload).await?;
    if exposed(&workload) {
        return Ok(());
    }
    rework::apply(oc, w, &expose_patch(container_for(&workload, port)?, &others)?).await
}

/// Takes back the exposure of `/loggers`. The pods restart.
pub async fn conceal(oc: &Oc, w: &WorkloadRef) -> Result<(), Error> {
    let workload = w.get(oc).await?;
    ensure_loggers_allowed(oc, w, &workload).await?;
    match conceal_patch(&workload) {
        Some(patch) => rework::apply(oc, w, &patch).await,
        None => Ok(()),
    }
}

/// May the logged-in user change the workload's loggers right now? If it is redirected, only the user
/// who redirected may, because the pods in the cluster are only the relay then and the app runs on
/// that user's machine. ocdeck only asks for the user when it matters.
async fn ensure_loggers_allowed(oc: &Oc, w: &WorkloadRef, workload: &Value) -> Result<(), Error> {
    let Some(owner) = rework::redirect_owner(workload) else { return Ok(()) };
    let user = match owner {
        rework::RedirectOwner::User(_) => Some(crate::cluster::whoami(oc, w.context()).await?),
        rework::RedirectOwner::Unknown => None,
    };
    rework::allow(&rework::Active { redirect: Some(owner), ..Default::default() }, rework::Action::Loggers { user: user.as_deref() })
}

/// The patch that exposes. It sets `EXPOSURE_VAR` on the container to the endpoints exposed already
/// (`exposed`) plus `loggers`, and puts the previous value into the annotation.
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

/// The patch that takes the exposure back. The container that exposes `/loggers` gets the value from
/// before the exposure (or loses the variable if there was none), and the annotation goes. If no
/// container exposes anymore, only the annotation goes. `None` means it is not exposed.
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

/// What setting a level gave, with the number of pods it was tried in and where it failed.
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

/// Sets a logger's level in all ready pods of the service. `level: None` resets it. If it fails
/// everywhere, that is the error.
pub async fn set_level(oc: &Oc, endpoints: &Endpoints, w: &WorkloadRef, logger: &str, level: Option<&str>) -> Result<Applied, Error> {
    let workload = w.get(oc).await?;
    ensure_loggers_allowed(oc, w, &workload).await?;
    let pods = logger_pods(oc, w, &workload).await?;
    let first = pods.first().ok_or_else(no_ready_pod)?;
    let endpoint = endpoints.get_or_find(oc, w, first).await?;
    let targets = pods.iter().map(|p| w.pod(p, None)).collect::<Result<Vec<_>, _>>()?;
    // Collect first, then stream. A closure in the stream makes the future not general enough for axum.
    let set: Vec<_> = targets.iter().map(|pod| set_level_in(oc, pod, &endpoint, logger, level)).collect();
    let results: Vec<Result<(), Error>> = stream::iter(set).buffered(PODS_AT_ONCE).collect().await;
    let mut failed: Vec<(&PodContainer, Error)> = targets.iter().zip(results).filter_map(|(pod, r)| Some((pod, r.err()?))).collect();
    if !failed.is_empty() && failed.len() == targets.len() {
        return Err(failed.remove(0).1);
    }
    let failed = failed.into_iter().map(|(pod, e)| Failure { pod: pod.pod().to_string(), message: e.message }).collect();
    Ok(Applied { pods: targets.len(), failed })
}

/// A port the actuator may be on, with the paths up to `/loggers`, the likeliest first.
#[derive(Debug, PartialEq)]
struct Candidate {
    port: u16,
    bases: Vec<String>,
}

/// Where the actuator may be, the likeliest ports first. This is based on the containers' ports and
/// the usual Spring Boot environment variables.
fn candidates(pod: &Value) -> Vec<Candidate> {
    let containers: Vec<&Value> = list(pod, "/spec/containers").collect();
    let env = |name: &str| containers.iter().find_map(|c| kube::named(c, "/env", name)).and_then(|e| str_at(e, "/value"));
    // The path ends up in the request line. Only visible characters, no space, no line break.
    let path = |v: Option<&str>| {
        v.filter(|p| p.starts_with('/') && p.chars().all(|c| c.is_ascii_graphic())).map(|p| p.trim_end_matches('/').to_string())
    };
    let base = path(env("MANAGEMENT_ENDPOINTS_WEB_BASE_PATH")).unwrap_or_else(|| "/actuator".into());
    let context = path(env("SERVER_SERVLET_CONTEXT_PATH").or_else(|| env("SERVER_SERVLET_CONTEXTPATH"))).unwrap_or_default();
    let management = env("MANAGEMENT_SERVER_PORT").and_then(|p| p.trim().parse::<u16>().ok());

    // (rank, port). The smaller the rank, the likelier it is the actuator.
    let mut ports: Vec<(u8, u16)> = management.map(|p| (0, p)).into_iter().collect();
    for port in containers.iter().flat_map(|c| list(c, "/ports")) {
        let Some(number) = port_at(port, "/containerPort") else { continue };
        let name = str_at(port, "/name").unwrap_or_default().to_lowercase();
        let protocol = str_at(port, "/protocol").unwrap_or("TCP");
        // Not HTTP. Debug agent, gRPC and TLS (ocdeck has no client for TLS).
        if protocol != "TCP"
            || number == crate::debug::REMOTE_PORT
            || ["debug", "jdwp", "grpc", "https", "tls"].iter().any(|n| name.contains(n))
        {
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
    // 8080 is Spring Boot's default port. 8081 and 9090 are common management ports.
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
        // A separate management port doesn't know the app's context path.
        let in_context = (Some(port) != management && !context.is_empty()).then(|| format!("{context}{base}"));
        out.push(Candidate { port, bases: in_context.into_iter().chain([base.clone()]).collect() });
    }
    out
}

/// An `oc port-forward` to a pod, for as long as it is needed.
struct Tunnel {
    child: Child,
    local: u16,
    /// The entry in the command history. It ends with the tunnel.
    _entry: LogEntry,
}

/// Reads the local side from "Forwarding from 127.0.0.1:41234 -> 8080".
fn forwarded_port(line: &str) -> Option<u16> {
    let rest = line.strip_prefix("Forwarding from 127.0.0.1:")?;
    rest.split_once(" -> ")?.0.parse().ok()
}

async fn open_tunnel(oc: &Oc, pod: &PodContainer, remote: u16) -> Result<Tunnel, Error> {
    let (target, ports) = (pod.target(), format!(":{remote}"));
    let args = Oc::in_namespace(pod.context(), pod.namespace(), &["port-forward"], &["--address=127.0.0.1", &target, &ports]);
    let (mut child, mut entry) = oc.start(&args, |_| {})?;
    // Both outputs must be read while oc runs. If it writes into a closed pipe, it ends.
    let mut out = BufReader::new(child.stdout.take().expect("stdout is piped")).lines();
    let mut stderr = Stderr::drain(child.stderr.take().expect("stderr is piped"));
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
    let silent = if ready.is_err() {
        Error::new(ErrorKind::Unreachable, "The forward could not be set up.")
    } else {
        Error::other("The forward ended right away.")
    };
    Err(entry.fail(None, explain_or(&stderr.text().await, silent)))
}

impl Tunnel {
    async fn close(mut self) {
        let _ = self.child.kill().await;
    }
}

/// What a port reveals about the actuator.
enum Probe {
    /// The actuator answers, with the loggers or without exposing `/loggers`.
    Answer(Actuator),
    /// The actuator asks for a login.
    Locked,
    Nothing,
    /// The forward could not be set up, for example without the right to `pods/portforward`.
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
            // Port closed, not HTTP or something else. On to the next candidate.
            _ => {}
        }
    }
    tunnel.close().await;
    outcome
}

/// Finds the actuator in `pod`, a pod of the workload, and returns it with the list of loggers. All
/// ports are tried at once, each through its own forward.
async fn find(oc: &Oc, w: &WorkloadRef, pod: &Value) -> Result<Actuator, Error> {
    let target = w.pod(pod, None)?;
    let candidates = candidates(pod);
    let probes = join_all(candidates.iter().map(|c| probe(oc, &target, c))).await;
    judge(probes, &candidates)
}

/// What the probes of the `candidates` (in the same order) add up to. An actuator with loggers wins
/// over one without the exposure. Otherwise the likeliest port counts.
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
    // If not a single forward could be set up, that is the cause and not the service.
    if let (false, false, Some(e)) = (locked, reached, failure) {
        return Err(e);
    }
    let message = if locked {
        "The actuator asks for a login, so ocdeck can't get to /loggers.".to_string()
    } else {
        let tried = candidates.iter().map(|c| c.port.to_string()).collect::<Vec<_>>().join(", ");
        format!("No Spring Boot Actuator found (ports {tried}).")
    };
    Err(Error::other(message))
}

/// Sets a logger's level in one pod. `level: None` resets it.
async fn set_level_in(oc: &Oc, pod: &PodContainer, endpoint: &Endpoint, logger: &str, level: Option<&str>) -> Result<(), Error> {
    let tunnel = open_tunnel(oc, pod, endpoint.port).await?;
    let body = json!({ "configuredLevel": level }).to_string();
    let result =
        http::request(tunnel.local, "POST", &format!("{}/loggers/{logger}", endpoint.base), &[], Some(&body), Some(HTTP_TIMEOUT)).await;
    tunnel.close().await;
    match result? {
        (200 | 204, _) => Ok(()),
        (status, _) => Err(Error::other(format!("The actuator answered with {status}."))),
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
        assert_eq!(ports, [8081, 8080, 9090], "without the debug agent, UDP and duplicate ports");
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

        // If no forward could be set up, that is the error. Otherwise the actuator is missing.
        let failed = |why: &str| Probe::Failed(Error::other(why));
        let two = ports(&[8080, 9090]);
        assert_eq!(judge(vec![failed("first"), failed("second")], &two).err().unwrap().message, "first");
        let missing = judge(vec![failed("first"), Probe::Nothing], &two).err().unwrap();
        assert_eq!(missing.message, "No Spring Boot Actuator found (ports 8080, 9090).");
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
        assert!(
            exposure_var(&container(json!([{"name": EXPOSURE_VAR, "valueFrom": {"configMapKeyRef": {"name": "m", "key": "k"}}}]))).is_err()
        );

        let pod = |value: &str| json!({"spec": {"containers": [{"name": "app", "env": [{"name": EXPOSURE_VAR, "value": value}]}]}});
        assert!(pod_exposes(&pod("health,loggers")) && pod_exposes(&pod("*")));
        assert!(!pod_exposes(&pod("health,info")) && !pod_exposes(&json!({"spec": {"containers": [{"name": "app"}]}})));

        // The annotation without the variable (after `oc rollout undo`, for example) doesn't count as an exposure.
        let workload = |env: Value| {
            json!({"metadata": {"annotations": {Before::KEY: ""}}, "spec": {"template": {"spec": {"containers": [
            {"name": "proxy", "ports": [{"containerPort": 15000}]},
            {"name": "app", "ports": [{"containerPort": 8080}], "env": env}]}}}})
        };
        let on = workload(json!([{"name": EXPOSURE_VAR, "value": "health,loggers"}]));
        assert!(exposed(&on) && !exposed(&workload(json!([]))));
        // The variable goes to the container with the actuator's port.
        assert_eq!(str_at(container_for(&on, 8080).unwrap(), "/name"), Some("app"));
        assert_eq!(str_at(container_for(&on, 9999).unwrap(), "/name"), Some("proxy"));
    }

    /// Variable and annotation go in with one patch and out with one. Nothing can be left half written
    /// in between.
    #[test]
    fn exposing_and_concealing_are_one_patch_each() {
        let containers = |c: Value| json!({"spec": {"template": {"spec": {"containers": [c]}}}});
        let app = json!({"name": "app", "env": [{"name": EXPOSURE_VAR, "value": "health"}]});
        let mut expose =
            containers(json!({"name": "app", "env": [{"name": EXPOSURE_VAR, "value": "health,info,loggers", "valueFrom": null}]}));
        expose["metadata"] = json!({"annotations": {Before::KEY: "health"}});
        assert_eq!(expose_patch(&app, &["health".into(), "info".into()]).unwrap(), expose);
        let unset = expose_patch(&json!({"name": "app"}), &[]).unwrap();
        assert_eq!(unset["metadata"]["annotations"][Before::KEY], "");
        let from_map = json!({"name": "app", "env": [{"name": EXPOSURE_VAR, "valueFrom": {"configMapKeyRef": {"name": "m", "key": "k"}}}]});
        assert!(expose_patch(&from_map, &[]).is_err());

        // Back. The exposing container gets the previous value, or loses the variable if there was none,
        // and the annotation goes.
        let exposing = |before: &str| {
            json!({"metadata": {"annotations": {Before::KEY: before}}, "spec": {"template": {"spec": {"containers": [
            {"name": "proxy"}, {"name": "app", "env": [{"name": EXPOSURE_VAR, "value": "health,loggers"}]}]}}}})
        };
        let mut back = containers(json!({"name": "app", "env": [{"name": EXPOSURE_VAR, "value": "health", "valueFrom": null}]}));
        back["metadata"] = json!({"annotations": {Before::KEY: null}});
        assert_eq!(conceal_patch(&exposing("health")), Some(back));
        let unset = conceal_patch(&exposing("")).unwrap();
        assert_eq!(unset["spec"]["template"]["spec"]["containers"][0]["env"], json!([{"name": EXPOSURE_VAR, "$patch": "delete"}]));
        // If no container exposes anymore, only the annotation goes. Without the annotation there is nothing to do.
        let undone =
            json!({"metadata": {"annotations": {Before::KEY: ""}}, "spec": {"template": {"spec": {"containers": [{"name": "app"}]}}}});
        assert_eq!(conceal_patch(&undone), Some(json!({"metadata": {"annotations": {Before::KEY: null}}})));
        assert_eq!(conceal_patch(&containers(json!({"name": "app"}))), None);
    }

    #[test]
    fn the_view_names_its_state_as_the_interface_expects() {
        let ready = View::Ready { exposed: false, pods: 2, levels: vec!["INFO".into()], loggers: Vec::new() };
        assert_eq!(
            serde_json::to_value(ready).unwrap(),
            json!({"state": "ready", "exposed": false, "pods": 2, "levels": ["INFO"], "loggers": []})
        );
        assert_eq!(serde_json::to_value(View::Starting { exposed: true }).unwrap(), json!({"state": "starting", "exposed": true}));
        let hidden = View::Hidden { exposed: false, outside: vec!["Route shop".into()] };
        assert_eq!(serde_json::to_value(hidden).unwrap(), json!({"state": "hidden", "exposed": false, "outside": ["Route shop"]}));
        let error = View::Error { exposed: true, message: "broken".into() };
        assert_eq!(serde_json::to_value(error).unwrap(), json!({"state": "error", "exposed": true, "message": "broken"}));
    }

    #[test]
    fn names_and_levels_are_checked() {
        assert!(valid_logger("ROOT") && valid_logger("com.example.Foo$Bar") && valid_logger("web"));
        assert!(!valid_logger("") && !valid_logger("a/b") && !valid_logger("a b") && !valid_logger("x?y=1"));
        assert!(valid_level("DEBUG") && valid_level("FATAL") && !valid_level("debug") && !valid_level("VERBOSE"));
        assert_eq!(forwarded_port("Forwarding from 127.0.0.1:41234 -> 8080"), Some(41234));
        assert_eq!(forwarded_port("Forwarding from [::1]:41234 -> 8080"), None);
    }

    /// A workload with exposed loggers. If `redirect` is given, it is there as a redirect too.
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

    /// An `oc` with `workload`, one ready pod and `me` as the logged-in user, along with what it ran.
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

    /// The commands in the history, also those that `oc.start` never started (`port-forward`).
    fn commands(oc: &Oc) -> Vec<String> {
        oc.history().into_iter().map(|r| r.command).collect()
    }

    fn ran(oc: &Oc, word: &str) -> bool {
        commands(oc).iter().any(|c| c.split(' ').any(|w| w == word))
    }

    #[tokio::test]
    async fn the_loggers_of_someone_elses_redirect_stay_as_they_are() {
        let bens = r#"{"container":"app","user":"ben","since":1}"#;
        for redirect in [bens, "{broken"] {
            let (oc, _) = cluster(exposed_workload(Some(redirect)), "anna");
            let e = expose(&oc, &orders()).await.unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid, "{}", e.message);
            let e = conceal(&oc, &orders()).await.unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid, "{}", e.message);
            let e = set_level(&oc, &Endpoints::default(), &orders(), "ROOT", Some("DEBUG")).await.err().expect("refused");
            assert_eq!(e.kind, ErrorKind::Invalid, "{}", e.message);
            if redirect == bens {
                assert!(e.message.contains("Only ben may"), "{}", e.message);
            } else {
                assert!(e.message.contains("can't be changed at the moment"), "{}", e.message);
                assert!(!ran(&oc, "whoami"), "without a readable user there is nobody to compare with");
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
        assert!(patch["metadata"]["annotations"].get(rework::REDIRECT).is_none(), "the redirect stays: {patch}");
    }

    #[tokio::test]
    async fn concealing_without_a_redirect_does_not_ask_who_is_logged_in() {
        let (oc, _) = cluster(exposed_workload(None), "anna");
        conceal(&oc, &orders()).await.unwrap();
        assert!(!ran(&oc, "whoami"), "{:?}", commands(&oc));
        assert!(ran(&oc, "patch"));
    }

    /// Exposure and redirect remember their state in separate annotations and fields. The loggers'
    /// patches touch nothing of the redirect.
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
            assert_eq!(spec.as_object().unwrap().keys().collect::<Vec<_>>(), ["template"], "no pod count: {patch}");
            assert_eq!(spec["template"]["spec"].as_object().unwrap().keys().collect::<Vec<_>>(), ["containers"], "no volume: {patch}");
            let c = &spec["template"]["spec"]["containers"][0];
            let mut keys: Vec<&String> = c.as_object().unwrap().keys().collect();
            keys.sort();
            assert_eq!(keys, ["env", "name"], "no command, no probe: {patch}");
            let names: Vec<&str> = list(c, "/env").filter_map(|e| str_at(e, "/name")).collect();
            assert_eq!(names, [EXPOSURE_VAR]);
        }
    }
}

#[cfg(test)]
mod proptests {
    use proptest::prelude::*;

    use super::*;
    use crate::strategies::text;

    proptest! {
        /// The logger name becomes one segment of the URL path `/loggers/NAME`. An accepted name
        /// can't leave that segment or start a query.
        #[test]
        fn accepted_loggers_stay_one_path_segment(s in text()) {
            if valid_logger(&s) {
                prop_assert!(!s.is_empty(), "{s:?}");
                prop_assert!(!s.contains(|c: char| "/?#%\\".contains(c) || c.is_whitespace() || c.is_control() || !c.is_ascii()), "{s:?}");
            }
        }

        /// Java class and package names are accepted, also with `$` for nested classes.
        #[test]
        fn java_names_are_accepted(name in "[A-Za-z_$][A-Za-z0-9_$]{0,12}(\\.[A-Za-z_$][A-Za-z0-9_$]{0,12}){0,5}") {
            prop_assert!(valid_logger(&name), "{name}");
        }

        /// The variable from before the exposure reads back the same from its annotation.
        #[test]
        fn the_remembered_variable_reads_back_the_same(value in proptest::option::of(".+")) {
            let before = Before(value);
            prop_assert_eq!(Before::decode(&before.encode()), Some(before));
        }
    }
}
