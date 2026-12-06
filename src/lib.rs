//! ocdeck als Bibliothek: der Kern, den das Programm und die Fenster-Hülle gemeinsam nutzen.

mod actuator;
mod app;
mod cluster;
mod debug;
mod disk;
mod error;
mod events;
mod files;
mod forward;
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
    /// Port der lokalen Oberfläche (0 wählt einen freien).
    pub port: u16,
    /// Pfad oder Name von `oc`.
    pub oc: String,
    /// Ordner für Profile, Einstellungen und die Laufzeit-Datei.
    pub config_dir: PathBuf,
}

impl Options {
    pub const DEFAULT_PORT: u16 = 4780;
    pub const DEFAULT_OC: &'static str = "oc";
    // Die Umgebungsvariablen, aus denen `from_env` liest; die Befehlszeile nimmt sie für ihre Schalter.
    pub const PORT_VAR: &'static str = "OCDECK_PORT";
    pub const OC_VAR: &'static str = "OCDECK_OC";
    pub const CONFIG_DIR_VAR: &'static str = "OCDECK_CONFIG_DIR";

    /// Ohne Befehlszeile, wie in der Fenster-Hülle: die Werte aus der Umgebung, sonst die Standardwerte.
    pub fn from_env() -> Result<Self, Error> {
        Ok(Self {
            port: std::env::var(Self::PORT_VAR).ok().and_then(|p| p.parse().ok()).unwrap_or(Self::DEFAULT_PORT),
            oc: std::env::var(Self::OC_VAR).unwrap_or_else(|_| Self::DEFAULT_OC.into()),
            config_dir: config_dir(std::env::var_os(Self::CONFIG_DIR_VAR).map(PathBuf::from))?,
        })
    }
}

/// Der angegebene Ordner für Profile und Einstellungen, sonst der des Systems mit Unterordner `ocdeck`.
pub fn config_dir(given: Option<PathBuf>) -> Result<PathBuf, Error> {
    given
        .or_else(|| dirs::config_dir().map(|d| d.join("ocdeck")))
        .ok_or_else(|| Error::io(format!("Kein Ordner für die Einstellungen gefunden. Bitte --config-dir oder {} angeben.", Options::CONFIG_DIR_VAR)))
}

/// Ein laufendes ocdeck.
pub struct Instance {
    app: Arc<app::App>,
    /// Wie Befehlszeile und Oberfläche es erreichen.
    pub runtime: runtime::Runtime,
    serve: JoinHandle<Result<(), Error>>,
}

/// Lädt Profile und Einstellungen, öffnet die lokale Schnittstelle und setzt die zuletzt
/// laufenden Forwards fort.
pub async fn launch(options: &Options) -> Result<Instance, Error> {
    let store = profiles::Store::load(&options.config_dir)?;
    let settings = settings::SettingsStore::load(&options.config_dir)?;

    let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], options.port))).await.map_err(|e| {
        Error::io(if e.kind() == std::io::ErrorKind::AddrInUse {
            format!("Port {} ist belegt. Mit --port einen anderen wählen.", options.port)
        } else {
            format!("Port {} lässt sich nicht öffnen: {e}", options.port)
        })
    })?;
    let port = listener.local_addr().map_err(|e| Error::io(e.to_string()))?.port();

    // Fester Wert nur für automatische Tests; sonst bei jedem Start neu.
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
    // Die gemerkte Liste ist ab jetzt, was wirklich läuft: Forwards, deren Profil oder Forward es
    // nicht mehr gibt, fallen heraus, und ohne `restore` alle.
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
    /// Kehrt zurück, wenn ocdeck sich beenden soll: durch ein Signal, `ocdeck quit` oder einen Fehler der Schnittstelle.
    pub async fn until_shutdown(&mut self) -> Result<(), Error> {
        tokio::select! {
            served = &mut self.serve => served.map_err(|e| Error::io(e.to_string()))?,
            _ = shutdown_signal() => Ok(()),
            _ = self.app.quit.notified() => Ok(()),
        }
    }

    /// Beendet alle Forwards. Die Schnittstelle wird ohne Warten geschlossen: Die
    /// Ereignis-Verbindung der Oberfläche bleibt dauerhaft offen und würde das Beenden aufhalten.
    pub async fn shutdown(self) {
        // Umgeleitete Dienste zuerst zurückholen; ohne ocdeck wären sie für alle unerreichbar.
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
        // SIGHUP kommt, wenn das Terminalfenster geschlossen wird. Auch dann sollen die Forwards enden.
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
        // Schließen des Konsolenfensters und Abmelden sollen die Forwards ebenso beenden wie Strg+C.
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
