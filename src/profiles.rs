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
#[path = "../tests/unit/profiles.tests.rs"]
mod tests;

#[cfg(test)]
#[path = "../tests/property/profiles.proptests.rs"]
mod proptests;
