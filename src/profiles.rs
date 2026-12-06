//! Gespeicherte Port-Forward-Profile.
//!
//! Ein Profil gehört zu einem Kontext und einem Namespace und bündelt mehrere Forwards.
//! Ziel eines Forwards ist ein Service oder Deployment, kein Pod-Name: Pods heißen nach
//! jedem Rollout anders. Ein Forward kann stattdessen auf eine Adresse außerhalb zeigen,
//! die nur vom Cluster aus erreichbar ist; dann nennt `target` den Pod, über den es läuft.

use std::{
    path::{Path, PathBuf},
    sync::Mutex,
};

use serde::{Deserialize, Serialize};

use crate::{disk, kube::WorkloadKind, props, Error};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Forward {
    pub id: String,
    /// z. B. `svc/postgres` oder `deploy/payment-api`.
    pub target: String,
    pub remote_port: u16,
    pub local_port: u16,
    /// Zeile für die application.properties. `{port}` wird durch den lokalen Port ersetzt,
    /// `{secret:name/schlüssel}` und `{configmap:name/schlüssel}` durch Werte aus dem Namespace.
    #[serde(default)]
    pub property: String,
    /// Adresse außerhalb (IP oder Hostname, wie der Pod sie sieht). Leer bei einem gewöhnlichen Forward.
    /// Gesetzt heißt: `target` ist der Pod, über den die Verbindung läuft, `remote_port` der Port an dieser Adresse.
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
    /// Datei, in die der Properties-Block beim Start geschrieben wird (leer = keine).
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

#[derive(Serialize, Deserialize)]
struct FileFormat {
    version: u32,
    profiles: Vec<Profile>,
}

fn is_dns_name(s: &str, allow_dots: bool) -> bool {
    let edge = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit();
    !s.is_empty()
        && s.len() <= 253
        && s.starts_with(edge)
        && s.ends_with(edge)
        && s.chars().all(|c| edge(c) || c == '-' || (allow_dots && c == '.'))
}

/// Name eines Pods, Service, Secrets usw.
pub fn valid_resource_name(s: &str) -> bool {
    is_dns_name(s, true)
}

pub fn valid_namespace(s: &str) -> bool {
    s.len() <= 63 && is_dns_name(s, false)
}

/// Kontextnamen sind frei wählbar; wichtig ist nur, dass sie nie als Option von `oc` gelesen werden können.
pub fn valid_context(s: &str) -> bool {
    !s.is_empty() && s.len() <= 300 && !s.starts_with('-') && !s.chars().any(|c| c.is_control() || c.is_whitespace())
}

/// Ziel eines Forwards: Service, Pod oder Workload, wie `oc port-forward` sie nimmt.
pub fn valid_target(s: &str) -> bool {
    let known = |kind: &str| matches!(kind, "svc" | "service" | "pod") || WorkloadKind::parse(kind).is_some();
    s.split_once('/').is_some_and(|(kind, name)| known(kind) && is_dns_name(name, true))
}

/// IPv4-Adresse oder Hostname. Der Wert landet in einem Befehl, der im Pod läuft; erlaubt sind deshalb nur
/// Buchstaben, Ziffern, Punkt und Bindestrich.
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
    /// Wohin der Forward führt, so wie es der Nutzer liest: `svc/postgres` oder `10.20.30.40:1521`.
    pub fn label(&self) -> String {
        if self.host.is_empty() {
            self.target.clone()
        } else {
            format!("{}:{}", self.host, self.remote_port)
        }
    }

    /// Die fertige Property-Zeile mit eingesetztem lokalem Port.
    pub fn rendered_property(&self) -> Option<String> {
        let line = self.property.trim();
        (!line.is_empty()).then(|| line.replace("{port}", &self.local_port.to_string()))
    }
}

impl Profile {
    /// Block für die application.properties mit eingesetzten Ports.
    /// Platzhalter für Secrets und ConfigMaps bleiben stehen; `props::resolve` füllt sie.
    pub fn properties(&self) -> String {
        self.forwards.iter().filter_map(Forward::rendered_property).collect::<Vec<_>>().join("\n")
    }
}

/// Ein Profil, wie die Oberfläche es zeigt.
#[derive(Serialize, Deserialize)]
pub struct ProfileView {
    #[serde(flatten)]
    pub profile: Profile,
    /// Der Block für die application.properties; Platzhalter für Secrets und ConfigMaps stehen noch darin.
    pub properties: String,
    /// Es gibt solche Platzhalter; erst der Cluster füllt sie.
    pub needs_cluster: bool,
}

impl From<Profile> for ProfileView {
    fn from(profile: Profile) -> Self {
        let properties = profile.properties();
        let needs_cluster = props::lookups(&properties).is_ok_and(|l| !l.is_empty());
        Self { profile, properties, needs_cluster }
    }
}

/// Ein gestartetes Profil, dazu wohin die Properties-Datei geschrieben wurde oder warum nicht.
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
        return Err(Error::invalid("Das Profil braucht einen Namen."));
    }
    if name.chars().count() > 80 {
        return Err(Error::invalid("Der Name ist zu lang (höchstens 80 Zeichen)."));
    }
    if !valid_context(&input.context) {
        return Err(Error::invalid("Bitte einen Cluster-Kontext wählen."));
    }
    if !valid_namespace(&input.namespace) {
        return Err(Error::invalid(format!("„{}“ ist kein gültiger Namespace.", input.namespace)));
    }
    let mut forwards = Vec::with_capacity(input.forwards.len());
    for f in input.forwards {
        let target = f.target.trim().to_string();
        let host = f.host.trim().to_string();
        if !host.is_empty() {
            if host.contains(':') {
                return Err(Error::invalid(format!("„{host}“: Bitte nur die Adresse eintragen, der Port steht daneben. IPv6-Adressen gehen nicht.")));
            }
            if !valid_host(&host) {
                return Err(Error::invalid(format!("„{host}“ ist keine gültige Adresse. Erwartet wird eine IP wie 10.20.30.40 oder ein Hostname.")));
            }
            if !valid_target(&target) {
                return Err(Error::invalid(format!("{host}: Bitte angeben, über welchen Pod es läuft, z. B. deploy/payment-api.")));
            }
        } else if !valid_target(&target) {
            return Err(Error::invalid(format!("„{target}“ ist kein gültiges Ziel. Erwartet wird z. B. svc/postgres oder deploy/payment-api.")));
        }
        let target_label = if host.is_empty() { &target } else { &host };
        if f.remote_port == 0 || f.local_port == 0 {
            return Err(Error::invalid(format!("{target_label}: Ports müssen zwischen 1 und 65535 liegen.")));
        }
        if forwards.iter().any(|o: &Forward| o.local_port == f.local_port) {
            return Err(Error::invalid(format!("Der lokale Port {} kommt in diesem Profil doppelt vor.", f.local_port)));
        }
        if f.property.contains('\n') {
            return Err(Error::invalid(format!("{target_label}: Die Property muss in einer Zeile stehen.")));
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
            return Err(Error::invalid("Der Pfad der Properties-Datei ist ungültig."));
        }
        props::expand_path(&properties_file)?;
    }
    Ok(Profile { id, name, context: input.context, namespace: input.namespace, forwards, properties_file })
}

fn new_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()[..12].to_string()
}

pub struct Store {
    path: PathBuf,
    profiles: Mutex<Vec<Profile>>,
}

impl Store {
    /// Lädt die Profile aus `dir`. Eine fehlende Datei bedeutet: noch keine Profile.
    pub fn load(dir: &Path) -> Result<Self, Error> {
        let path = dir.join("profiles.json");
        let profiles = disk::read_json::<FileFormat>(&path)?.map_or_else(Vec::new, |f| f.profiles);
        Ok(Self { path, profiles: Mutex::new(profiles) })
    }

    pub fn list(&self) -> Vec<Profile> {
        self.profiles.lock().unwrap().clone()
    }

    pub fn get(&self, id: &str) -> Result<Profile, Error> {
        self.profiles.lock().unwrap().iter().find(|p| p.id == id).cloned().ok_or_else(missing)
    }

    pub fn create(&self, input: ProfileInput) -> Result<Profile, Error> {
        let profile = build(new_id(), input)?;
        self.change(|all| {
            all.push(profile.clone());
            Ok(profile)
        })
    }

    pub fn update(&self, id: &str, input: ProfileInput) -> Result<Profile, Error> {
        self.change(|all| {
            let stored = all.iter_mut().find(|p| p.id == id).ok_or_else(missing)?;
            *stored = build(id.to_string(), input)?;
            Ok(stored.clone())
        })
    }

    pub fn delete(&self, id: &str) -> Result<(), Error> {
        self.change(|all| {
            let before = all.len();
            all.retain(|p| p.id != id);
            if all.len() == before {
                return Err(missing());
            }
            Ok(())
        })
    }

    /// Ändert die Profile und schreibt sie. Scheitert die Änderung oder das Schreiben, bleibt alles, wie es war.
    fn change<T>(&self, edit: impl FnOnce(&mut Vec<Profile>) -> Result<T, Error>) -> Result<T, Error> {
        let mut all = self.profiles.lock().unwrap();
        let mut next = all.clone();
        let result = edit(&mut next)?;
        disk::write_json(&self.path, &FileFormat { version: 1, profiles: next.clone() })
            .map_err(|e| Error::io(format!("Profile konnten nicht gespeichert werden ({}): {e}", self.path.display())))?;
        *all = next;
        Ok(result)
    }
}

fn missing() -> Error {
    Error::missing("Dieses Profil gibt es nicht (mehr).")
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
    fn targets_must_name_a_resource_and_never_look_like_an_option() {
        assert!(valid_target("svc/postgres"));
        assert!(valid_target("deploy/payment-api"));
        assert!(valid_target("statefulset/kafka"));
        assert!(valid_target("pod/payment-api-7c9d8b6f4-x2kqp"));
        assert!(!valid_target("postgres"));
        assert!(!valid_target("svc/"));
        assert!(!valid_target("--kubeconfig=/etc/passwd"));
        assert!(!valid_target("svc/-x"));
        assert!(!valid_target("svc/Postgres"));
        assert!(!valid_target("secret/postgres"));
        assert!(valid_namespace("payments-dev"));
        assert!(!valid_namespace("-n"));
        assert!(!valid_namespace("a.b"));
        assert!(valid_context("payments-dev/api-dev-example:6443/kube:admin"));
        assert!(!valid_context("--context"));
        assert!(!valid_context("a b"));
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
        assert!(build("p".into(), input(vec![fw("svc/a", 80, 8080, "pw={secret:kaputt}")])).is_err());
        assert!(build("p".into(), ProfileInput { properties_file: "relativ.properties".into(), ..input(vec![]) }).is_err());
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
        // Ohne Pod geht es nicht, und die Adresse darf nichts enthalten, was eine Shell anders lesen könnte.
        assert!(build("p".into(), input(vec![ext("10.20.30.40", "", 1521, 11521)])).unwrap_err().message.contains("über welchen Pod"));
        for bad in ["10.0.0.1;id", "a b", "$(id)", "-x", "x-", "a..b", "host:1521", "[::1]", "a/b", "a'b"] {
            assert!(build("p".into(), input(vec![ext(bad, "deploy/x", 80, 8080)])).is_err(), "{bad}");
        }
        // Gewöhnliche Forwards behalten ihr Dateiformat: kein leeres Feld.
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
        assert_eq!(reloaded.update("gibt-es-nicht", input(vec![])).unwrap_err().kind, ErrorKind::Missing);
        reloaded.delete(&created.id).unwrap();
        assert_eq!(reloaded.delete(&created.id).unwrap_err().kind, ErrorKind::Missing);
        assert!(Store::load(&dir).unwrap().list().is_empty());
    }

    #[test]
    fn a_rejected_change_leaves_the_stored_profile_untouched() {
        let dir = TempDir::new("profiles-reject");
        let store = Store::load(&dir).unwrap();
        let created = store.create(input(vec![fw("svc/postgres", 5432, 5432, "")])).unwrap();
        assert!(store.update(&created.id, input(vec![fw("kaputt", 1, 1, "")])).is_err());
        assert_eq!(Store::load(&dir).unwrap().list(), vec![created]);
    }

    #[test]
    fn a_damaged_file_is_reported_instead_of_overwritten() {
        let dir = TempDir::new("profiles-damaged");
        fs::write(dir.join("profiles.json"), "{ kaputt").unwrap();
        assert!(Store::load(&dir).err().unwrap().message.contains("beschädigt"));
        assert_eq!(fs::read_to_string(dir.join("profiles.json")).unwrap(), "{ kaputt");
    }
}
