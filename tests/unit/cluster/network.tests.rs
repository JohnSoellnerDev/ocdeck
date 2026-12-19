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
