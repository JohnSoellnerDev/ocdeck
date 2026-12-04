//! ocdeck: lokale Oberfläche für `oc`, dazu Befehle für den Aufruf aus Skripten und der IDE.

use std::{
    path::{Path, PathBuf},
    process::{ExitCode, Stdio},
    time::{Duration, Instant},
};

use clap::{Parser, Subcommand};
use ocdeck::runtime::{self, Runtime};
use serde_json::Value;

#[derive(Parser)]
#[command(
    version,
    about = "Lokale Oberfläche für oc: Namespaces, Pods und Port-Forward-Profile",
    after_help = "© 2026 John Söllner · MIT-Lizenz"
)]
struct Cli {
    /// Port der lokalen Oberfläche (0 wählt einen freien).
    #[arg(long, global = true, env = "OCDECK_PORT", default_value_t = 4780)]
    port: u16,
    /// Den Browser nicht automatisch öffnen.
    #[arg(long, global = true)]
    no_open: bool,
    /// Pfad zu `oc`, falls es nicht im PATH liegt.
    #[arg(long, global = true, env = "OCDECK_OC", default_value = "oc")]
    oc: String,
    /// Ordner für Profile und Einstellungen.
    #[arg(long, global = true, env = "OCDECK_CONFIG_DIR")]
    config_dir: Option<PathBuf>,
    #[command(subcommand)]
    command: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Startet ocdeck im Vordergrund (das geschieht auch ohne Unterbefehl).
    Serve,
    /// Startet ein Profil und wartet, bis alle Forwards stehen. Läuft ocdeck noch nicht, startet es im Hintergrund.
    Up {
        /// Name oder Kennung des Profils.
        profile: String,
        /// Wie viele Sekunden höchstens gewartet wird.
        #[arg(long, default_value_t = 60)]
        timeout: u64,
    },
    /// Stoppt ein Profil.
    Down { profile: String },
    /// Bereitet den lokalen Start eines Dienstes vor; IntelliJ ruft das vor dem Start auf. Holt die
    /// Werte aus dem Cluster in die Env-Datei, öffnet die Forwards und leitet auf Wunsch um.
    Local {
        /// Kennung des lokalen Starts, z. B. `orders-api`.
        id: String,
        /// Beendet den lokalen Start: Umleitung zurück in den Cluster, Forwards zu.
        #[arg(long)]
        stop: bool,
        /// Wie viele Sekunden höchstens auf die Forwards gewartet wird.
        #[arg(long, default_value_t = 60)]
        timeout: u64,
    },
    /// Zeigt Profile und den Zustand ihrer Forwards.
    Status,
    /// Öffnet die Oberfläche des laufenden ocdeck im Browser.
    Open,
    /// Beendet das laufende ocdeck samt seinen Forwards.
    Quit,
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
    let dir = cli
        .config_dir
        .clone()
        .or_else(ocdeck::default_config_dir)
        .ok_or("Kein Ordner für die Einstellungen gefunden. Bitte --config-dir angeben.")?;
    match &cli.command {
        None | Some(Cmd::Serve) => serve(&cli, dir).await,
        Some(Cmd::Up { profile, timeout }) => up(&cli, &dir, profile, Duration::from_secs(*timeout)).await,
        Some(Cmd::Down { profile }) => down(&dir, profile).await,
        Some(Cmd::Local { id, stop, timeout }) => local(&cli, &dir, id, *stop, Duration::from_secs(*timeout)).await,
        Some(Cmd::Status) => status(&dir).await,
        Some(Cmd::Open) => {
            let rt = running(&dir).await.ok_or("ocdeck läuft nicht.")?;
            open::that_detached(rt.url()).map_err(|e| format!("Der Browser ließ sich nicht öffnen: {e}"))
        }
        Some(Cmd::Quit) => quit(&dir).await,
    }
}

/// Das laufende ocdeck, falls es eines gibt.
async fn running(dir: &Path) -> Option<Runtime> {
    let rt = runtime::read(dir)?;
    runtime::alive(&rt).await.then_some(rt)
}

fn show(url: &str, open_browser: bool) {
    if open_browser {
        if let Err(e) = open::that_detached(url) {
            eprintln!("Der Browser ließ sich nicht öffnen ({e}). Bitte den Link oben selbst öffnen.");
        }
    }
}

async fn serve(cli: &Cli, dir: PathBuf) -> Result<(), String> {
    if let Some(rt) = running(&dir).await {
        println!("ocdeck läuft schon: {}", rt.url());
        show(&rt.url(), !cli.no_open);
        return Ok(());
    }
    let mut instance =
        ocdeck::launch(ocdeck::Options { port: cli.port, oc: cli.oc.clone(), config_dir: dir.clone() }).await?;
    println!("ocdeck läuft: {}", instance.url);
    println!("Profile liegen in {}", dir.display());
    show(&instance.url, !cli.no_open);
    let result = instance.until_shutdown().await;
    instance.shutdown().await;
    result
}

/// Liefert das laufende ocdeck oder startet eines im Hintergrund.
async fn ensure_running(cli: &Cli, dir: &Path) -> Result<Runtime, String> {
    if let Some(rt) = running(dir).await {
        return Ok(rt);
    }
    let exe = std::env::current_exe().map_err(|e| format!("Eigener Programmpfad unbekannt: {e}"))?;
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("--no-open")
        .args(["--port", &cli.port.to_string(), "--oc", &cli.oc])
        .arg("--config-dir")
        .arg(dir)
        .arg("serve")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        // Eigene Prozessgruppe: Das Hintergrund-ocdeck soll weiterlaufen, wenn der Aufrufer endet.
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(windows)]
    let spawned = {
        // Eigene Prozessgruppe und eine eigene, unsichtbare Konsole: Das Hintergrund-ocdeck soll
        // weiterlaufen, wenn der Aufrufer endet oder sein Fenster geschlossen wird. Mit
        // DETACHED_PROCESS hätte es gar keine Konsole, dann öffnete jedes `oc`, das es startet, ein Fenster.
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let flags = CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW;
        // Manche Aufrufer (IDEs, CI-Dienste) beenden mit sich alle Prozesse ihres Jobs. Aus dem Job
        // heraus geht es nur, wenn er das erlaubt; sonst Start im Job.
        match cmd.creation_flags(flags | CREATE_BREAKAWAY_FROM_JOB).spawn() {
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => cmd.creation_flags(flags).spawn(),
            other => other,
        }
    };
    #[cfg(not(windows))]
    let spawned = cmd.spawn();
    spawned.map_err(|e| format!("ocdeck ließ sich nicht im Hintergrund starten: {e}"))?;
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(150)).await;
        if let Some(rt) = running(dir).await {
            return Ok(rt);
        }
    }
    Err(format!("ocdeck ist im Hintergrund nicht gestartet. Ist Port {} belegt?", cli.port))
}

/// Eine Anfrage, bei der alles außer Status 200 ein Fehler ist.
async fn call(rt: &Runtime, method: &str, path: &str) -> Result<Value, String> {
    let (status, body) = runtime::request(rt, method, path, None).await?;
    if status == 200 {
        Ok(body)
    } else {
        Err(body.pointer("/error/message").and_then(Value::as_str).unwrap_or("Unerwartete Antwort von ocdeck").to_string())
    }
}

/// Sucht ein Profil nach Kennung oder Name (Groß- und Kleinschreibung egal).
async fn find_profile(rt: &Runtime, wanted: &str) -> Result<Value, String> {
    let body = call(rt, "GET", "/api/profiles").await?;
    let profiles = body.get("profiles").and_then(Value::as_array).cloned().unwrap_or_default();
    let name = |p: &Value| p.get("name").and_then(Value::as_str).unwrap_or_default().to_string();
    profiles
        .iter()
        .find(|p| p.get("id").and_then(Value::as_str) == Some(wanted) || name(p).to_lowercase() == wanted.to_lowercase())
        .cloned()
        .ok_or_else(|| {
            let known: Vec<String> = profiles.iter().map(name).collect();
            if known.is_empty() {
                format!("Es gibt kein Profil „{wanted}“; es ist noch keines angelegt.")
            } else {
                format!("Es gibt kein Profil „{wanted}“. Vorhanden: {}", known.join(", "))
            }
        })
}

fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn label(state: &str) -> &str {
    match state {
        "active" => "aktiv",
        "starting" => "verbindet",
        "reconnecting" => "verbindet neu",
        "port_busy" => "Port belegt",
        "failed" => "fehlgeschlagen",
        _ => "aus",
    }
}

/// Zustand je Forward eines Profils als (Kennung, Zustand, Meldung).
async fn states(rt: &Runtime, profile_id: &str) -> Result<Vec<(String, String, String)>, String> {
    let body = call(rt, "GET", "/api/forwards").await?;
    Ok(body
        .get("forwards")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|f| text(f, "profile_id") == profile_id)
        .map(|f| (text(f, "forward_id").to_string(), text(f, "state").to_string(), text(f, "detail").to_string()))
        .collect())
}

fn print_forwards(profile: &Value, states: &[(String, String, String)]) {
    for f in profile.get("forwards").and_then(Value::as_array).into_iter().flatten() {
        let state = states.iter().find(|s| s.0 == text(f, "id"));
        let (name, detail) = state.map(|s| (s.1.as_str(), s.2.as_str())).unwrap_or(("stopped", ""));
        let note = if detail.is_empty() || name == "active" { String::new() } else { format!(" ({detail})") };
        let remote = f.get("remote_port").and_then(Value::as_u64).unwrap_or(0);
        // Bei einer Adresse außerhalb steht dabei, über welchen Pod es läuft.
        let from = match text(f, "host") {
            "" => format!("{}:{remote}", text(f, "target")),
            host => format!("{host}:{remote} über {}", text(f, "target")),
        };
        println!("  {from} -> localhost:{}  {}{note}", f.get("local_port").and_then(Value::as_u64).unwrap_or(0), label(name));
    }
}

async fn up(cli: &Cli, dir: &Path, wanted: &str, timeout: Duration) -> Result<(), String> {
    let rt = ensure_running(cli, dir).await?;
    let profile = find_profile(&rt, wanted).await?;
    let id = text(&profile, "id").to_string();
    let started = call(&rt, "POST", &format!("/api/profiles/{id}/start")).await?;
    let total = profile.get("forwards").and_then(Value::as_array).map_or(0, Vec::len);
    let deadline = Instant::now() + timeout;
    let last = loop {
        let now = states(&rt, &id).await?;
        let done = now.len() == total && now.iter().all(|s| s.1 == "active");
        let failed = now.iter().any(|s| s.1 == "failed");
        if done || failed || Instant::now() >= deadline {
            break now;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    };
    println!("{}", text(&profile, "name"));
    print_forwards(&profile, &last);
    if !(last.len() == total && last.iter().all(|s| s.1 == "active")) {
        return Err("Nicht alle Forwards stehen.".into());
    }
    if let Some(path) = started.get("written").and_then(Value::as_str) {
        println!("Properties: {path}");
    }
    match started.get("warning").and_then(Value::as_str) {
        Some(warning) => Err(warning.to_string()),
        None => Ok(()),
    }
}

async fn local(cli: &Cli, dir: &Path, id: &str, stop: bool, timeout: Duration) -> Result<(), String> {
    if stop {
        let Some(rt) = running(dir).await else {
            println!("ocdeck läuft nicht, es gibt nichts zu beenden.");
            return Ok(());
        };
        call(&rt, "POST", &format!("/api/local/{id}/stop")).await?;
        println!("{id}: beendet, der Dienst läuft wieder im Cluster.");
        return Ok(());
    }
    let rt = ensure_running(cli, dir).await?;
    let run = call(&rt, "POST", &format!("/api/local/{id}/prepare")).await?;
    let links = run.get("links").and_then(Value::as_array).cloned().unwrap_or_default();
    let wanted: Vec<String> = links.iter().map(|l| text(l, "forward_id").to_string()).collect();
    let deadline = Instant::now() + timeout;
    let last = loop {
        let body = call(&rt, "GET", "/api/forwards").await?;
        let now: Vec<(String, String, String)> = body
            .get("forwards")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|f| text(f, "profile_id") == "local" && wanted.iter().any(|w| w == text(f, "forward_id")))
            .map(|f| (text(f, "forward_id").to_string(), text(f, "state").to_string(), text(f, "detail").to_string()))
            .collect();
        let done = wanted.iter().all(|w| now.iter().any(|s| &s.0 == w && s.1 == "active"));
        let failed = now.iter().any(|s| s.1 == "failed");
        if done || failed || Instant::now() >= deadline {
            break now;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    };
    println!("{} in {}: Start auf diesem Rechner", text(&run, "target"), text(&run, "namespace"));
    println!("  Env-Datei: {}", text(&run, "env_file"));
    for l in &links {
        let state = last.iter().find(|s| s.0 == text(l, "forward_id"));
        let (name, detail) = state.map(|s| (s.1.as_str(), s.2.as_str())).unwrap_or(("stopped", ""));
        let note = if detail.is_empty() || name == "active" { String::new() } else { format!(" ({detail})") };
        let number = |k: &str| l.get(k).and_then(Value::as_u64).unwrap_or(0);
        // Ein Broker von Kafka: der Pod mit seinem Headless-Service.
        let service = match l.get("pod").and_then(Value::as_str) {
            Some(pod) => format!("{pod}.{}", text(l, "service")),
            None => text(l, "service").to_string(),
        };
        println!("  {service}:{} -> localhost:{}  {}{note}", number("port"), number("local_port"), label(name));
    }
    let hosts = run.get("hosts").and_then(Value::as_array).map(Vec::len).unwrap_or(0);
    if hosts > 0 {
        println!("  Kafka behält seine Namen ({hosts}); der Agent in JAVA_TOOL_OPTIONS lässt sie auf ocdeck zeigen.");
    }
    if let Some(r) = run.get("redirect").filter(|r| !r.is_null()) {
        if r.get("stopped_only").and_then(Value::as_bool).unwrap_or(false) {
            println!("  Die Pods im Cluster sind gestoppt. Zurück mit: ocdeck local {id} --stop");
        } else {
            let ports: Vec<String> = r
                .get("ports")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|p| Some(format!("{} -> localhost:{}", p.get(0)?.as_u64()?, p.get(1)?.as_u64()?)))
                .collect();
            println!("  Anfragen aus dem Cluster kommen zu dir, sobald die App antwortet (Port {}).", ports.join(", "));
        }
    }
    if !wanted.iter().all(|w| last.iter().any(|s| &s.0 == w && s.1 == "active")) {
        return Err("Nicht alle Forwards stehen.".into());
    }
    Ok(())
}

async fn down(dir: &Path, wanted: &str) -> Result<(), String> {
    let Some(rt) = running(dir).await else {
        println!("ocdeck läuft nicht, es gibt nichts zu stoppen.");
        return Ok(());
    };
    let profile = find_profile(&rt, wanted).await?;
    call(&rt, "POST", &format!("/api/profiles/{}/stop", text(&profile, "id"))).await?;
    println!("{} gestoppt.", text(&profile, "name"));
    Ok(())
}

async fn status(dir: &Path) -> Result<(), String> {
    let Some(rt) = running(dir).await else {
        println!("ocdeck läuft nicht.");
        return Ok(());
    };
    let body = call(&rt, "GET", "/api/profiles").await?;
    let profiles = body.get("profiles").and_then(Value::as_array).cloned().unwrap_or_default();
    if profiles.is_empty() {
        println!("Noch kein Profil angelegt.");
    }
    for profile in &profiles {
        println!("{}  ({})", text(profile, "name"), text(profile, "namespace"));
        print_forwards(profile, &states(&rt, text(profile, "id")).await?);
    }
    Ok(())
}

async fn quit(dir: &Path) -> Result<(), String> {
    let Some(rt) = running(dir).await else {
        println!("ocdeck läuft nicht.");
        return Ok(());
    };
    call(&rt, "POST", "/api/quit").await?;
    let deadline = Instant::now() + Duration::from_secs(10);
    while runtime::alive(&rt).await {
        if Instant::now() >= deadline {
            return Err("ocdeck hat sich nicht beendet.".into());
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    println!("ocdeck beendet.");
    Ok(())
}
