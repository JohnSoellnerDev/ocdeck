//! Adressen anderer Dienste: Sie zeigen lokal auf einen Forward, nur Kafka behält seine Namen.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde_json::Value;

use super::{paths::rewritable, Draft, HostRoute, Inputs, Link, Missing};
use crate::kube::{self, list, port_at, text};

/// Endungen von Variablen, die einen Host nennen; der Port dazu steht in `<PREFIX>_PORT` (siehe
/// `host_port_pairs`).
const HOST_SUFFIXES: &[&str] = &["_HOST", "_HOSTNAME", "_SERVER", "_ADDR", "_ADDRESS"];
/// Ports darunter könnte ocdeck auf dem Rechner nicht öffnen; eine Adresse von Kafka mit einem
/// solchen Port bekommt deshalb einen Forward wie jede andere statt einer Route.
const FIRST_UNPRIVILEGED_PORT: u16 = 1024;

/// Eine Adresse von Kafka in der Konfiguration: Service, Port und der Name, wie er dasteht.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct KafkaUse {
    namespace: String,
    service: String,
    port: u16,
    host: String,
}

/// Ein Service, auf den ein Hostname zeigt.
struct ServiceName {
    namespace: String,
    name: String,
    /// Der Hostname ist mit `.svc` geschrieben, meint also sicher einen Service, auch in einem
    /// anderen Namespace; nur dann holt ocdeck einen Service nach, den es noch nicht kennt.
    explicit: bool,
}

/// Die Forwards des lokalen Starts und was ocdeck dafür über die Services weiß.
pub(super) struct Forwards<'a> {
    namespace: &'a str,
    services: &'a HashMap<(String, String), Value>,
    local_port: &'a mut dyn FnMut(&str, &str, u16) -> u16,
    /// Je Forward die Variablen, deren Adressen über ihn gehen.
    pub(super) links: BTreeMap<Link, BTreeSet<String>>,
    /// Adressen von Kafka; sie bleiben stehen und bekommen Routen (siehe `route_kafka`).
    kafka: BTreeSet<KafkaUse>,
    /// Adressen, die stehen bleiben, als (Host, Port), mit den Variablen, die sie nennen. Liegt eine
    /// Route darauf, nutzen diese Variablen deren Forward.
    kept: BTreeMap<(String, u16), BTreeSet<String>>,
    /// Namen aus dem Cluster, die die App behält (Kafka), mit ihrem Ziel; `route_kafka` legt sie an.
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

    /// Die Ports des Services, falls ocdeck ihn kennt.
    fn ports(&self, s: &ServiceName) -> Option<Vec<u16>> {
        let svc = self.services.get(&(s.namespace.clone(), s.name.clone()))?;
        Some(list(svc, "/spec/ports").filter_map(|p| port_at(p, "/port")).collect())
    }

    /// Der Service, auf den ein Hostname im Cluster zeigt. `bare`: auch ein Name ohne Namespace zählt.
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

    /// Der Forward zu `service` oder, mit `pod`, zu einem einzelnen Pod dahinter, für die Variablen
    /// `vars`. Er kommt in den Plan.
    fn forward<'v>(&mut self, namespace: &str, service: &str, port: u16, pod: Option<&str>, vars: impl IntoIterator<Item = &'v str>) -> Link {
        let local_port = (self.local_port)(namespace, &Link::target_of(service, pod), port);
        let link = Link { namespace: namespace.to_string(), service: service.to_string(), port, local_port, pod: pod.map(str::to_string) };
        self.links.entry(link.clone()).or_default().extend(vars.into_iter().map(str::to_string));
        link
    }

    /// Schreibt Adressen von Services auf `localhost:<Port des Forwards>` um. Adressen von Kafka
    /// bleiben stehen (siehe `route_kafka`). `var` ist die Variable mit dem Text; ohne steht er in einer Datei.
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

    /// Der lokale Port für `host` mit `port` dahinter, falls er einen Service meint. `before` ist,
    /// was davor steht (etwa `http://`).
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
            self.kafka.insert(KafkaUse { namespace: service.namespace, service: service.name, port: wanted, host: host.to_ascii_lowercase() });
            return None;
        }
        Some(self.forward(&service.namespace, &service.name, wanted, None, var).local_port)
    }

    /// Die Namen von Kafka mit ihrem Ziel: der Service, wie er in der Konfiguration steht, und die
    /// Broker dahinter. Kafka nennt dem Client nach dem ersten Kontakt die Broker mit ihrem Namen im
    /// Cluster (`kafka-0.kafka-brokers.ns.svc`); das sind die Pods mit `hostname` und `subdomain`
    /// (StatefulSet mit Headless-Service), also gehen alle üblichen Schreibweisen dieser Namen an sie.
    /// Den Forward hinter einer Route nutzen die Variablen, die Host und Port der Route nennen.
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
                let (Some(name), Some(hostname), Some(sub)) = (text(pod, "/metadata/name"), text(pod, "/spec/hostname"), text(pod, "/spec/subdomain")) else {
                    continue;
                };
                let port = broker_port(service, u.port, pod);
                let link = self.forward(&u.namespace, &sub, port, Some(&name), []);
                let ns = &u.namespace;
                for host in [format!("{hostname}.{sub}"), format!("{hostname}.{sub}.{ns}"), format!("{hostname}.{sub}.{ns}.svc"), format!("{hostname}.{sub}.{ns}.svc.cluster.local")] {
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
    /// Adressen anderer Dienste in Variablen und Dateien: auf localhost mit Forward. Kafka behält
    /// seine Namen und bekommt dafür Routen.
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

    /// Variablen wie `DB_HOST=postgres` mit `DB_PORT=5432` daneben: Der Host wird `localhost`, der
    /// Port der des Forwards. Liefert die Namen der Variablen, die damit fertig sind.
    fn host_port_pairs(&mut self) -> BTreeSet<String> {
        let mut done: BTreeMap<String, String> = BTreeMap::new();
        // Nennen mehrere Variablen den Host zu einem Port (`DB_HOST`, `DB_SERVER` …), gilt für den
        // Port die erste in der Reihenfolge von `HOST_SUFFIXES`.
        for suffix in HOST_SUFFIXES {
            for (name, host) in &self.vars {
                let Some(prefix) = name.strip_suffix(suffix) else { continue };
                let Some(service) = self.forwards.resolve(host.value.trim(), true) else { continue };
                let Some(ports) = self.forwards.ports(&service) else { continue };
                let port_var = format!("{prefix}_PORT");
                let port = self.vars.get(&port_var).and_then(|p| p.value.trim().parse::<u16>().ok()).filter(|p| ports.contains(p));
                let Some(port) = port else {
                    let service = if host.secret { "einen Dienst".to_string() } else { format!("den Dienst {}", service.name) };
                    self.report.note(name.clone(), format!("zeigt auf {service}, der Port dazu ist unklar; nicht umgeschrieben"));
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

/// Der Eintrag, zu dem eine Adresse gehört: die Zeile davor, in Optionen und JSON nur der letzte
/// Eintrag (`-Da=1 -Db=host:1` gehört zu `-Db`).
fn key_before(before: &str) -> &str {
    let line = &before[before.rfind('\n').map_or(0, |i| i + 1)..];
    let cut = [" -", ",\"", "{\""].iter().filter_map(|sep| line.rfind(sep)).max().unwrap_or(0);
    &line[cut..]
}

/// Ist eine Adresse die von Kafka? Am Namen der Variablen oder der Property (`…KAFKA…`,
/// `bootstrap-servers`, `brokers`) oder am Namen des Services. Mit Schema nur die von Kafka
/// (`SSL://…`); eine URL wie `http://kafka-ui/` ist kein Broker.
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

/// Der Port der Broker: der Zielport des Services, benannte Ports über die Container des Pods.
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

    /// Die Variablen, deren Adressen über einen Forward zu `service` gehen.
    fn users<'a>(p: &'a Plan, service: &str) -> BTreeSet<&'a str> {
        p.links.iter().filter(|(l, _)| l.service == service).flat_map(|(_, vars)| vars.iter().map(String::as_str)).collect()
    }

    #[test]
    fn addresses_of_services_point_to_local_forwards() {
        let p = run(&fixture(), &BTreeMap::new());
        let shipping = link(&p, "shipping-api");
        assert_eq!(shipping.port, 80);
        assert_eq!(value(&p, "SHIPPING_URL"), format!("http://localhost:{}/api", shipping.local_port));
        // Die Datei, die ihn auch nennt, ist keine Variable.
        assert_eq!(users(&p, "shipping-api"), BTreeSet::from(["SHIPPING_URL"]));
        let ledger = link(&p, "ledger");
        assert_eq!((ledger.namespace.as_str(), ledger.port), ("payments", 8080));
        assert_eq!(value(&p, "LEDGER_URL"), format!("http://localhost:{}/v1", ledger.local_port));
        assert!(var(&p, "LEDGER_URL").unwrap().changed);
        // Ein Name ohne Adresse drumherum ist keine Adresse, eine fremde Domain auch nicht.
        assert_eq!(value(&p, "APP_NAME"), "shipping-api");
        assert_eq!(value(&p, "DOCS"), "https://shipping-api.example.com/docs");
        // Host und Port getrennt.
        let redis = link(&p, "redis");
        assert_eq!(value(&p, "REDIS_HOST"), "localhost");
        assert_eq!(value(&p, "REDIS_PORT"), redis.local_port.to_string());
        assert_eq!(users(&p, "redis"), BTreeSet::from(["REDIS_HOST", "REDIS_PORT"]));
        // Ein Service in einem anderen Namespace, den ocdeck noch nicht kennt, wird nachgefragt.
        assert!(p.missing.services.contains(&("other".to_string(), "nowhere".to_string())));
        assert_eq!(value(&p, "UNKNOWN_URL"), "http://nowhere.other.svc:9000");
        // In Dateien ebenso.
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
        let inputs = Inputs { namespace: "shop", workload, container: &workload["spec"]["template"]["spec"]["containers"][0], configmaps: &empty, secrets: &empty, services, pods };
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
        // Der Name bleibt, auch mit Schema von Kafka; eine URL und eine andere Adresse daneben gehen auf localhost.
        let bootstrap = var(&p, "SPRING_KAFKA_BOOTSTRAP_SERVERS").unwrap();
        assert_eq!(bootstrap.value, "kafka-bootstrap.shop.svc:9093");
        assert!(!bootstrap.changed);
        assert_eq!(value(&p, "OTHER_BROKERS"), "SSL://kafka-bootstrap:9093");
        assert_eq!(value(&p, "KAFKA_DIRECT"), "kafka-0.kafka-brokers.shop.svc:9443");
        assert!(value(&p, "UI_URL").starts_with("http://localhost:"), "{}", value(&p, "UI_URL"));
        let jto = var(&p, "JAVA_TOOL_OPTIONS").unwrap();
        assert!(jto.value.contains("-Ddb.address=localhost:"), "{}", jto.value);
        // Der Agent kommt dazu; der Wert im Pod steht daneben.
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
            assert!(hosts.contains(&want), "{want:?} fehlt in {hosts:?}");
        }
        assert!(p.links.keys().any(|l| l.pod.as_deref() == Some("kafka-0") && l.port == 9443 && l.service == "kafka-brokers"));
        assert!(p.missing.pods.is_empty());
        // Einen Forward nutzen die Variablen, die Host und Port seiner Route nennen: den zum Service und
        // den zu einem Broker.
        assert_eq!(users(&p, "kafka-bootstrap"), BTreeSet::from(["OTHER_BROKERS", "SPRING_KAFKA_BOOTSTRAP_SERVERS"]));
        let broker = |pod: &str| p.links.iter().find(|(l, _)| l.pod.as_deref() == Some(pod)).map(|(_, vars)| vars.iter().map(String::as_str).collect::<Vec<_>>());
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
        // Im Pod gab es JAVA_TOOL_OPTIONS nicht: neu.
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
        let inputs = Inputs { namespace: "shop", workload: &workload, container, configmaps: &HashMap::new(), secrets: &secrets, services: &services, pods: &pods };
        let p = plan(&inputs, &at_l(), &BTreeMap::new(), &mut |_: &str, _: &str, _: u16| 1);
        let note = |name: &str| p.notes.iter().find(|n| n.about == name).map(|n| n.text.as_str());
        assert_eq!(note("DB_HOST"), Some("zeigt auf den Dienst postgres, der Port dazu ist unklar; nicht umgeschrieben"));
        assert_eq!(note("STORE_HOST"), Some("zeigt auf einen Dienst, der Port dazu ist unklar; nicht umgeschrieben"));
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
        // Ohne -D-Optionen fällt sie erst weg; mit dem Agenten bleibt sie die aus dem Pod.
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
