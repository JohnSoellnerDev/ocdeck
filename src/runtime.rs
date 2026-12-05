//! Wie die Befehlszeile ein schon laufendes ocdeck findet und anspricht.
//!
//! Beim Start schreibt ocdeck Port und Token in `runtime.json` im Einstellungsordner
//! (nur für den eigenen Nutzer lesbar). Alle Befehle und die Tauri-Hülle lesen sie.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};

use crate::Error;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Runtime {
    pub port: u16,
    pub token: String,
    pub pid: u32,
}

impl Runtime {
    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}/#t={}", self.port, self.token)
    }
}

fn file(dir: &Path) -> PathBuf {
    dir.join("runtime.json")
}

pub fn write(dir: &Path, runtime: &Runtime) -> Result<(), Error> {
    let path = file(dir);
    let err = |e: io::Error| Error::io(format!("{} lässt sich nicht schreiben: {e}", path.display()));
    fs::create_dir_all(dir).map_err(err)?;
    let text = serde_json::to_string(runtime).map_err(|e| Error::io(e.to_string()))?;
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    // Auf Windows liegt der Ordner unter %APPDATA%, das nur der eigene Nutzer lesen darf.
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    use std::io::Write;
    options.open(&path).and_then(|mut f| f.write_all(text.as_bytes())).map_err(err)
}

pub fn read(dir: &Path) -> Option<Runtime> {
    serde_json::from_str(&fs::read_to_string(file(dir)).ok()?).ok()
}

/// Entfernt die Datei, aber nur wenn sie zu diesem Prozess gehört.
pub fn remove(dir: &Path, pid: u32) {
    if read(dir).is_some_and(|r| r.pid == pid) {
        let _ = fs::remove_file(file(dir));
    }
}

/// Eine Anfrage ohne Körper an die lokale Schnittstelle. Liefert Statuscode und JSON-Antwort.
pub async fn request(rt: &Runtime, method: &str, path: &str) -> Result<(u16, Value), Error> {
    let err = |e: io::Error| Error::io(format!("ocdeck auf Port {} antwortet nicht: {e}", rt.port));
    let mut stream = TcpStream::connect(("127.0.0.1", rt.port)).await.map_err(err)?;
    let head = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nx-ocdeck-token: {}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
        rt.port, rt.token
    );
    stream.write_all(head.as_bytes()).await.map_err(err)?;
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.map_err(err)?;
    let text = String::from_utf8_lossy(&raw);
    let unexpected = || Error::other("Unerwartete Antwort von ocdeck");
    let (head, payload) = text.split_once("\r\n\r\n").ok_or_else(unexpected)?;
    let status = head.split_whitespace().nth(1).and_then(|s| s.parse().ok()).ok_or_else(unexpected)?;
    Ok((status, serde_json::from_str(payload).unwrap_or(Value::Null)))
}

/// Läuft unter diesen Angaben wirklich ein ocdeck?
pub async fn alive(rt: &Runtime) -> bool {
    matches!(request(rt, "GET", "/api/session").await, Ok((200, _)))
}
