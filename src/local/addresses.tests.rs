use std::collections::{BTreeMap, HashMap};

use serde_json::json;

use super::*;
use crate::local::{
    plan,
    tests::{at_l, b64, fixture, run, value, var, with_env},
    Origin, Plan,
};

fn link<'a>(p: &'a Plan, service: &str) -> &'a Link {
    p.links.keys().find(|l| l.service == service).unwrap()
}

/// The variables whose addresses go through a forward to `service`.
fn users<'a>(p: &'a Plan, service: &str) -> BTreeSet<&'a str> {
    p.links.iter().filter(|(l, _)| l.service == service).flat_map(|(_, vars)| vars.iter().map(String::as_str)).collect()
}

#[test]
fn addresses_of_services_point_to_local_forwards() {
    let p = run(&fixture(), &BTreeMap::new());
    let shipping = link(&p, "shipping-api");
    assert_eq!(shipping.port, 80);
    assert_eq!(value(&p, "SHIPPING_URL"), format!("http://localhost:{}/api", shipping.local_port));
    // The file that names it too is not a variable.
    assert_eq!(users(&p, "shipping-api"), BTreeSet::from(["SHIPPING_URL"]));
    let ledger = link(&p, "ledger");
    assert_eq!((ledger.namespace.as_str(), ledger.port), ("payments", 8080));
    assert_eq!(value(&p, "LEDGER_URL"), format!("http://localhost:{}/v1", ledger.local_port));
    assert!(var(&p, "LEDGER_URL").unwrap().changed);
    // A name without an address around it is not an address. Neither is a foreign domain.
    assert_eq!(value(&p, "APP_NAME"), "shipping-api");
    assert_eq!(value(&p, "DOCS"), "https://shipping-api.example.com/docs");
    // Host and port in separate variables.
    let redis = link(&p, "redis");
    assert_eq!(value(&p, "REDIS_HOST"), "localhost");
    assert_eq!(value(&p, "REDIS_PORT"), redis.local_port.to_string());
    assert_eq!(users(&p, "redis"), BTreeSet::from(["REDIS_HOST", "REDIS_PORT"]));
    // ocdeck asks for a service in another namespace that it doesn't know yet.
    assert!(p.missing.services.contains(&("other".to_string(), "nowhere".to_string())));
    assert_eq!(value(&p, "UNKNOWN_URL"), "http://nowhere.other.svc:9000");
    // The same in files.
    let yml = p.files.iter().find(|f| f.pod_path == "/config/application.yml").unwrap();
    assert!(String::from_utf8_lossy(&yml.content).contains(&format!("url: http://localhost:{}", shipping.local_port)));
}

fn kafka_inputs(env: Value) -> (Value, HashMap<(String, String), Value>, HashMap<(String, String), Vec<Value>>) {
    let services = HashMap::from([
        (
            ("shop".to_string(), "kafka-bootstrap".to_string()),
            json!({"spec": {"selector": {"app": "kafka"}, "ports": [{"name": "tls", "port": 9093, "targetPort": "tls"}]}}),
        ),
        (("shop".to_string(), "kafka-ui".to_string()), json!({"spec": {"ports": [{"port": 8080}]}})),
        (("shop".to_string(), "postgres".to_string()), json!({"spec": {"ports": [{"port": 5432}]}})),
    ]);
    let broker = |i: u32| {
        json!({
            "metadata": {"name": format!("kafka-{i}")},
            "spec": {"hostname": format!("kafka-{i}"), "subdomain": "kafka-brokers", "containers": [{"name": "kafka", "ports": [{"name": "tls", "containerPort": 9443}]}]}
        })
    };
    let pods = HashMap::from([(("shop".to_string(), "kafka-bootstrap".to_string()), vec![broker(0), broker(1)])]);
    (with_env(env), services, pods)
}

fn kafka_plan(workload: &Value, services: &HashMap<(String, String), Value>, pods: &HashMap<(String, String), Vec<Value>>) -> Plan {
    let empty = HashMap::new();
    let inputs = Inputs {
        namespace: "shop",
        workload,
        container: &workload["spec"]["template"]["spec"]["containers"][0],
        configmaps: &empty,
        secrets: &empty,
        services,
        pods,
    };
    let mut next = 15000;
    plan(&inputs, &at_l(), &BTreeMap::new(), &mut |_: &str, _: &str, _: u16| {
        next += 1;
        next
    })
}

#[test]
fn kafka_keeps_its_names_and_reaches_the_brokers() {
    let (workload, services, pods) = kafka_inputs(json!([
        {"name": "SPRING_KAFKA_BOOTSTRAP_SERVERS", "value": "kafka-bootstrap.shop.svc:9093"},
        {"name": "JAVA_TOOL_OPTIONS", "value": "-Dkafka.enabled=1 -Ddb.address=postgres:5432"},
        {"name": "UI_URL", "value": "http://kafka-ui:8080/"},
        {"name": "OTHER_BROKERS", "value": "SSL://kafka-bootstrap:9093"},
        {"name": "KAFKA_DIRECT", "value": "kafka-0.kafka-brokers.shop.svc:9443"}
    ]));
    let p = kafka_plan(&workload, &services, &pods);
    // The name stays, also with a Kafka scheme. A URL and another address next to it go to localhost.
    let bootstrap = var(&p, "SPRING_KAFKA_BOOTSTRAP_SERVERS").unwrap();
    assert_eq!(bootstrap.value, "kafka-bootstrap.shop.svc:9093");
    assert!(!bootstrap.changed);
    assert_eq!(value(&p, "OTHER_BROKERS"), "SSL://kafka-bootstrap:9093");
    assert_eq!(value(&p, "KAFKA_DIRECT"), "kafka-0.kafka-brokers.shop.svc:9443");
    assert!(value(&p, "UI_URL").starts_with("http://localhost:"), "{}", value(&p, "UI_URL"));
    let jto = var(&p, "JAVA_TOOL_OPTIONS").unwrap();
    assert!(jto.value.contains("-Ddb.address=localhost:"), "{}", jto.value);
    // The agent is added. The value in the pod is kept next to it.
    assert!(jto.value.ends_with(" -javaagent:/l/ocdeck-hosts.jar=/l/hosts.txt"), "{}", jto.value);
    assert_eq!(jto.pod_value.as_deref(), Some("-Dkafka.enabled=1 -Ddb.address=postgres:5432"));

    let hosts: Vec<(&str, u16, String)> = p.hosts.iter().map(|r| (r.host.as_str(), r.port, r.link.target())).collect();
    for want in [
        ("kafka-bootstrap.shop.svc", 9093, "service/kafka-bootstrap".to_string()),
        ("kafka-bootstrap", 9093, "service/kafka-bootstrap".to_string()),
        ("kafka-0.kafka-brokers", 9443, "pod/kafka-0".to_string()),
        ("kafka-1.kafka-brokers.shop.svc", 9443, "pod/kafka-1".to_string()),
        ("kafka-1.kafka-brokers.shop.svc.cluster.local", 9443, "pod/kafka-1".to_string()),
    ] {
        assert!(hosts.contains(&want), "{want:?} is missing from {hosts:?}");
    }
    assert!(p.links.keys().any(|l| l.pod.as_deref() == Some("kafka-0") && l.port == 9443 && l.service == "kafka-brokers"));
    assert!(p.missing.pods.is_empty());
    // The variables that name the host and port of a forward's route use that forward. This holds
    // for the forward to the service and for the one to a broker.
    assert_eq!(users(&p, "kafka-bootstrap"), BTreeSet::from(["OTHER_BROKERS", "SPRING_KAFKA_BOOTSTRAP_SERVERS"]));
    let broker = |pod: &str| {
        p.links.iter().find(|(l, _)| l.pod.as_deref() == Some(pod)).map(|(_, vars)| vars.iter().map(String::as_str).collect::<Vec<_>>())
    };
    assert_eq!(broker("kafka-0"), Some(vec!["KAFKA_DIRECT"]));
    assert_eq!(broker("kafka-1"), Some(vec![]));
    assert_eq!(users(&p, "postgres"), BTreeSet::from(["JAVA_TOOL_OPTIONS"]));
}

#[test]
fn kafka_asks_for_the_pods_behind_the_service() {
    let (workload, services, _) = kafka_inputs(json!([{"name": "KAFKA_BROKERS", "value": "kafka-bootstrap:9093"}]));
    let p = kafka_plan(&workload, &services, &HashMap::new());
    assert!(p.missing.pods.contains(&("shop".to_string(), "kafka-bootstrap".to_string())));
    assert_eq!(p.hosts.len(), 1);
    // The pod had no JAVA_TOOL_OPTIONS, so it is new.
    let jto = var(&p, "JAVA_TOOL_OPTIONS").unwrap();
    assert!(jto.changed && jto.pod_value.is_none(), "{jto:?}");
}

#[test]
fn a_host_without_its_port_names_the_service_unless_a_secret_does() {
    let (workload, services, pods) = kafka_inputs(json!([
        {"name": "DB_HOST", "value": "postgres"},
        {"name": "STORE_HOST", "valueFrom": {"secretKeyRef": {"name": "store", "key": "host"}}}
    ]));
    let secrets = HashMap::from([("store".to_string(), json!({"data": {"host": b64("postgres")}}))]);
    let container = &workload["spec"]["template"]["spec"]["containers"][0];
    let inputs = Inputs {
        namespace: "shop",
        workload: &workload,
        container,
        configmaps: &HashMap::new(),
        secrets: &secrets,
        services: &services,
        pods: &pods,
    };
    let p = plan(&inputs, &at_l(), &BTreeMap::new(), &mut |_: &str, _: &str, _: u16| 1);
    let note = |name: &str| p.notes.iter().find(|n| n.about == name).map(|n| n.text.as_str());
    assert_eq!(note("DB_HOST"), Some("points to the service postgres, but its port is unclear, so it is not rewritten"));
    assert_eq!(note("STORE_HOST"), Some("points to a service, but its port is unclear, so it is not rewritten"));
}

#[test]
fn a_port_with_a_leading_zero_is_replaced_whole() {
    let (workload, services, pods) = kafka_inputs(json!([{"name": "DB_URL", "value": "jdbc:postgresql://postgres:05432/app"}]));
    let p = kafka_plan(&workload, &services, &pods);
    assert_eq!(value(&p, "DB_URL"), format!("jdbc:postgresql://localhost:{}/app", link(&p, "postgres").local_port));
}

#[test]
fn the_agent_joins_java_tool_options_from_the_pod() {
    let (workload, services, pods) = kafka_inputs(json!([
        {"name": "JAVA_TOOL_OPTIONS", "value": "-Xmx1g"},
        {"name": "KAFKA_BROKERS", "value": "kafka-bootstrap:9093"}
    ]));
    let p = kafka_plan(&workload, &services, &pods);
    // Without -D options it drops out at first. With the agent it stays the one from the pod.
    let jto = var(&p, "JAVA_TOOL_OPTIONS").unwrap();
    assert_eq!((jto.origin.clone(), jto.pod_value.as_deref()), (Origin::Workload, Some("-Xmx1g")));
    assert!(jto.value.starts_with("-javaagent:"), "{}", jto.value);
}

#[test]
fn without_kafka_there_is_no_agent() {
    let (workload, services, pods) = kafka_inputs(json!([{"name": "DB", "value": "postgres:5432"}]));
    let p = kafka_plan(&workload, &services, &pods);
    assert!(p.hosts.is_empty());
    assert!(var(&p, "JAVA_TOOL_OPTIONS").is_none());
}
