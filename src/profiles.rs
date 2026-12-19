//! Saved port forward profiles.
//!
//! A profile belongs to a context and a namespace and groups several forwards. The target of a
//! forward is a Service or Deployment, not a pod name, because pods get a new name with every
//! rollout. A forward can point to an external address instead, one that can only be reached from
//! the cluster. Then `target` names the pod the connection goes through.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::{
    disk::JsonFile,
    kube::{valid_context, valid_namespace, ForwardTarget},
    props, Error,
};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Forward {
    pub id: String,
    /// For example `svc/postgres` or `deploy/payment-api`.
    pub target: String,
    pub remote_port: u16,
    pub local_port: u16,
    /// Line for the application.properties. `{port}` is replaced by the local port,
    /// `{secret:name/key}` and `{configmap:name/key}` by values from the namespace.
    #[serde(default)]
    pub property: String,
    /// External address (IP or host name, as the pod sees it). Empty for an ordinary forward.
    /// When set, `target` is the pod the connection goes through and `remote_port` the port at this address.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub host: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Profile {
    pub id: String,
    pub name: String,
    pub context: String,
    pub namespace: String,
    pub forwards: Vec<Forward>,
    /// File the properties block is written to on start (empty means none).
    #[serde(default)]
    pub properties_file: String,
}

#[derive(Debug, Deserialize)]
pub struct ForwardInput {
    pub id: Option<String>,
    pub target: String,
    pub remote_port: u16,
    pub local_port: u16,
    #[serde(default)]
    pub property: String,
    #[serde(default)]
    pub host: String,
}

#[derive(Debug, Deserialize)]
pub struct ProfileInput {
    pub name: String,
    pub context: String,
    pub namespace: String,
    #[serde(default)]
    pub forwards: Vec<ForwardInput>,
    #[serde(default)]
    pub properties_file: String,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct FileFormat {
    version: u32,
    profiles: Vec<Profile>,
}

impl Default for FileFormat {
    fn default() -> Self {
        Self { version: 1, profiles: Vec::new() }
    }
}

/// IPv4 address or host name. The value ends up in a command that runs in the pod, so only letters,
/// digits, dot and hyphen are allowed.
pub fn valid_host(s: &str) -> bool {
    let edge = |c: char| c.is_ascii_alphanumeric();
    !s.is_empty()
        && s.len() <= 253
        && s.starts_with(edge)
        && s.ends_with(edge)
        && s.chars().all(|c| edge(c) || c == '-' || c == '.')
        && !s.contains("..")
}

impl Forward {
    /// Where the forward leads, the way the user reads it, like `svc/postgres` or `10.20.30.40:1521`.
    pub fn label(&self) -> String {
        if self.host.is_empty() {
            self.target.clone()
        } else {
            format!("{}:{}", self.host, self.remote_port)
        }
    }

    /// The finished property line with the local port filled in.
    pub fn rendered_property(&self) -> Option<String> {
        let line = self.property.trim();
        (!line.is_empty()).then(|| line.replace("{port}", &self.local_port.to_string()))
    }
}

impl Profile {
    /// Block for the application.properties with the ports filled in.
    /// Placeholders for Secrets and ConfigMaps stay. `props::resolve` fills them.
    pub fn properties(&self) -> String {
        self.forwards.iter().filter_map(Forward::rendered_property).collect::<Vec<_>>().join("\n")
    }
}

/// A profile as the UI shows it.
#[derive(Serialize, Deserialize)]
pub struct ProfileView {
    #[serde(flatten)]
    pub profile: Profile,
    /// The block for the application.properties. Placeholders for Secrets and ConfigMaps are still in it.
    pub properties: String,
    /// There are such placeholders. Only the cluster can fill them.
    pub needs_cluster: bool,
}

impl From<Profile> for ProfileView {
    fn from(profile: Profile) -> Self {
        let properties = profile.properties();
        let needs_cluster = props::lookups(&properties).is_ok_and(|l| !l.is_empty());
        Self { profile, properties, needs_cluster }
    }
}

/// A started profile, with where the properties file was written or why not.
#[derive(Serialize, Deserialize)]
pub struct Started {
    #[serde(flatten)]
    pub profile: ProfileView,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub written: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

fn build(id: String, input: ProfileInput) -> Result<Profile, Error> {
    let name = input.name.trim().to_string();
    if name.is_empty() {
        return Err(Error::invalid("The profile needs a name."));
    }
    if name.chars().count() > 80 {
        return Err(Error::invalid("The name is too long (at most 80 characters)."));
    }
    if !valid_context(&input.context) {
        return Err(Error::invalid("Pick a cluster context."));
    }
    if !valid_namespace(&input.namespace) {
        return Err(Error::invalid(format!("“{}” is not a valid namespace.", input.namespace)));
    }
    let mut forwards = Vec::with_capacity(input.forwards.len());
    for f in input.forwards {
        let target = f.target.trim().to_string();
        let host = f.host.trim().to_string();
        if !host.is_empty() {
            if host.contains(':') {
                return Err(Error::invalid(format!(
                    "Enter only the address in “{host}”. The port has its own field. IPv6 addresses don't work."
                )));
            }
            if !valid_host(&host) {
                return Err(Error::invalid(format!("“{host}” is not a valid address. Expected an IP like 10.20.30.40 or a host name.")));
            }
            if ForwardTarget::parse(&target).is_none() {
                return Err(Error::invalid(format!(
                    "Say which pod the connection to {host} goes through, for example deploy/payment-api."
                )));
            }
        } else if ForwardTarget::parse(&target).is_none() {
            return Err(Error::invalid(format!(
                "“{target}” is not a valid target. Expected something like svc/postgres or deploy/payment-api."
            )));
        }
        let target_label = if host.is_empty() { &target } else { &host };
        if f.remote_port == 0 || f.local_port == 0 {
            return Err(Error::invalid(format!("The ports of {target_label} must be between 1 and 65535.")));
        }
        if forwards.iter().any(|o: &Forward| o.local_port == f.local_port) {
            return Err(Error::invalid(format!("The local port {} is used twice in this profile.", f.local_port)));
        }
        if f.property.contains('\n') {
            return Err(Error::invalid(format!("The property of {target_label} must be a single line.")));
        }
        props::lookups(&f.property)?;
        forwards.push(Forward {
            id: f.id.filter(|i| !i.is_empty()).unwrap_or_else(new_id),
            target,
            remote_port: f.remote_port,
            local_port: f.local_port,
            property: f.property.trim().to_string(),
            host,
        });
    }
    let properties_file = input.properties_file.trim().to_string();
    if !properties_file.is_empty() {
        if properties_file.chars().count() > 1024 || properties_file.chars().any(char::is_control) {
            return Err(Error::invalid("The path of the properties file is invalid."));
        }
        props::expand_path(&properties_file)?;
    }
    Ok(Profile { id, name, context: input.context, namespace: input.namespace, forwards, properties_file })
}

fn new_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()[..12].to_string()
}

pub struct Store(JsonFile<FileFormat>);

impl Store {
    /// Loads the profiles from `dir`. A missing file means no profiles yet.
    pub fn load(dir: &Path) -> Result<Self, Error> {
        JsonFile::load(dir.join("profiles.json")).map(Self)
    }

    pub fn list(&self) -> Vec<Profile> {
        self.0.read(|f| f.profiles.clone())
    }

    pub fn get(&self, id: &str) -> Result<Profile, Error> {
        self.0.read(|f| f.profiles.iter().find(|p| p.id == id).cloned()).ok_or_else(missing)
    }

    pub fn create(&self, input: ProfileInput) -> Result<Profile, Error> {
        let profile = build(new_id(), input)?;
        self.0.change(|f| {
            f.profiles.push(profile.clone());
            Ok(profile)
        })
    }

    pub fn update(&self, id: &str, input: ProfileInput) -> Result<Profile, Error> {
        self.0.change(|f| {
            let stored = f.profiles.iter_mut().find(|p| p.id == id).ok_or_else(missing)?;
            *stored = build(id.to_string(), input)?;
            Ok(stored.clone())
        })
    }

    pub fn delete(&self, id: &str) -> Result<(), Error> {
        self.0.change(|f| {
            let before = f.profiles.len();
            f.profiles.retain(|p| p.id != id);
            if f.profiles.len() == before {
                return Err(missing());
            }
            Ok(())
        })
    }
}

fn missing() -> Error {
    Error::missing("This profile doesn't exist (any more).")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{disk::TempDir, ErrorKind};
    use std::fs;

    fn input(forwards: Vec<ForwardInput>) -> ProfileInput {
        ProfileInput {
            name: " SIT payments ".into(),
            context: "dev".into(),
            namespace: "payments-dev".into(),
            forwards,
            properties_file: String::new(),
        }
    }

    fn fw(target: &str, remote: u16, local: u16, property: &str) -> ForwardInput {
        ForwardInput {
            id: None,
            target: target.into(),
            remote_port: remote,
            local_port: local,
            property: property.into(),
            host: String::new(),
        }
    }

    fn ext(host: &str, via: &str, remote: u16, local: u16) -> ForwardInput {
        ForwardInput { host: host.into(), ..fw(via, remote, local, "db.url=jdbc:oracle:thin:@localhost:{port}/X") }
    }

    #[test]
    fn properties_use_the_local_port() {
        let p = build(
            "p".into(),
            input(vec![
                fw("svc/postgres", 5432, 15432, "spring.datasource.url=jdbc:postgresql://localhost:{port}/payments"),
                fw("svc/payment-api", 8080, 8081, ""),
                fw("svc/ledger-service", 8080, 8082, "ledger.base-url=http://localhost:{port}"),
            ]),
        )
        .unwrap();
        assert_eq!(p.name, "SIT payments");
        assert_eq!(
            p.properties(),
            "spring.datasource.url=jdbc:postgresql://localhost:15432/payments\nledger.base-url=http://localhost:8082"
        );
    }

    #[test]
    fn invalid_profiles_are_rejected_with_a_reason() {
        assert!(build("p".into(), ProfileInput { name: "  ".into(), ..input(vec![]) }).is_err());
        assert!(build("p".into(), ProfileInput { namespace: "Bad_NS".into(), ..input(vec![]) }).is_err());
        assert!(build("p".into(), input(vec![fw("postgres", 5432, 5432, "")])).is_err());
        assert!(build("p".into(), input(vec![fw("svc/a", 80, 0, "")])).is_err());
        let dup = build("p".into(), input(vec![fw("svc/a", 80, 8080, ""), fw("svc/b", 80, 8080, "")]));
        assert!(dup.unwrap_err().message.contains("8080"));
        assert!(build("p".into(), input(vec![fw("svc/a", 80, 8080, "pw={secret:broken}")])).is_err());
        assert!(build("p".into(), ProfileInput { properties_file: "relative.properties".into(), ..input(vec![]) }).is_err());
        let with_file = build("p".into(), ProfileInput { properties_file: " ~/x/app.properties ".into(), ..input(vec![]) });
        assert_eq!(with_file.unwrap().properties_file, "~/x/app.properties");
    }

    #[test]
    fn a_forward_can_point_at_an_address_outside_and_names_the_pod_it_goes_through() {
        let p = build("p".into(), input(vec![ext(" 10.20.30.40 ", "deploy/payment-api", 1521, 11521)])).unwrap();
        assert_eq!(p.forwards[0].host, "10.20.30.40");
        assert_eq!(p.forwards[0].label(), "10.20.30.40:1521");
        assert_eq!(p.properties(), "db.url=jdbc:oracle:thin:@localhost:11521/X");
        assert!(build("p".into(), input(vec![ext("db.partner.example", "pod/toolbox-1", 5432, 15432)])).is_ok());
        // It doesn't work without a pod, and the address must contain nothing a shell could read differently.
        assert!(build("p".into(), input(vec![ext("10.20.30.40", "", 1521, 11521)])).unwrap_err().message.contains("which pod"));
        for bad in ["10.0.0.1;id", "a b", "$(id)", "-x", "x-", "a..b", "host:1521", "[::1]", "a/b", "a'b"] {
            assert!(build("p".into(), input(vec![ext(bad, "deploy/x", 80, 8080)])).is_err(), "{bad}");
        }
        // Ordinary forwards keep their file format, with no empty field.
        let plain = build("p".into(), input(vec![fw("svc/a", 80, 8080, "")])).unwrap();
        assert_eq!(plain.forwards[0].label(), "svc/a");
        assert!(!serde_json::to_string(&plain).unwrap().contains("host"));
    }

    #[test]
    fn profiles_survive_a_restart_and_keep_forward_ids() {
        let dir = TempDir::new("profiles-roundtrip");
        let store = Store::load(&dir).unwrap();
        assert!(store.list().is_empty());
        let created = store.create(input(vec![fw("svc/postgres", 5432, 5432, "")])).unwrap();
        let forward_id = created.forwards[0].id.clone();

        let mut edited = input(vec![fw("svc/postgres", 5432, 15432, ""), fw("svc/payment-api", 8080, 8081, "")]);
        edited.forwards[0].id = Some(forward_id.clone());
        let updated = store.update(&created.id, edited).unwrap();
        assert_eq!(updated.forwards[0].id, forward_id);
        assert_ne!(updated.forwards[1].id, forward_id);

        let reloaded = Store::load(&dir).unwrap();
        assert_eq!(reloaded.list(), vec![updated]);
        assert_eq!(reloaded.update("does-not-exist", input(vec![])).unwrap_err().kind, ErrorKind::Missing);
        reloaded.delete(&created.id).unwrap();
        assert_eq!(reloaded.delete(&created.id).unwrap_err().kind, ErrorKind::Missing);
        assert!(Store::load(&dir).unwrap().list().is_empty());
    }

    #[test]
    fn a_rejected_change_leaves_the_stored_profile_untouched() {
        let dir = TempDir::new("profiles-reject");
        let store = Store::load(&dir).unwrap();
        let created = store.create(input(vec![fw("svc/postgres", 5432, 5432, "")])).unwrap();
        assert!(store.update(&created.id, input(vec![fw("broken", 1, 1, "")])).is_err());
        assert_eq!(Store::load(&dir).unwrap().list(), vec![created]);
    }

    #[test]
    fn a_damaged_file_is_reported_instead_of_overwritten() {
        let dir = TempDir::new("profiles-damaged");
        fs::write(dir.join("profiles.json"), "{ broken").unwrap();
        assert!(Store::load(&dir).err().unwrap().message.contains("is damaged"));
        assert_eq!(fs::read_to_string(dir.join("profiles.json")).unwrap(), "{ broken");
    }

    #[test]
    fn profiles_from_past_releases_still_load_and_save() {
        for (name, content) in [
            ("compat-profiles-v05", include_str!("../tests/fixtures/v0.5/profiles.json")),
            ("compat-profiles-v09", include_str!("../tests/fixtures/v0.9/profiles.json")),
        ] {
            let dir = TempDir::new(name);
            fs::write(dir.join("profiles.json"), content).unwrap();
            let store = Store::load(&dir).unwrap();
            let list = store.list();
            assert_eq!(list.len(), 2, "{name}");
            assert_eq!(list[0].properties_file, "~/dev/application-local.properties");
            assert!(list[0].forwards[0].host.is_empty());
            assert_eq!(list[1].forwards[0].host, "10.20.30.40");

            // Force a save round-trip and check that ordinary forwards omit empty `host`.
            let tmp = store.create(input(vec![])).unwrap();
            store.delete(&tmp.id).unwrap();
            let saved: serde_json::Value = serde_json::from_str(&fs::read_to_string(dir.join("profiles.json")).unwrap()).unwrap();
            assert!(saved["profiles"][0]["forwards"][0].get("host").is_none(), "{name}");
            assert_eq!(Store::load(&dir).unwrap().list(), list, "{name}");
        }
    }
}

#[cfg(test)]
mod proptests {
    use proptest::prelude::*;

    use super::*;
    use crate::strategies::{text, SHELL_SPECIAL};

    proptest! {
        /// The host goes into a shell script in the pod (`forward/supervisor/outside.rs`). An
        /// accepted host has no character with a meaning to the shell and can't become an option.
        #[test]
        fn accepted_hosts_are_safe_in_a_shell(s in text()) {
            if valid_host(&s) {
                prop_assert!(!s.is_empty() && !s.starts_with('-') && !s.starts_with('.'), "{s:?}");
                prop_assert!(!s.contains(|c: char| SHELL_SPECIAL.contains(c) || c.is_control() || !c.is_ascii()), "{s:?}");
            }
        }

        #[test]
        fn ip_addresses_and_host_names_are_accepted(
            ip in any::<[u8; 4]>(),
            host in "[a-zA-Z0-9]([a-zA-Z0-9-]{0,20}[a-zA-Z0-9])?(\\.[a-zA-Z0-9]([a-zA-Z0-9-]{0,20}[a-zA-Z0-9])?){0,4}",
        ) {
            let ip = std::net::Ipv4Addr::from(ip).to_string();
            prop_assert!(valid_host(&ip), "{ip}");
            prop_assert!(valid_host(&host), "{host}");
        }
    }
}
