//! Der Fehlertyp des Kerns. Die Art nennt die Ursache; daran erkennt die Oberfläche, was zu tun ist
//! (etwa neu anmelden).

use std::fmt;

use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    /// `oc` wurde nicht gefunden oder ließ sich nicht starten.
    NotInstalled,
    /// Anmeldung fehlt oder ist abgelaufen.
    Unauthorized,
    /// Angemeldet, aber ohne Recht für diese Abfrage.
    Forbidden,
    /// Cluster nicht erreichbar (VPN, DNS, Zeitüberschreitung).
    Unreachable,
    /// Der Cluster kennt diesen Ressourcentyp nicht (z. B. Projekte außerhalb von OpenShift).
    UnknownResource,
    NotFound,
    /// Es gibt gerade keinen bereiten Pod hinter dem Ziel.
    NoPod,
    /// Im Container gibt es schon etwas unter dem Namen, oder es wurde inzwischen geändert.
    Conflict,
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Error {
    pub kind: ErrorKind,
    pub message: String,
}

impl Error {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self { kind, message: message.into() }
    }

    pub fn other(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Other, message)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}
