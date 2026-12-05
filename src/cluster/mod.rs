//! Was die Oberfläche aus dem Cluster zeigt, aufs Nötige reduziert: Kontexte, Namespaces und
//! Workloads hier, Pods, Netz und Konfiguration in den Untermodulen. Gelesen wird über `kube`.

mod config;
mod diagnose;
mod network;
mod pods;

use serde::Serialize;
use serde_json::Value;

use crate::{
    kube::{self, items, list, str_at, text, u64_at},
    oc::Oc,
    Error, ErrorKind,
};
use diagnose::Diagnosis;

pub use config::{configmaps, secret, secrets};
pub use network::{outside, routes, services};
pub use pods::{pod_report, pods, Severity};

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
pub struct NamespaceInfo {
    pub name: String,
    pub display_name: Option<String>,
    pub phase: String,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct WorkloadInfo {
    /// "deploy", "sts" oder "dc".
    pub kind: &'static str,
    pub name: String,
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

/// Funktioniert für Projekte (OpenShift) und für Namespaces, beide haben dieselbe Form.
fn parse_namespaces(v: &Value) -> Vec<NamespaceInfo> {
    let mut out: Vec<NamespaceInfo> = items(v)
        .filter_map(|i| {
            Some(NamespaceInfo {
                name: text(i, "/metadata/name")?,
                display_name: kube::annotation(i, "openshift.io/display-name").filter(|s| !s.is_empty()).map(str::to_string),
                phase: text(i, "/status/phase").unwrap_or_else(|| "Active".into()),
            })
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

fn parse_workloads(v: &Value, kind: &'static str) -> Vec<WorkloadInfo> {
    let mut out: Vec<WorkloadInfo> = items(v)
        .filter_map(|w| {
            Some(WorkloadInfo {
                kind,
                name: text(w, "/metadata/name")?,
                replicas: u64_at(w, "/spec/replicas").unwrap_or(1),
                ready: u64_at(w, "/status/readyReplicas").unwrap_or(0),
                images: list(w, "/spec/template/spec/containers").filter_map(|c| text(c, "/image")).collect(),
                debug: list(w, "/spec/template/spec/containers").any(crate::debug::has_agent),
                loggers_exposed: crate::actuator::exposed(w),
                local: crate::takeover::mark(w),
                problem: diagnose::workload(w),
            })
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

pub async fn contexts(oc: &Oc) -> Result<Vec<ContextInfo>, Error> {
    Ok(parse_contexts(&kube::parse(&oc.run(None, &["config", "view", "-o", "json"]).await?)?))
}

/// Name des angemeldeten Nutzers; dient zugleich als Prüfung, ob die Anmeldung noch gilt.
pub async fn whoami(oc: &Oc, context: &str) -> Result<String, Error> {
    let out = oc.run(Some(context), &["auth", "whoami", "-o", "jsonpath={.status.userInfo.username}"]).await?;
    Ok(out.trim().to_string())
}

/// Liefert die Projekte (OpenShift) oder ersatzweise die Namespaces.
/// `openshift` ist der bekannte Stand aus einem früheren Aufruf; die Rückgabe enthält den neuen.
pub async fn namespaces(
    oc: &Oc,
    context: &str,
    openshift: Option<bool>,
) -> Result<(Vec<NamespaceInfo>, bool), Error> {
    if openshift != Some(false) {
        match oc.run(Some(context), &["get", "projects.project.openshift.io", "-o", "json"]).await {
            Ok(json) => return Ok((parse_namespaces(&kube::parse(&json)?), true)),
            Err(e) if e.kind == ErrorKind::UnknownResource => {}
            Err(e) => return Err(e),
        }
    }
    let json = oc.run(Some(context), &["get", "namespaces", "-o", "json"]).await?;
    Ok((parse_namespaces(&kube::parse(&json)?), false))
}

/// Deployments und StatefulSets, auf OpenShift zusätzlich DeploymentConfigs.
/// Fehlt für eine der Arten das Recht, bleibt sie einfach weg.
pub async fn workloads(oc: &Oc, context: &str, namespace: &str, openshift: bool) -> Result<Vec<WorkloadInfo>, Error> {
    let mut out = parse_workloads(&kube::get_json(oc, context, namespace, &["deployments.apps"]).await?, "deploy");
    if let Ok(v) = kube::get_json(oc, context, namespace, &["statefulsets.apps"]).await {
        out.extend(parse_workloads(&v, "sts"));
    }
    if openshift {
        if let Ok(v) = kube::get_json(oc, context, namespace, &["deploymentconfigs.apps.openshift.io"]).await {
            out.extend(parse_workloads(&v, "dc"));
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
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
    fn projects_and_namespaces_share_one_parser() {
        let projects = json!({"items": [
            {"kind": "Project", "metadata": {"name": "payments-test",
                "annotations": {"openshift.io/display-name": "Payments Test"}}, "status": {"phase": "Active"}},
            {"kind": "Project", "metadata": {"name": "orders-dev", "annotations": {"openshift.io/display-name": ""}},
                "status": {"phase": "Terminating"}}
        ]});
        let ns = parse_namespaces(&projects);
        assert_eq!(ns[0].name, "orders-dev");
        assert_eq!(ns[0].display_name, None);
        assert_eq!(ns[0].phase, "Terminating");
        assert_eq!(ns[1].display_name.as_deref(), Some("Payments Test"));
    }

    #[test]
    fn workloads_report_replicas_and_images() {
        let json = json!({"items": [{"metadata": {"name": "payment-api"}, "spec": {"replicas": 2,
            "template": {"spec": {"containers": [{"image": "registry.example/payment-api:1.42.0"}]}}},
            "status": {"readyReplicas": 1}}]});
        let w = parse_workloads(&json, "deploy").remove(0);
        assert_eq!((w.kind, w.replicas, w.ready), ("deploy", 2, 1));
        assert_eq!(w.images, vec!["registry.example/payment-api:1.42.0"]);
    }
}
