//! Addresses of other services. Locally they point to a forward. Only Kafka keeps its names.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde_json::Value;

use super::{paths::rewritable, Draft, HostRoute, Inputs, Link, Missing};
use crate::kube::{self, list, port_at, text};

/// Endings of variables that name a host. The port for it is in `<PREFIX>_PORT` (see
/// `host_port_pairs`).
const HOST_SUFFIXES: &[&str] = &["_HOST", "_HOSTNAME", "_SERVER", "_ADDR", "_ADDRESS"];
/// ocdeck could not open ports below this on the machine. So a Kafka address with such a port
/// gets a forward like any other address instead of a route.
const FIRST_UNPRIVILEGED_PORT: u16 = 1024;

/// A Kafka address in the configuration, with service, port and the name as written.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct KafkaUse {
    namespace: String,
    service: String,
    port: u16,
    host: String,
}

/// A service that a hostname points to.
struct ServiceName {
    namespace: String,
    name: String,
    /// The hostname is written with `.svc`, so it surely means a service, also in another
    /// namespace. Only then does ocdeck fetch a service it doesn't know yet.
    explicit: bool,
}

/// The forwards of the local run and what ocdeck knows about the services for them.
pub(super) struct Forwards<'a> {
    namespace: &'a str,
    services: &'a HashMap<(String, String), Value>,
    local_port: &'a mut dyn FnMut(&str, &str, u16) -> u16,
    /// For each forward, the variables whose addresses go through it.
    pub(super) links: BTreeMap<Link, BTreeSet<String>>,
    /// Kafka addresses. They stay as they are and get routes (see `route_kafka`).
    kafka: BTreeSet<KafkaUse>,
    /// Addresses that stay as they are, as (host, port), with the variables that name them. If a
    /// route lies on one, these variables use the route's forward.
    kept: BTreeMap<(String, u16), BTreeSet<String>>,
    /// Names from the cluster that the app keeps (Kafka), with their target. `route_kafka` creates them.
    pub(super) hosts: Vec<HostRoute>,
}

impl<'a> Forwards<'a> {
    pub(super) fn new(inputs: &'a Inputs<'a>, local_port: &'a mut dyn FnMut(&str, &str, u16) -> u16) -> Self {
        Forwards {
            namespace: inputs.namespace,
            services: inputs.services,
            local_port,
            links: BTreeMap::new(),
            kafka: BTreeSet::new(),
            kept: BTreeMap::new(),
            hosts: Vec::new(),
        }
    }

    /// The service's ports, if ocdeck knows the service.
    fn ports(&self, s: &ServiceName) -> Option<Vec<u16>> {
        let svc = self.services.get(&(s.namespace.clone(), s.name.clone()))?;
        Some(list(svc, "/spec/ports").filter_map(|p| port_at(p, "/port")).collect())
    }

    /// The service a hostname points to in the cluster. With `bare`, a name without a namespace counts too.
    fn resolve(&self, host: &str, bare: bool) -> Option<ServiceName> {
        let labels: Vec<&str> = host.split('.').collect();
        let (name, namespace, explicit) = match labels.as_slice() {
            [name] if bare => (*name, self.namespace, false),
            [name, ns] if *ns == self.namespace => (*name, *ns, false),
            [name, ns, "svc"] | [name, ns, "svc", "cluster", "local"] => (*name, *ns, true),
            _ => return None,
        };
        Some(ServiceName { namespace: namespace.to_string(), name: name.to_string(), explicit })
    }

    /// The forward to `service` or, with `pod`, to a single pod behind it, for the variables
    /// `vars`. It goes into the plan.
    fn forward<'v>(
        &mut self,
        namespace: &str,
        service: &str,
        port: u16,
        pod: Option<&str>,
        vars: impl IntoIterator<Item = &'v str>,
    ) -> Link {
        let local_port = (self.local_port)(namespace, &Link::target_of(service, pod), port);
        let link = Link { namespace: namespace.to_string(), service: service.to_string(), port, local_port, pod: pod.map(str::to_string) };
        self.links.entry(link.clone()).or_default().extend(vars.into_iter().map(str::to_string));
        link
    }

    /// Rewrites addresses of services to `localhost:<port of the forward>`. Kafka addresses
    /// stay as they are (see `route_kafka`). `var` is the variable with the text. Without it, the text is in a file.
    fn rewrite(&mut self, s: &str, var: Option<&str>, missing: &mut Missing) -> String {
        let mut out = String::with_capacity(s.len());
        let mut i = 0;
        while i < s.len() {
            let c = s[i..].chars().next().unwrap_or(' ');
            let starts = (c.is_ascii_lowercase() || c.is_ascii_digit())
                && s[..i].chars().next_back().is_none_or(|p| !(p.is_ascii_alphanumeric() || "._-".contains(p)));
            if !starts {
                out.push(c);
                i += c.len_utf8();
                continue;
            }
            let len = s[i..].find(|ch: char| !is_host_char(ch)).unwrap_or(s.len() - i);
            let host = &s[i..i + len];
            let digits = s[i + len..].strip_prefix(':').map_or("", |r| &r[..r.find(|ch: char| !ch.is_ascii_digit()).unwrap_or(r.len())]);
            let port: Option<u16> = digits.parse().ok();
            match self.local_address(host, port, &s[..i], var, missing) {
                Some(local) => {
                    out.push_str(&format!("localhost:{local}"));
                    i += len + if port.is_some() { 1 + digits.len() } else { 0 };
                }
                None => {
                    if let (Some(var), Some(port)) = (var, port) {
                        self.kept.entry((host.trim_end_matches('.').to_string(), port)).or_default().insert(var.to_string());
                    }
                    out.push_str(host);
                    i += len;
                }
            }
        }
        out
    }

    /// The local port for `host` with `port` after it, if it means a service. `before` is
    /// what comes before it (like `http://`).
    fn local_address(&mut self, host: &str, port: Option<u16>, before: &str, var: Option<&str>, missing: &mut Missing) -> Option<u16> {
        let bare = before.ends_with("//") || before.ends_with('@') || port.is_some();
        let host = host.trim_end_matches('.');
        let service = self.resolve(host, bare)?;
        let Some(ports) = self.ports(&service) else {
            if service.explicit {
                missing.services.insert((service.namespace, service.name));
            }
            return None;
        };
        let default = if before.ends_with("https://") {
            Some(443)
        } else if before.ends_with("http://") {
            Some(80)
        } else {
            None
        };
        let wanted = port.or(default).filter(|p| ports.contains(p))?;
        if port.is_some_and(|p| p >= FIRST_UNPRIVILEGED_PORT) && is_kafka(var.unwrap_or_default(), before, &service.name) {
            self.kafka.insert(KafkaUse {
                namespace: service.namespace,
                service: service.name,
                port: wanted,
                host: host.to_ascii_lowercase(),
            });
            return None;
        }
        Some(self.forward(&service.namespace, &service.name, wanted, None, var).local_port)
    }

    /// The Kafka names with their targets. These are the service as written in the configuration and
    /// the brokers behind it. After the first contact, Kafka gives the client the brokers by their name
    /// in the cluster (`kafka-0.kafka-brokers.ns.svc`). These are the pods with `hostname` and
    /// `subdomain` (StatefulSet with a headless service), so all common spellings of these names go to them.
    /// The variables that name a route's host and port use the forward behind the route.
    fn route_kafka(&mut self, pods: &HashMap<(String, String), Vec<Value>>, missing: &mut Missing) {
        let services = self.services;
        let mut routes: BTreeSet<HostRoute> = BTreeSet::new();
        for u in std::mem::take(&mut self.kafka) {
            let link = self.forward(&u.namespace, &u.service, u.port, None, []);
            routes.insert(HostRoute { host: u.host.clone(), port: u.port, link });
            let key = (u.namespace.clone(), u.service.clone());
            let Some(pods) = pods.get(&key) else {
                missing.pods.insert(key);
                continue;
            };
            let service = services.get(&key);
            for pod in pods {
                let (Some(name), Some(hostname), Some(sub)) =
                    (text(pod, "/metadata/name"), text(pod, "/spec/hostname"), text(pod, "/spec/subdomain"))
                else {
                    continue;
                };
                let port = broker_port(service, u.port, pod);
                let link = self.forward(&u.namespace, &sub, port, Some(&name), []);
                let ns = &u.namespace;
                for host in [
                    format!("{hostname}.{sub}"),
                    format!("{hostname}.{sub}.{ns}"),
                    format!("{hostname}.{sub}.{ns}.svc"),
                    format!("{hostname}.{sub}.{ns}.svc.cluster.local"),
                ] {
                    routes.insert(HostRoute { host: host.to_ascii_lowercase(), port, link: link.clone() });
                }
            }
        }
        for r in &routes {
            if let Some(vars) = self.kept.get(&(r.host.clone(), r.port)) {
                self.links.entry(r.link.clone()).or_default().extend(vars.iter().cloned());
            }
        }
        self.hosts = routes.into_iter().collect();
    }
}

impl Draft<'_> {
    /// Addresses of other services in variables and files go to localhost with a forward. Kafka keeps
    /// its names and gets routes for them.
    pub(super) fn addresses(&mut self) {
        let paired = self.host_port_pairs();
        let missing = &mut self.report.missing;
        for v in self.vars.values_mut().filter(|v| !paired.contains(&v.name)) {
            v.value = self.forwards.rewrite(&v.value, Some(&v.name), missing);
        }
        for f in self.files.iter_mut() {
            if let Some(text) = rewritable(&f.pod_path, &f.content) {
                let out = self.forwards.rewrite(&text, None, missing);
                if out != text {
                    f.content = out.into_bytes();
                }
            }
        }
        self.forwards.route_kafka(self.inputs.pods, missing);
    }

    /// Variables like `DB_HOST=postgres` with `DB_PORT=5432` next to them. The host becomes `localhost`
    /// and the port becomes the forward's port. Returns the names of the variables this finished.
    fn host_port_pairs(&mut self) -> BTreeSet<String> {
        let mut done: BTreeMap<String, String> = BTreeMap::new();
        // If several variables name the host for one port (`DB_HOST`, `DB_SERVER` …), the first one
        // in the order of `HOST_SUFFIXES` sets the port.
        for suffix in HOST_SUFFIXES {
            for (name, host) in &self.vars {
                let Some(prefix) = name.strip_suffix(suffix) else { continue };
                let Some(service) = self.forwards.resolve(host.value.trim(), true) else { continue };
                let Some(ports) = self.forwards.ports(&service) else { continue };
                let port_var = format!("{prefix}_PORT");
                let port = self.vars.get(&port_var).and_then(|p| p.value.trim().parse::<u16>().ok()).filter(|p| ports.contains(p));
                let Some(port) = port else {
                    let service = if host.secret { "a service".to_string() } else { format!("the service {}", service.name) };
                    self.report.note(name.clone(), format!("points to {service}, but its port is unclear, so it is not rewritten"));
                    continue;
                };
                let sets_port = !done.contains_key(&port_var);
                let users = [name.as_str()].into_iter().chain(sets_port.then_some(port_var.as_str()));
                let local = self.forwards.forward(&service.namespace, &service.name, port, None, users).local_port;
                done.insert(name.clone(), "localhost".into());
                if sets_port {
                    done.insert(port_var, local.to_string());
                }
            }
        }
        for (name, value) in &done {
            if let Some(v) = self.vars.get_mut(name) {
                v.value = value.clone();
            }
        }
        done.into_keys().collect()
    }
}

fn is_host_char(c: char) -> bool {
    c.is_ascii_lowercase() || c.is_ascii_digit() || c == '.' || c == '-'
}

/// The entry an address belongs to. That is the line before it, or in options and JSON only the last
/// entry (`-Da=1 -Db=host:1` belongs to `-Db`).
fn key_before(before: &str) -> &str {
    let line = &before[before.rfind('\n').map_or(0, |i| i + 1)..];
    let cut = [" -", ",\"", "{\""].iter().filter_map(|sep| line.rfind(sep)).max().unwrap_or(0);
    &line[cut..]
}

/// Is an address one of Kafka's? The name of the variable or the property tells (`…KAFKA…`,
/// `bootstrap-servers`, `brokers`), or the name of the service. With a scheme, only Kafka's schemes
/// count (`SSL://…`). A URL like `http://kafka-ui/` is not a broker.
fn is_kafka(hint: &str, before: &str, service: &str) -> bool {
    if let Some(head) = before.strip_suffix("://") {
        let scheme = head.rsplit(|c: char| !c.is_ascii_alphanumeric() && c != '_').next().unwrap_or("").to_ascii_uppercase();
        if !["PLAINTEXT", "SSL", "SASL_SSL", "SASL_PLAINTEXT"].contains(&scheme.as_str()) {
            return false;
        }
    }
    let says = |t: &str| {
        let t = t.to_ascii_lowercase();
        t.contains("kafka") || t.contains("bootstrap") || t.contains("brokers")
    };
    says(hint) || says(key_before(before)) || service.to_ascii_lowercase().contains("kafka")
}

/// The brokers' port. It is the service's target port, with named ports looked up in the pod's containers.
fn broker_port(service: Option<&Value>, port: u16, pod: &Value) -> u16 {
    service.and_then(|s| kube::target_port(s, port)).and_then(|t| t.resolve(kube::pod_ports(pod))).unwrap_or(port)
}

#[cfg(test)]
mod tests {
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
}
