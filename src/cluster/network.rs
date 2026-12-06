//! Services und Routes eines Namespace, wie die Oberfläche sie zeigt.

use serde::Serialize;
use serde_json::Value;

use super::OpenShift;
use crate::{
    kube::{self, items, list, port_at, str_at, text},
    oc::Oc,
    Error,
};

#[derive(Debug, PartialEq, Serialize)]
pub struct ServicePort {
    pub name: Option<String>,
    pub port: u16,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct ServiceInfo {
    pub name: String,
    pub ports: Vec<ServicePort>,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct RouteInfo {
    pub name: String,
    pub url: String,
    pub service: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct Network {
    pub services: Vec<ServiceInfo>,
    pub routes: Vec<RouteInfo>,
}

fn parse_services(v: &Value) -> Vec<ServiceInfo> {
    let mut out: Vec<ServiceInfo> = items(v)
        .filter_map(|s| {
            Some(ServiceInfo {
                name: text(s, "/metadata/name")?,
                ports: list(s, "/spec/ports")
                    .filter_map(|p| Some(ServicePort { name: text(p, "/name").filter(|n| !n.is_empty()), port: port_at(p, "/port")? }))
                    .collect(),
            })
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

fn parse_routes(v: &Value) -> Vec<RouteInfo> {
    let mut out: Vec<RouteInfo> = items(v)
        .filter_map(|r| {
            let host = str_at(r, "/spec/host").filter(|h| !h.is_empty())?;
            let scheme = if r.pointer("/spec/tls").is_some_and(|t| !t.is_null()) { "https" } else { "http" };
            let path = str_at(r, "/spec/path").unwrap_or_default();
            Some(RouteInfo {
                name: text(r, "/metadata/name")?,
                url: format!("{scheme}://{host}{path}"),
                service: text(r, "/spec/to/name"),
            })
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// Services und, auf OpenShift, Routes; beides wird zugleich gelesen.
pub async fn network(oc: &Oc, openshift: &OpenShift, context: &str, namespace: &str) -> Result<Network, Error> {
    // Routes gibt es nur auf OpenShift. Lassen sie sich nicht lesen (etwa ohne Recht dazu), bleibt die
    // Liste leer: Die Services sollen trotzdem kommen.
    let routes = async {
        if !openshift.is(context) {
            return Vec::new();
        }
        kube::get_json(oc, context, namespace, &["routes.route.openshift.io"]).await.map(|v| parse_routes(&v)).unwrap_or_default()
    };
    let (services, routes) = tokio::join!(kube::get_json(oc, context, namespace, &["services"]), routes);
    Ok(Network { services: parse_services(&services?), routes })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn services_list_their_ports() {
        let svc = json!({"items": [{"metadata": {"name": "postgres"}, "spec": {"type": "ClusterIP", "ports": [
            {"name": "pg", "port": 5432, "targetPort": "postgres", "protocol": "TCP"},
            {"name": "", "port": 9187, "targetPort": 9187}]}}]});
        let s = parse_services(&svc).remove(0);
        assert_eq!(s.ports, [ServicePort { name: Some("pg".into()), port: 5432 }, ServicePort { name: None, port: 9187 }]);
    }

    #[test]
    fn routes_become_clickable_urls() {
        let routes = json!({"items": [
            {"metadata": {"name": "payment-api"}, "spec": {"host": "payment-api-payments-dev.apps.dev.example.internal",
                "path": "/api", "tls": {"termination": "edge"}, "to": {"name": "payment-api"}}},
            {"metadata": {"name": "plain"}, "spec": {"host": "plain.apps.dev.example.internal", "to": {"name": "plain"}}}
        ]});
        let r = parse_routes(&routes);
        assert_eq!(r[0].url, "https://payment-api-payments-dev.apps.dev.example.internal/api");
        assert_eq!(r[1].url, "http://plain.apps.dev.example.internal");
    }
}
