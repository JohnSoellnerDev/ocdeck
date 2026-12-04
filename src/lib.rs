//! ocdeck als Bibliothek: der Kern, den das Programm und die Fenster-Hülle gemeinsam nutzen.

pub mod actuator;
pub mod cluster;
pub mod debug;
pub mod diagnose;
pub mod events;
pub mod files;
pub mod forward;
pub mod hosts;
pub mod intellij;
pub mod local;
pub mod localrun;
pub mod logs;
pub mod notify;
pub mod oc;
pub mod profiles;
pub mod props;
pub mod relay;
pub mod runtime;
pub mod server;
pub mod settings;
pub mod shell;
pub mod takeover;
pub mod watch;

use std::{
    collections::HashMap,
    net::SocketAddr,
    path::PathBuf,
    sync::{Arc, Mutex},
};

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

/// Standardordner: der Einstellungsordner des Systems, Unterordner `ocdeck`.
pub fn default_config_dir() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("ocdeck"))
}

/// Ein laufendes ocdeck.
pub struct Instance {
    pub app: Arc<server::App>,
    /// Start-Link für die Oberfläche, mit Token.
    pub url: String,
    config_dir: PathBuf,
    serve: JoinHandle<Result<(), String>>,
}

/// Lädt Profile und Einstellungen, öffnet die lokale Schnittstelle und setzt die zuletzt
/// laufenden Forwards fort.
pub async fn launch(options: Options) -> Result<Instance, String> {
    let store = profiles::Store::load(&options.config_dir)?;
    let settings = settings::SettingsStore::load(&options.config_dir)?;

    let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], options.port))).await.map_err(|e| {
        if e.kind() == std::io::ErrorKind::AddrInUse {
            format!("Port {} ist belegt. Mit --port einen anderen wählen.", options.port)
        } else {
            format!("Port {} lässt sich nicht öffnen: {e}", options.port)
        }
    })?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();

    // Fester Wert nur für automatische Tests; sonst bei jedem Start neu.
    let token = std::env::var("OCDECK_TOKEN")
        .ok()
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| format!("{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple()));

    let (events, _) = broadcast::channel(512);
    let oc = Arc::new(oc::Oc::new(options.oc, events.clone()));
    let app = Arc::new(server::App {
        forwards: forward::ForwardManager::new(oc.clone(), events.clone()),
        debug: debug::Sessions::new(events.clone()),
        local: localrun::Runs::default(),
        oc,
        store,
        settings,
        events,
        token: token.clone(),
        port,
        config_dir: options.config_dir.display().to_string(),
        openshift: Mutex::new(HashMap::new()),
        quit: Notify::new(),
        downloads: Default::default(),
        actuators: Mutex::new(HashMap::new()),
    });

    let remembered = app.settings.get();
    if remembered.restore {
        for (profile_id, forward_id) in &remembered.running {
            let Some(profile) = app.store.get(profile_id) else { continue };
            if let Some(forward) = profile.forwards.iter().find(|f| &f.id == forward_id) {
                app.forwards.start(&profile, forward);
            }
        }
    }
    // Räumt Einträge weg, deren Profile es nicht mehr gibt.
    app.remember_running();

    let runtime = runtime::Runtime { port, token, pid: std::process::id() };
    runtime::write(&options.config_dir, &runtime)?;
    watch::forward_alerts(app.clone());
    watch::crash_watch(app.clone());

    let router = server::router(app.clone());
    let serve = tokio::spawn(async move { axum::serve(listener, router).await.map_err(|e| e.to_string()) });
    Ok(Instance { app, url: runtime.url(), config_dir: options.config_dir, serve })
}

impl Instance {
    /// Kehrt zurück, wenn ocdeck sich beenden soll: durch ein Signal, `ocdeck quit` oder einen Fehler der Schnittstelle.
    pub async fn until_shutdown(&mut self) -> Result<(), String> {
        tokio::select! {
            served = &mut self.serve => served.map_err(|e| e.to_string())?,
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
        runtime::remove(&self.config_dir, std::process::id());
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
