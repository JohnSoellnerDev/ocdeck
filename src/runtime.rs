//! Wie die Befehlszeile und die Fenster-Hülle ein schon laufendes ocdeck finden und ansprechen.
//!
//! Beim Start schreibt ocdeck Port, Token und Version in `runtime.json` im Einstellungsordner (nur
//! für den eigenen Nutzer lesbar). Wer sie liest, spricht ocdeck über dieselbe Schnittstelle an wie
//! die Oberfläche und bekommt dieselben Antworten.

use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use serde::{
    de::{DeserializeOwned, IgnoredAny},
    Deserialize, Serialize,
};

pub use crate::{
    forward::{ForwardStatus, FwState, Key, Owner},
    localrun::{LinkState, Run},
    profiles::{Profile, Started},
};
use crate::{disk, http, Error};

/// Ein laufendes ocdeck, wie es in `runtime.json` steht.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Runtime {
    pub port: u16,
    pub token: String,
    pub pid: u32,
    /// Ältere Versionen schreiben sie nicht hinein.
    pub version: Option<String>,
}

/// Die Version dieses Programms, wie sie ein ocdeck beim Start in `runtime.json` schreibt.
pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");

/// So lange darf ocdeck für eine Auskunft brauchen. Lauscht auf dem Port aus einer veralteten
/// `runtime.json` ein fremdes Programm, das nicht antwortet, gibt der Aufrufer danach auf.
const ANSWER_WAIT: Duration = Duration::from_secs(5);
/// Eine Aktion hat keine Frist: Ihre Antwort kommt erst, wenn sie im Cluster erledigt ist, und
/// schlösse der Client die Verbindung vorher, bräche ocdeck sie mittendrin ab. Ein Port, der so
/// lange schweigt, ist es nicht: Vorher hat `running` mit `ANSWER_WAIT` geprüft, dass ocdeck antwortet.
const ACTION_WAIT: Duration = Duration::MAX;

fn file(dir: &Path) -> PathBuf {
    dir.join("runtime.json")
}

pub(crate) fn write(dir: &Path, runtime: &Runtime) -> Result<(), Error> {
    let path = file(dir);
    let text = serde_json::to_string(runtime).map_err(|e| Error::io(e.to_string()))?;
    disk::write_private(&path, text.as_bytes()).map_err(|e| Error::io(format!("{} lässt sich nicht schreiben: {e}", path.display())))
}

fn read(dir: &Path) -> Option<Runtime> {
    disk::read_json(&file(dir)).ok().flatten()
}

/// Entfernt die Datei, aber nur wenn sie zu diesem Prozess gehört.
pub(crate) fn remove(dir: &Path, pid: u32) {
    if read(dir).is_some_and(|r| r.pid == pid) {
        let _ = fs::remove_file(file(dir));
    }
}

/// Das laufende ocdeck laut `runtime.json`, sofern es noch antwortet.
pub async fn running(dir: &Path) -> Option<Runtime> {
    let rt = read(dir)?;
    rt.alive().await.then_some(rt)
}

impl Runtime {
    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}/#t={}", self.port, self.token)
    }

    /// Läuft unter diesen Angaben wirklich ein ocdeck?
    pub async fn alive(&self) -> bool {
        self.request("GET", "/api/session", ANSWER_WAIT).await.is_ok_and(|(status, _)| status == 200)
    }

    pub async fn profiles(&self) -> Result<Vec<Profile>, Error> {
        #[derive(Deserialize)]
        struct Body {
            profiles: Vec<Profile>,
        }
        Ok(self.call::<Body>("GET", "/api/profiles", ANSWER_WAIT).await?.profiles)
    }

    pub async fn forwards(&self) -> Result<Vec<ForwardStatus>, Error> {
        #[derive(Deserialize)]
        struct Body {
            forwards: Vec<ForwardStatus>,
        }
        Ok(self.call::<Body>("GET", "/api/forwards", ANSWER_WAIT).await?.forwards)
    }

    /// Die Antwort kommt erst, wenn das Profil schon läuft: Wer sie braucht, prüft vorher `same_version`.
    pub async fn start_profile(&self, id: &str) -> Result<Started, Error> {
        self.call("POST", &format!("/api/profiles/{id}/start"), ACTION_WAIT).await
    }

    pub async fn stop_profile(&self, id: &str) -> Result<(), Error> {
        self.post(&format!("/api/profiles/{id}/stop"), ACTION_WAIT).await
    }

    /// Die Antwort kommt erst, wenn Forwards und Umleitung schon stehen: vorher `same_version` prüfen.
    pub async fn prepare_local(&self, id: &str) -> Result<Run, Error> {
        self.call("POST", &format!("/api/local/{id}/prepare"), ACTION_WAIT).await
    }

    pub async fn stop_local(&self, id: &str) -> Result<(), Error> {
        self.post(&format!("/api/local/{id}/stop"), ACTION_WAIT).await
    }

    /// Bittet ocdeck, sich zu beenden. Es antwortet vorher; beendet ist es erst, wenn `alive` nicht mehr gilt.
    pub async fn quit(&self) -> Result<(), Error> {
        self.post("/api/quit", ANSWER_WAIT).await
    }

    /// Fehler, wenn ocdeck in einer anderen Version läuft: Deren Antworten passen vielleicht nicht in
    /// die Typen dieses Programms, und bei einer Aktion zeigte sich das erst, wenn sie ausgeführt ist.
    pub fn same_version(&self) -> Result<(), Error> {
        let running = match self.version.as_deref() {
            Some(VERSION) => return Ok(()),
            Some(other) => format!("ocdeck {other}"),
            None => "eine ältere Version von ocdeck".to_string(),
        };
        Err(Error::invalid(format!(
            "Im Hintergrund läuft {running}, dieses Programm ist {VERSION}. `ocdeck quit` beendet es samt seinen Forwards; danach startet der nächste Befehl diese Version."
        )))
    }

    /// Eine Anfrage, aus deren Antwort der Aufrufer nichts braucht.
    async fn post(&self, path: &str, wait: Duration) -> Result<(), Error> {
        self.call::<IgnoredAny>("POST", path, wait).await.map(drop)
    }

    /// Eine Anfrage, bei der alles außer Status 200 ein Fehler ist, mit dem Fehler von ocdeck.
    async fn call<T: DeserializeOwned>(&self, method: &str, path: &str, wait: Duration) -> Result<T, Error> {
        #[derive(Deserialize)]
        struct Failed {
            error: Error,
        }
        let (status, body) = self.request(method, path, wait).await?;
        if status == 200 {
            serde_json::from_str(&body).map_err(|e| match self.same_version() {
                Err(other) => other,
                // Auch ein Build derselben Version kann eine andere Schnittstelle haben.
                Ok(()) => Error::other(format!("Unerwartete Antwort von ocdeck ({e}). Läuft noch eine andere Version? Dann hilft `ocdeck quit`.")),
            })
        } else {
            Err(serde_json::from_str::<Failed>(&body).map_or_else(|_| unexpected(), |f| f.error))
        }
    }

    /// Eine Anfrage ohne Körper an die lokale Schnittstelle. Liefert Statuscode und Antwort.
    async fn request(&self, method: &str, path: &str, wait: Duration) -> Result<(u16, String), Error> {
        http::request(self.port, method, path, &[("x-ocdeck-token", &self.token)], None, wait)
            .await
            .map_err(|e| Error::io(format!("ocdeck auf Port {} antwortet nicht: {e}", self.port)))
    }
}

fn unexpected() -> Error {
    Error::other("Unerwartete Antwort von ocdeck")
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::*;

    /// Liest eine Antwort von ocdeck; zurückgeschrieben muss sie wieder genau so aussehen.
    fn received<T: Serialize + DeserializeOwned>(sent: Value) -> T {
        let read: T = serde_json::from_value(sent.clone()).unwrap();
        assert_eq!(serde_json::to_value(&read).unwrap(), sent);
        read
    }

    #[test]
    fn the_client_reads_the_answers_of_ocdeck_without_loss() {
        let local: ForwardStatus = received(json!({
            "profile_id": "local", "forward_id": "redirect", "state": "port_busy",
            "detail": "Port 8080 ist belegt.", "pod": null, "since_ms": 5, "restarts": 0,
        }));
        assert_eq!(local.key, Key::new(Owner::Local, "redirect"));
        let profile: ForwardStatus = received(json!({
            "profile_id": "0a1b2c3d4e5f", "forward_id": "f1", "state": "active",
            "detail": null, "pod": "api-7c9d-x2kqp", "since_ms": 7, "restarts": 2,
        }));
        assert_eq!(profile.key.owner, Owner::Profile("0a1b2c3d4e5f".into()));

        let started: Started = received(json!({
            "id": "0a1b2c3d4e5f", "name": "SIT", "context": "dev", "namespace": "payments-dev", "properties_file": "~/app.properties",
            "forwards": [{"id": "f1", "target": "deploy/x", "host": "10.0.0.1", "remote_port": 1521, "local_port": 11521, "property": ""}],
            "properties": "", "needs_cluster": false, "written": "/home/du/app.properties",
        }));
        assert_eq!((started.profile.profile.forwards[0].host.as_str(), started.warning), ("10.0.0.1", None));

        let link = json!({"namespace": "shop", "service": "kafka-headless", "port": 9092, "local_port": 19092, "pod": "kafka-0"});
        let run: Run = received(json!({
            "id": "orders-api", "context": "dev", "namespace": "shop", "target": "deployment/orders-api",
            "env_file": "/home/du/.config/ocdeck/local/orders-api.env",
            "links": [{"namespace": "shop", "service": "postgres", "port": 5432, "local_port": 15432, "forward_id": "l1"}],
            "hosts": [{"host": "kafka-0.kafka-headless.shop.svc", "port": 9092, "link": link}],
            "redirect": {
                "phase": "waiting", "ports": [[8080, 18080]], "stopped_only": false, "forward_id": "r1", "user": "anna",
                "since_ms": 1, "app_seen_ms": null, "served": 0, "gone_after_secs": 600, "returning_ms": null,
            },
        }));
        assert_eq!(run.workload.target(), "deployment/orders-api");

        let missing: Error = received(json!({"kind": "missing", "message": "Profil unbekannt."}));
        assert_eq!(missing.kind, crate::ErrorKind::Missing);
        let newer: Error = serde_json::from_value(json!({"kind": "erst_spaeter", "message": "x"})).unwrap();
        assert_eq!(newer.kind, crate::ErrorKind::Other);
    }

    #[test]
    fn another_version_is_named_with_the_way_out() {
        let rt = |version: Option<&str>| Runtime { port: 1, token: "t".into(), pid: 1, version: version.map(str::to_string) };
        assert!(rt(Some(VERSION)).same_version().is_ok());
        let older = rt(None).same_version().unwrap_err().to_string();
        assert!(older.starts_with("Im Hintergrund läuft eine ältere Version von ocdeck, dieses Programm ist") && older.contains("`ocdeck quit`"), "{older}");
        let other = rt(Some("0.1.0")).same_version().unwrap_err().to_string();
        assert!(other.starts_with("Im Hintergrund läuft ocdeck 0.1.0,"), "{other}");
    }
}
