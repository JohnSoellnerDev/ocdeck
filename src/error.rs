//! Der Fehlertyp des Kerns. Die Art nennt die Ursache: Daran erkennt die Oberfläche, was zu tun ist
//! (etwa neu anmelden), und daraus folgt der Status der HTTP-Antwort.

use std::fmt;

use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

/// Auch der Client in `runtime` liest sie: Die Befehlszeile bekommt dieselbe Art wie die Oberfläche.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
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
    /// Das gibt es im Cluster oder im Container nicht (mehr).
    NotFound,
    /// Es gibt gerade keinen bereiten Pod hinter dem Ziel.
    NoPod,
    /// Im Container gibt es schon etwas unter dem Namen, oder es wurde inzwischen geändert.
    Conflict,
    /// Die Angaben sind ungültig, oder es geht gerade nicht (etwa Debuggen während einer Umleitung).
    Invalid,
    /// Ohne das Start-Token von ocdeck.
    Token,
    /// Der Cluster ist schreibgeschützt.
    Protected,
    /// Ein Profil, ein Forward, ein lokaler Start oder ein Pfad, den ocdeck nicht kennt.
    Missing,
    /// Auf diesem Rechner ging etwas schief: Dateien, Ports, der Browser.
    Io,
    /// Eine andere Ursache, etwa eine unerwartete Antwort von `oc`, vom Cluster oder aus dem Pod.
    /// Auch jede Art, die erst ein neueres ocdeck kennt; dafür muss sie für serde die letzte Variante sein.
    #[serde(other)]
    Other,
}

impl ErrorKind {
    pub fn status(self) -> StatusCode {
        match self {
            ErrorKind::Invalid => StatusCode::BAD_REQUEST,
            ErrorKind::Token => StatusCode::UNAUTHORIZED,
            ErrorKind::Protected => StatusCode::FORBIDDEN,
            ErrorKind::Missing => StatusCode::NOT_FOUND,
            ErrorKind::Conflict => StatusCode::CONFLICT,
            ErrorKind::Io => StatusCode::INTERNAL_SERVER_ERROR,
            // Die Anfrage war in Ordnung; gescheitert ist es dahinter, bei `oc` oder im Cluster.
            ErrorKind::NotInstalled
            | ErrorKind::Unauthorized
            | ErrorKind::Forbidden
            | ErrorKind::Unreachable
            | ErrorKind::UnknownResource
            | ErrorKind::NotFound
            | ErrorKind::NoPod
            | ErrorKind::Other => StatusCode::BAD_GATEWAY,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Error {
    pub kind: ErrorKind,
    pub message: String,
}

impl Error {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self { kind, message: message.into() }
    }

    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Invalid, message)
    }

    pub fn missing(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Missing, message)
    }

    pub fn io(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Io, message)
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

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        (self.kind.status(), Json(json!({ "error": self }))).into_response()
    }
}

/// Für Angaben aus Anfragen und Dateien: `value`, wenn `valid` ihn annimmt, sonst ein Fehler, der mit
/// `problem` sagt, welche Angabe nicht passt.
pub fn checked<'a>(value: &'a str, valid: fn(&str) -> bool, problem: &str) -> Result<&'a str, Error> {
    if valid(value) {
        Ok(value)
    } else {
        Err(Error::invalid(problem))
    }
}
