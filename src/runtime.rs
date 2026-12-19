//! How the command line and the desktop app find and talk to an ocdeck that already runs.
//!
//! On start, ocdeck writes port, token and version to `runtime.json` in the settings folder (readable
//! only by the user). Whoever reads them talks to ocdeck over the same API as the UI and gets the
//! same answers.

use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use serde::{
    de::{DeserializeOwned, IgnoredAny},
    Deserialize, Serialize,
};

use crate::{disk, http, Error};
pub use crate::{
    forward::{ForwardStatus, FwState, Key, Owner},
    localrun::{LinkState, Run},
    profiles::{Profile, Started},
};

/// A running ocdeck, as `runtime.json` describes it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Runtime {
    pub port: u16,
    pub token: String,
    pub pid: u32,
    /// Older versions don't write it.
    pub version: Option<String>,
}

/// The version of this program, as an ocdeck writes it to `runtime.json` on start.
pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");

/// How long ocdeck may take to answer a query. If another program that doesn't answer listens on
/// the port from an outdated `runtime.json`, the caller gives up after this.
const ANSWER_WAIT: Option<Duration> = Some(Duration::from_secs(5));
/// No time limit. The answer to an action comes only once it is done in the cluster, and if the
/// client closed the connection before that, ocdeck would stop the action halfway. `running` has
/// already checked with `ANSWER_WAIT` that ocdeck answers on the port.
const ACTION_WAIT: Option<Duration> = None;

fn file(dir: &Path) -> PathBuf {
    dir.join("runtime.json")
}

pub(crate) fn write(dir: &Path, runtime: &Runtime) -> Result<(), Error> {
    let text = serde_json::to_vec(runtime).map_err(|e| Error::io(e.to_string()))?;
    disk::write_private(&file(dir), &text)
}

fn read(dir: &Path) -> Option<Runtime> {
    disk::read_json(&file(dir)).ok().flatten()
}

/// Removes the file, but only if it belongs to this process.
pub(crate) fn remove(dir: &Path, pid: u32) {
    if read(dir).is_some_and(|r| r.pid == pid) {
        let _ = fs::remove_file(file(dir));
    }
}

/// The running ocdeck according to `runtime.json`, as long as it still answers.
pub async fn running(dir: &Path) -> Option<Runtime> {
    let rt = read(dir)?;
    rt.alive().await.then_some(rt)
}

impl Runtime {
    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}/#t={}", self.port, self.token)
    }

    /// Does an ocdeck run under these details?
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

    /// The answer comes only once the profile runs. Callers that need it check `same_version` first.
    pub async fn start_profile(&self, id: &str) -> Result<Started, Error> {
        self.call("POST", &format!("/api/profiles/{id}/start"), ACTION_WAIT).await
    }

    pub async fn stop_profile(&self, id: &str) -> Result<(), Error> {
        self.post(&format!("/api/profiles/{id}/stop"), ACTION_WAIT).await
    }

    /// The answer comes only once the forwards and the redirect are up. Check `same_version` first.
    pub async fn prepare_local(&self, id: &str) -> Result<Run, Error> {
        self.call("POST", &format!("/api/local/{id}/prepare"), ACTION_WAIT).await
    }

    pub async fn stop_local(&self, id: &str) -> Result<(), Error> {
        self.post(&format!("/api/local/{id}/stop"), ACTION_WAIT).await
    }

    /// Asks ocdeck to quit. It answers first. It has ended only once `alive` no longer holds.
    pub async fn quit(&self) -> Result<(), Error> {
        self.post("/api/quit", ANSWER_WAIT).await
    }

    /// An error if ocdeck runs in another version. Its answers may not fit the types of this program,
    /// and for an action that would only show after it has run.
    pub fn same_version(&self) -> Result<(), Error> {
        let running = match self.version.as_deref() {
            Some(VERSION) => return Ok(()),
            Some(other) => format!("ocdeck {other}"),
            None => "an older version of ocdeck".to_string(),
        };
        Err(Error::invalid(format!(
            "There is {running} running in the background, and this program is {VERSION}. `ocdeck quit` stops it along with its forwards. The next command then starts this version."
        )))
    }

    /// A request whose answer the caller doesn't need.
    async fn post(&self, path: &str, wait: Option<Duration>) -> Result<(), Error> {
        self.call::<IgnoredAny>("POST", path, wait).await.map(drop)
    }

    /// A request where anything but status 200 is an error, carrying ocdeck's error.
    async fn call<T: DeserializeOwned>(&self, method: &str, path: &str, wait: Option<Duration>) -> Result<T, Error> {
        #[derive(Deserialize)]
        struct Failed {
            error: Error,
        }
        let (status, body) = self.request(method, path, wait).await?;
        if status == 200 {
            serde_json::from_str(&body).map_err(|e| match self.same_version() {
                Err(other) => other,
                // Even a build of the same version can have a different API.
                Ok(()) => Error::other(format!(
                    "Unexpected answer from ocdeck ({e}). Is another version still running? If so, run `ocdeck quit`."
                )),
            })
        } else {
            Err(serde_json::from_str::<Failed>(&body).map_or_else(|_| unexpected(), |f| f.error))
        }
    }

    /// A request without a body to the local API. Returns the status code and the answer.
    async fn request(&self, method: &str, path: &str, wait: Option<Duration>) -> Result<(u16, String), Error> {
        http::request(self.port, method, path, &[("x-ocdeck-token", &self.token)], None, wait)
            .await
            .map_err(|e| Error::io(format!("ocdeck on port {} doesn't answer: {e}", self.port)))
    }
}

fn unexpected() -> Error {
    Error::other("Unexpected answer from ocdeck")
}

#[cfg(test)]
#[path = "../tests/unit/runtime.tests.rs"]
mod tests;
