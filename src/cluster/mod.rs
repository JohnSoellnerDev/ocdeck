//! Was die Oberfläche im Cluster liest, aufs Nötige reduziert, und was sie dort ändert: Anmeldung,
//! Kontexte, Namespaces und Workloads (neu starten, skalieren) hier, Pods (auch löschen), Netz und
//! Konfiguration in den Untermodulen. Gelesen wird über `kube`.

mod config;
mod diagnose;
mod network;
mod pods;

use std::{collections::HashMap, sync::Mutex, time::Duration};

use serde::Serialize;
use serde_json::Value;

use crate::{
    kube::{self, items, list, str_at, text, u64_at, WorkloadKind, WorkloadRef},
    oc::Oc,
    Error, ErrorKind,
};
use diagnose::Diagnosis;

pub use config::{configmaps, secret, secrets, SecretValue};
pub use network::{network, Network};
pub use pods::{delete_pod, pod_report, pods, PodReport, Severity};

/// So lange darf die Anmeldung im Browser dauern.
const LOGIN_WAIT: Duration = Duration::from_secs(180);

#[derive(Debug, PartialEq, Serialize)]
pub struct ContextInfo {
    pub name: String,
    pub cluster: String,
    pub server: String,
    pub user: String,
    pub namespace: Option<String>,
    pub current: bool,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct WorkloadInfo {
    pub kind: WorkloadKind,
    pub name: String,
    /// So nennen Anfragen den Workload (siehe `WorkloadRef`), etwa `deployment/orders-api`.
    pub target: String,
    pub replicas: u64,
    pub ready: u64,
    pub images: Vec<String>,
    /// Steht der Debug-Agent von ocdeck im Pod-Template? Die laufenden Pods können noch die alten sein.
    pub debug: bool,
    /// Hat ocdeck `/actuator/loggers` freigegeben?
    pub loggers_exposed: bool,
    /// Läuft der Dienst gerade auf dem Rechner eines Entwicklers (umgeleitet von ocdeck)?
    pub local: Option<crate::takeover::Mark>,
    /// Warum keine neuen Pods entstehen, etwa wegen der Quota.
    pub problem: Option<Diagnosis>,
}

fn parse_contexts(v: &Value) -> Vec<ContextInfo> {
    let current = str_at(v, "/current-context").unwrap_or_default();
    let mut out: Vec<ContextInfo> = list(v, "/contexts")
        .filter_map(|c| {
            let name = text(c, "/name")?;
            let cluster = text(c, "/context/cluster").unwrap_or_default();
            let server = kube::named(v, "/clusters", &cluster).and_then(|k| text(k, "/cluster/server")).unwrap_or_default();
            Some(ContextInfo {
                current: name == current,
                user: text(c, "/context/user").unwrap_or_default(),
                namespace: text(c, "/context/namespace"),
                name,
                cluster,
                server,
            })
        })
        .collect();
    out.sort_by(|a, b| b.current.cmp(&a.current).then_with(|| a.name.cmp(&b.name)));
    out
}

/// Die Namen, sortiert. Funktioniert für Projekte (OpenShift) und für Namespaces, beide haben dieselbe Form.
fn parse_namespaces(v: &Value) -> Vec<String> {
    let mut out: Vec<String> = items(v).filter_map(|i| text(i, "/metadata/name")).collect();
    out.sort();
    out
}

fn parse_workloads(v: &Value, kind: WorkloadKind) -> Vec<WorkloadInfo> {
    items(v)
        .filter_map(|w| {
            let name = text(w, "/metadata/name")?;
            Some(WorkloadInfo {
                kind,
                target: kind.target(&name),
                name,
                replicas: u64_at(w, "/spec/replicas").unwrap_or(1),
                ready: u64_at(w, "/status/readyReplicas").unwrap_or(0),
                images: list(w, "/spec/template/spec/containers").filter_map(|c| text(c, "/image")).collect(),
                debug: list(w, "/spec/template/spec/containers").any(crate::debug::has_agent),
                loggers_exposed: crate::actuator::exposed(w),
                local: crate::takeover::mark(w),
                problem: diagnose::workload(w),
            })
        })
        .collect()
}

pub async fn contexts(oc: &Oc) -> Result<Vec<ContextInfo>, Error> {
    Ok(parse_contexts(&kube::parse(&oc.run(&Oc::args(None, &["config", "view", "-o", "json"])).await?)?))
}

/// Startet `oc login --web` am Server des Kontexts. oc öffnet selbst den Browser und wartet, bis die
/// Anmeldung fertig ist.
pub async fn login(oc: &Oc, context: &str) -> Result<(), Error> {
    let server = contexts(oc)
        .await?
        .into_iter()
        .find(|c| c.name == context)
        .map(|c| c.server)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| Error::invalid("Für diesen Cluster steht keine Adresse in der kubeconfig."))?;
    oc.run_within(LOGIN_WAIT, &Oc::args(None, &["login", "--web", &format!("--server={server}")])).await.map(|_| ())
}

/// Name des angemeldeten Nutzers; dient zugleich als Prüfung, ob die Anmeldung noch gilt.
pub async fn whoami(oc: &Oc, context: &str) -> Result<String, Error> {
    let out = oc.run(&Oc::args(Some(context), &["auth", "whoami", "-o", "jsonpath={.status.userInfo.username}"])).await?;
    Ok(out.trim().to_string())
}

/// Je Kontext, ob der Cluster OpenShift ist. Das zeigt sich erst beim Lesen der Namespaces.
#[derive(Default)]
pub struct OpenShift(Mutex<HashMap<String, bool>>);

impl OpenShift {
    fn is(&self, context: &str) -> bool {
        self.known(context) == Some(true)
    }

    fn known(&self, context: &str) -> Option<bool> {
        self.0.lock().unwrap().get(context).copied()
    }

    fn remember(&self, context: &str, openshift: bool) {
        self.0.lock().unwrap().insert(context.to_string(), openshift);
    }
}

/// Die Namen der Projekte (OpenShift) oder ersatzweise der Namespaces. Ob der Cluster OpenShift ist,
/// merkt sich `openshift`; ohne OpenShift fragt ocdeck danach nicht mehr nach Projekten.
pub async fn namespaces(oc: &Oc, openshift: &OpenShift, context: &str) -> Result<Vec<String>, Error> {
    let list = |kind: &'static str| async move {
        let json = oc.run(&Oc::args(Some(context), &["get", kind, "-o", "json"])).await?;
        Ok::<_, Error>(parse_namespaces(&kube::parse(&json)?))
    };
    if openshift.known(context) != Some(false) {
        match list("projects.project.openshift.io").await {
            Ok(projects) => {
                openshift.remember(context, true);
                return Ok(projects);
            }
            Err(e) if e.kind == ErrorKind::UnknownResource => {}
            Err(e) => return Err(e),
        }
    }
    let namespaces = list("namespaces").await?;
    openshift.remember(context, false);
    Ok(namespaces)
}

/// Deployments und StatefulSets, auf OpenShift zusätzlich DeploymentConfigs; alle Arten werden zugleich
/// gelesen. Lassen sich StatefulSets oder DeploymentConfigs nicht lesen (etwa ohne Recht dazu), bleiben
/// sie weg: Die Deployments sollen trotzdem kommen.
pub async fn workloads(oc: &Oc, openshift: &OpenShift, context: &str, namespace: &str) -> Result<Vec<WorkloadInfo>, Error> {
    let get = |kind: WorkloadKind| async move { kube::get_json(oc, context, namespace, &[kind.plural()]).await.map(|v| parse_workloads(&v, kind)) };
    let configs = async { if openshift.is(context) { get(WorkloadKind::DeploymentConfig).await.unwrap_or_default() } else { Vec::new() } };
    let (deployments, sets, configs) = tokio::join!(get(WorkloadKind::Deployment), get(WorkloadKind::StatefulSet), configs);
    let mut out = deployments?;
    out.extend(sets.unwrap_or_default());
    out.extend(configs);
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

/// Startet die Pods eines Workloads neu. DeploymentConfigs kennen kein `restart`; dort löst ein
/// neuer Rollout dasselbe aus.
pub async fn restart(oc: &Oc, w: &WorkloadRef) -> Result<(), Error> {
    let action = if w.kind() == WorkloadKind::DeploymentConfig { "latest" } else { "restart" };
    oc.run(&w.args(&["rollout", action], &[])).await.map(|_| ())
}

pub async fn scale(oc: &Oc, w: &WorkloadRef, replicas: u32) -> Result<(), Error> {
    oc.run(&w.args(&["scale"], &[&format!("--replicas={replicas}")])).await.map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn contexts_carry_server_and_mark_the_current_one() {
        let cfg = json!({
            "current-context": "payments-dev/api-dev:6443/me",
            "clusters": [{"name": "api-dev:6443", "cluster": {"server": "https://api.dev.example.internal:6443"}}],
            "contexts": [
                {"name": "old", "context": {"cluster": "gone", "user": "x"}},
                {"name": "payments-dev/api-dev:6443/me",
                 "context": {"cluster": "api-dev:6443", "user": "me/api-dev:6443", "namespace": "payments-dev"}}
            ]
        });
        let ctx = parse_contexts(&cfg);
        assert_eq!(ctx.len(), 2);
        assert!(ctx[0].current);
        assert_eq!(ctx[0].server, "https://api.dev.example.internal:6443");
        assert_eq!(ctx[0].namespace.as_deref(), Some("payments-dev"));
        assert_eq!(ctx[1].server, "");
    }

    #[test]
    fn an_empty_kubeconfig_has_no_contexts() {
        let cfg = json!({"clusters": null, "contexts": null, "current-context": ""});
        assert!(parse_contexts(&cfg).is_empty());
    }

    #[test]
    fn namespaces_come_as_sorted_names() {
        let projects = json!({"items": [{"kind": "Project", "metadata": {"name": "payments-test"}}, {"kind": "Project", "metadata": {"name": "orders-dev"}}]});
        assert_eq!(parse_namespaces(&projects), ["orders-dev", "payments-test"]);
    }

    #[test]
    fn workloads_report_replicas_and_images() {
        let json = json!({"items": [{"metadata": {"name": "payment-api"}, "spec": {"replicas": 2,
            "template": {"spec": {"containers": [{"image": "registry.example/payment-api:1.42.0"}]}}},
            "status": {"readyReplicas": 1}}]});
        let w = parse_workloads(&json, WorkloadKind::Deployment).remove(0);
        assert_eq!((w.kind, w.replicas, w.ready), (WorkloadKind::Deployment, 2, 1));
        assert_eq!(serde_json::to_value(&w).unwrap()["kind"], "deploy");
        assert_eq!(w.target, "deployment/payment-api");
        assert_eq!(w.images, vec!["registry.example/payment-api:1.42.0"]);
    }
}
