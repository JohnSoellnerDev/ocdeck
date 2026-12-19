//! ocdeck as a library, the core that the program and the desktop app share.

mod actuator;
mod app;
mod cluster;
mod debug;
mod disk;
mod error;
mod events;
mod files;
mod forward;
#[doc(hidden)]
pub mod fuzz;
mod hosts;
mod http;
mod intellij;
mod kube;
mod local;
mod localrun;
mod logs;
mod notify;
mod oc;
mod ports;
mod profiles;
mod props;
mod rework;
pub mod runtime;
mod server;
mod settings;
mod shell;
#[cfg(test)]
mod strategies;
mod takeover;
mod watch;

pub use error::{Error, ErrorKind};

use std::{net::SocketAddr, path::PathBuf, sync::Arc};

use tokio::{
    net::TcpListener,
    sync::{broadcast, Notify},
    task::JoinHandle,
};

pub struct Options {
    /// Port of the local UI (0 picks a free one).
    pub port: u16,
    /// Path or name of `oc`.
    pub oc: String,
    /// Folder for profiles, settings and the runtime file.
    pub config_dir: PathBuf,
}

impl Options {
    pub const DEFAULT_PORT: u16 = 4780;
    pub const DEFAULT_OC: &'static str = "oc";
    // The environment variables `from_env` reads. The command line uses them for its flags.
    pub const PORT_VAR: &'static str = "OCDECK_PORT";
    pub const OC_VAR: &'static str = "OCDECK_OC";
    pub const CONFIG_DIR_VAR: &'static str = "OCDECK_CONFIG_DIR";

    /// Without a command line, as in the desktop app. Takes the values from the environment, otherwise the defaults.
    pub fn from_env() -> Result<Self, Error> {
        Ok(Self {
            port: std::env::var(Self::PORT_VAR).ok().and_then(|p| p.parse().ok()).unwrap_or(Self::DEFAULT_PORT),
            oc: std::env::var(Self::OC_VAR).unwrap_or_else(|_| Self::DEFAULT_OC.into()),
            config_dir: config_dir(std::env::var_os(Self::CONFIG_DIR_VAR).map(PathBuf::from))?,
        })
    }
}

/// The given folder for profiles and settings, otherwise the system's config folder with the subfolder `ocdeck`.
pub fn config_dir(given: Option<PathBuf>) -> Result<PathBuf, Error> {
    given
        .or_else(|| dirs::config_dir().map(|d| d.join("ocdeck")))
        .ok_or_else(|| Error::io(format!("Found no folder for the settings. Pass --config-dir or set {}.", Options::CONFIG_DIR_VAR)))
}

/// A running ocdeck.
pub struct Instance {
    app: Arc<app::App>,
    /// How the command line and the UI reach it.
    pub runtime: runtime::Runtime,
    serve: JoinHandle<Result<(), Error>>,
}

/// Loads profiles and settings, opens the local API and resumes the forwards that ran
/// last time.
pub async fn launch(options: &Options) -> Result<Instance, Error> {
    let store = profiles::Store::load(&options.config_dir)?;
    let settings = settings::SettingsStore::load(&options.config_dir)?;

    let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], options.port))).await.map_err(|e| {
        Error::io(if e.kind() == std::io::ErrorKind::AddrInUse {
            format!("Port {} is in use. Pick another one with --port.", options.port)
        } else {
            format!("Can't open port {}: {e}", options.port)
        })
    })?;
    let port = listener.local_addr().map_err(|e| Error::io(e.to_string()))?.port();

    // A fixed value only for automated tests. Otherwise new on every start.
    let token = std::env::var("OCDECK_TOKEN")
        .ok()
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| format!("{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple()));

    let (events, _) = broadcast::channel(512);
    let oc = Arc::new(oc::Oc::new(options.oc.clone(), events.clone()));
    let app = Arc::new(app::App {
        forwards: forward::ForwardManager::new(oc.clone(), events.clone()),
        debug: debug::Sessions::new(events.clone()),
        local: localrun::Runs::new(events.clone()),
        oc,
        store,
        settings,
        events,
        token: token.clone(),
        port,
        config_dir: options.config_dir.clone(),
        openshift: Default::default(),
        quit: Notify::new(),
        downloads: Default::default(),
        actuators: Default::default(),
    });

    let remembered = app.settings.get();
    if remembered.prefs.restore {
        for (profile_id, forward_id) in &remembered.running {
            let Ok(profile) = app.store.get(profile_id) else { continue };
            if let Some(forward) = profile.forwards.iter().find(|f| &f.id == forward_id) {
                app.forwards.start(&profile, forward);
            }
        }
    }
    // From now on the remembered list is what runs. Forwards whose profile or forward no
    // longer exists drop out, and without `restore` all of them do.
    app.remember_running();

    let runtime = runtime::Runtime { port, token, pid: std::process::id(), version: Some(runtime::VERSION.into()) };
    runtime::write(&app.config_dir, &runtime)?;
    watch::forward_alerts(app.clone());
    watch::crash_watch(app.clone());

    let router = server::router(app.clone());
    let serve = tokio::spawn(async move { axum::serve(listener, router).await.map_err(|e| Error::io(e.to_string())) });
    Ok(Instance { app, runtime, serve })
}

impl Instance {
    /// Returns when ocdeck should quit, through a signal, `ocdeck quit` or an API error.
    pub async fn until_shutdown(&mut self) -> Result<(), Error> {
        tokio::select! {
            served = &mut self.serve => served.map_err(|e| Error::io(e.to_string()))?,
            _ = shutdown_signal() => Ok(()),
            _ = self.app.quit.notified() => Ok(()),
        }
    }

    /// Stops all forwards. The API closes without waiting, because the UI's event
    /// connection stays open for good and would hold up the shutdown.
    pub async fn shutdown(self) {
        // Bring redirected services back first. Without ocdeck nobody could reach them.
        localrun::shutdown(&self.app).await;
        self.app.forwards.stop_all().await;
        runtime::remove(&self.app.config_dir, std::process::id());
        self.serve.abort();
    }
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        // SIGHUP comes when the terminal window closes. The forwards should end then too.
        match (signal(SignalKind::terminate()), signal(SignalKind::hangup())) {
            (Ok(mut term), Ok(mut hup)) => {
                tokio::select! { _ = ctrl_c => {}, _ = term.recv() => {}, _ = hup.recv() => {} }
            }
            _ => ctrl_c.await,
        }
    }
    #[cfg(windows)]
    {
        use tokio::signal::windows::{ctrl_break, ctrl_close, ctrl_shutdown};
        // Closing the console window and logging off should end the forwards the same as Ctrl+C.
        match (ctrl_close(), ctrl_break(), ctrl_shutdown()) {
            (Ok(mut close), Ok(mut brk), Ok(mut down)) => {
                tokio::select! { _ = ctrl_c => {}, _ = close.recv() => {}, _ = brk.recv() => {}, _ = down.recv() => {} }
            }
            _ => ctrl_c.await,
        }
    }
    #[cfg(not(any(unix, windows)))]
    ctrl_c.await;
}
