//! Wie die Befehlszeile und die Fenster-Hülle ein schon laufendes ocdeck finden und ansprechen.
//!
//! Beim Start schreibt ocdeck Port, Token und Version in `runtime.json` im Einstellungsordner (nur
//! für den eigenen Nutzer lesbar). Wer sie liest, spricht ocdeck über dieselbe Schnittstelle an wie
//! die Oberfläche und bekommt dieselben Antworten; lesen will der Client nur die derselben Version.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use serde::{
    de::{DeserializeOwned, IgnoredAny},
    Deserialize, Serialize,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};

pub use crate::{
    forward::{ForwardStatus, FwState, Key, Owner},
    localrun::{LinkState, Run},
    profiles::{Profile, Started},
};
use crate::{disk, Error};

/// Ein laufendes ocdeck, wie es in `runtime.json` steht.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Runtime {
    pub port: u16,
    pub token: String,
    pub pid: u32,
    /// Leer, wenn ein älteres ocdeck die Datei schrieb.
    #[serde(default)]
    pub version: String,
}

/// Die Version dieses Programms, wie sie ein ocdeck beim Start in `runtime.json` schreibt.
pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");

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
        self.request("GET", "/api/session").await.is_ok_and(|(status, _)| status == 200)
    }

    pub async fn profiles(&self) -> Result<Vec<Profile>, Error> {
        #[derive(Deserialize)]
        struct Body {
            profiles: Vec<Profile>,
        }
        Ok(self.call::<Body>("GET", "/api/profiles").await?.profiles)
    }

    pub async fn forwards(&self) -> Result<Vec<ForwardStatus>, Error> {
        #[derive(Deserialize)]
        struct Body {
            forwards: Vec<ForwardStatus>,
        }
        Ok(self.call::<Body>("GET", "/api/forwards").await?.forwards)
    }

    pub async fn start_profile(&self, id: &str) -> Result<Started, Error> {
        self.call("POST", &format!("/api/profiles/{id}/start")).await
    }

    pub async fn stop_profile(&self, id: &str) -> Result<(), Error> {
        self.post(&format!("/api/profiles/{id}/stop")).await
    }

    pub async fn prepare_local(&self, id: &str) -> Result<Run, Error> {
        self.call("POST", &format!("/api/local/{id}/prepare")).await
    }

    pub async fn stop_local(&self, id: &str) -> Result<(), Error> {
        self.post(&format!("/api/local/{id}/stop")).await
    }

    /// Bittet ocdeck, sich zu beenden. Es antwortet vorher; beendet ist es erst, wenn `alive` nicht mehr gilt.
    pub async fn quit(&self) -> Result<(), Error> {
        self.post("/api/quit").await
    }

    /// Eine Anfrage, aus deren Antwort der Aufrufer nichts braucht. Sie geht auch an eine andere
    /// Version, damit sich die beenden lässt.
    async fn post(&self, path: &str) -> Result<(), Error> {
        self.send::<IgnoredAny>("POST", path).await.map(drop)
    }

    /// Eine Anfrage, deren Antwort der Aufrufer liest.
    async fn call<T: DeserializeOwned>(&self, method: &str, path: &str) -> Result<T, Error> {
        // Die Antwort einer anderen Version passt vielleicht nicht in die Typen dieses Programms, und
        // das zeigte sich erst, wenn ocdeck die Aktion schon ausgeführt hat.
        if self.version != VERSION {
            let running = if self.version.is_empty() { "eine ältere Version von ocdeck".to_string() } else { format!("ocdeck {}", self.version) };
            return Err(Error::invalid(format!(
                "Im Hintergrund läuft {running}, dieses Programm ist {VERSION}. `ocdeck quit` beendet es samt seinen Forwards; danach startet der nächste Befehl diese Version."
            )));
        }
        self.send(method, path).await
    }

    /// Eine Anfrage, bei der alles außer Status 200 ein Fehler ist, mit der Meldung von ocdeck.
    async fn send<T: DeserializeOwned>(&self, method: &str, path: &str) -> Result<T, Error> {
        #[derive(Deserialize)]
        struct Failed {
            error: Message,
        }
        #[derive(Deserialize)]
        struct Message {
            message: String,
        }
        let (status, body) = self.request(method, path).await?;
        if status == 200 {
            serde_json::from_str(&body)
                .map_err(|e| Error::other(format!("Unerwartete Antwort von ocdeck ({e}). Läuft noch eine andere Version? Dann hilft `ocdeck quit`.")))
        } else {
            Err(serde_json::from_str::<Failed>(&body).map_or_else(|_| unexpected(), |f| Error::other(f.error.message)))
        }
    }

    /// Eine Anfrage ohne Körper an die lokale Schnittstelle. Liefert Statuscode und Antwort.
    async fn request(&self, method: &str, path: &str) -> Result<(u16, String), Error> {
        let err = |e: io::Error| Error::io(format!("ocdeck auf Port {} antwortet nicht: {e}", self.port));
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).await.map_err(err)?;
        let head = format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nx-ocdeck-token: {}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
            self.port, self.token
        );
        stream.write_all(head.as_bytes()).await.map_err(err)?;
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).await.map_err(err)?;
        let text = String::from_utf8_lossy(&raw);
        let (head, body) = text.split_once("\r\n\r\n").ok_or_else(unexpected)?;
        let status = head.split_whitespace().nth(1).and_then(|s| s.parse().ok()).ok_or_else(unexpected)?;
        Ok((status, body.to_string()))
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
    }

    #[tokio::test]
    async fn the_client_asks_another_version_nothing_it_has_to_read() {
        // Auf Port 0 antwortet niemand: Ginge die Anfrage hinaus, käme „antwortet nicht“ zurück.
        let rt = |version: &str| Runtime { port: 0, token: "t".into(), pid: 1, version: version.into() };
        let older = rt("").start_profile("p1").await.err().unwrap().to_string();
        assert!(older.starts_with("Im Hintergrund läuft eine ältere Version von ocdeck, dieses Programm ist") && older.contains("`ocdeck quit`"), "{older}");
        let other = rt("0.1.0").profiles().await.unwrap_err().to_string();
        assert!(other.starts_with("Im Hintergrund läuft ocdeck 0.1.0,"), "{other}");
        // Was nichts liest, geht auch an eine andere Version, damit sie sich beenden lässt.
        assert!(rt("0.1.0").quit().await.unwrap_err().to_string().contains("antwortet nicht"));
    }
}
