//! The core's error type. The kind names the cause. The UI uses it to tell what to do (for example
//! log in again), and the status of the HTTP response follows from it.

use std::fmt;

use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

/// The client in `runtime` reads it too, so the command line gets the same kind as the UI.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    /// `oc` was not found or would not start.
    NotInstalled,
    /// Not logged in, or the login expired.
    Unauthorized,
    /// Logged in, but without the right for this request.
    Forbidden,
    /// The cluster can't be reached (VPN, DNS, timeout).
    Unreachable,
    /// The cluster doesn't know this resource type (for example projects outside OpenShift).
    UnknownResource,
    /// It doesn't exist (any more) in the cluster or in the container.
    NotFound,
    /// There is no ready pod behind the target right now.
    NoPod,
    /// Something with that name already exists in the container, or it changed in the meantime.
    Conflict,
    /// The input is invalid, or it can't be done right now (for example debugging during a redirect).
    Invalid,
    /// Without ocdeck's start token.
    Token,
    /// The cluster is read-only.
    Protected,
    /// A profile, forward, local run or path that ocdeck doesn't know.
    Missing,
    /// Something went wrong on this machine, with files, ports or the browser.
    Io,
    /// Another cause, for example an unexpected answer from `oc`, the cluster or the pod.
    /// Also every kind that only a newer ocdeck knows. For that it must be the last variant for serde.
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
            // The request was fine. It failed behind it, in `oc` or in the cluster.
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

/// For input from requests and files. Returns `value` if `valid` accepts it, otherwise an error that
/// uses `problem` to say which input doesn't fit.
pub fn checked<'a>(value: &'a str, valid: fn(&str) -> bool, problem: &str) -> Result<&'a str, Error> {
    if valid(value) {
        Ok(value)
    } else {
        Err(Error::invalid(problem))
    }
}
