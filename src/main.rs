//! ocdeck: lokale Oberfläche für `oc`.

mod cluster;
mod events;
mod forward;
mod oc;
mod profiles;
mod server;

use std::{collections::HashMap, net::SocketAddr, path::PathBuf, process::ExitCode, sync::Arc, sync::Mutex};

use clap::Parser;
use tokio::{net::TcpListener, sync::broadcast};

#[derive(Parser)]
#[command(version, about = "Lokale Oberfläche für oc: Namespaces, Pods und Port-Forward-Profile")]
struct Cli {
    /// Port der lokalen Oberfläche (0 wählt einen freien).
    #[arg(long, env = "OCDECK_PORT", default_value_t = 4780)]
    port: u16,
    /// Den Browser nicht automatisch öffnen.
    #[arg(long)]
    no_open: bool,
    /// Pfad zu `oc`, falls es nicht im PATH liegt.
    #[arg(long, env = "OCDECK_OC", default_value = "oc")]
    oc: String,
    /// Ordner für die gespeicherten Profile.
    #[arg(long, env = "OCDECK_CONFIG_DIR")]
    config_dir: Option<PathBuf>,
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("ocdeck: {message}");
            ExitCode::FAILURE
        }
    }
}

async fn run(cli: Cli) -> Result<(), String> {
    let config_dir = cli
        .config_dir
        .or_else(|| dirs::config_dir().map(|d| d.join("ocdeck")))
        .ok_or("Kein Ordner für die Einstellungen gefunden. Bitte --config-dir angeben.")?;
    let store = profiles::Store::load(&config_dir)?;

    let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], cli.port))).await.map_err(|e| {
        if e.kind() == std::io::ErrorKind::AddrInUse {
            format!("Port {} ist belegt. Läuft ocdeck schon? Sonst mit --port einen anderen wählen.", cli.port)
        } else {
            format!("Port {} lässt sich nicht öffnen: {e}", cli.port)
        }
    })?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();

    // Fester Wert nur für automatische Tests; sonst bei jedem Start neu.
    let token = std::env::var("OCDECK_TOKEN")
        .ok()
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| format!("{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple()));

    let (events, _) = broadcast::channel(512);
    let oc = Arc::new(oc::Oc::new(cli.oc, events.clone()));
    let app = Arc::new(server::App {
        forwards: forward::ForwardManager::new(oc.clone(), events.clone()),
        oc,
        store,
        events,
        token: token.clone(),
        port,
        config_dir: config_dir.display().to_string(),
        openshift: Mutex::new(HashMap::new()),
    });

    let url = format!("http://127.0.0.1:{port}/#t={token}");
    println!("ocdeck läuft: {url}");
    println!("Profile liegen in {}", config_dir.display());
    if !cli.no_open {
        if let Err(e) = open::that_detached(&url) {
            eprintln!("Der Browser ließ sich nicht öffnen ({e}). Bitte den Link oben selbst öffnen.");
        }
    }

    // Kein "graceful shutdown" des Servers: Die Ereignis-Verbindung der Oberfläche bleibt
    // dauerhaft offen und würde das Beenden aufhalten.
    let router = server::router(app.clone());
    tokio::select! {
        served = async { axum::serve(listener, router).await } => served.map_err(|e| e.to_string()),
        _ = shutdown_signal() => {
            // Keine verwaisten port-forward-Prozesse hinterlassen.
            app.forwards.stop_all().await;
            Ok(())
        }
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
    #[cfg(not(unix))]
    ctrl_c.await;
}
