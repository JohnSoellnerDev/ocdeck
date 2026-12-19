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
#[path = "../../tests/unit/local/addresses.tests.rs"]
mod tests;
