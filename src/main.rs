//! ocdeck: lokale Oberfläche für `oc`, dazu Befehle für den Aufruf aus Skripten und der IDE.

use std::{
    path::{Path, PathBuf},
    process::{ExitCode, Stdio},
    time::{Duration, Instant},
};

use clap::{Parser, Subcommand};
use ocdeck::{
    runtime::{self, ForwardStatus, FwState, Key, LinkState, Profile, Runtime},
    Error, Options,
};

#[derive(Parser)]
#[command(
    version,
    about = "Lokale Oberfläche für oc: Namespaces, Pods und Port-Forward-Profile",
    after_help = "© 2026 John Söllner · MIT-Lizenz"
)]
struct Cli {
    /// Port der lokalen Oberfläche (0 wählt einen freien).
    #[arg(long, global = true, env = Options::PORT_VAR, default_value_t = Options::DEFAULT_PORT)]
    port: u16,
    /// Den Browser nicht automatisch öffnen.
    #[arg(long, global = true)]
    no_open: bool,
    /// Pfad zu `oc`, falls es nicht im PATH liegt.
    #[arg(long, global = true, env = Options::OC_VAR, default_value = Options::DEFAULT_OC)]
    oc: String,
    /// Ordner für Profile und Einstellungen.
    #[arg(long, global = true, env = Options::CONFIG_DIR_VAR)]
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
        Err(e) => {
            eprintln!("ocdeck: {e}");
            ExitCode::FAILURE
        }
    }
}

async fn run(cli: Cli) -> Result<(), Error> {
    let options = Options { port: cli.port, oc: cli.oc, config_dir: ocdeck::config_dir(cli.config_dir)? };
    let dir = &options.config_dir;
    match cli.command {
        None | Some(Cmd::Serve) => serve(&options, !cli.no_open).await,
        Some(Cmd::Up { profile, timeout }) => up(&options, &profile, Duration::from_secs(timeout)).await,
        Some(Cmd::Down { profile }) => down(dir, &profile).await,
        Some(Cmd::Local { id, stop, timeout }) => local(&options, &id, stop, Duration::from_secs(timeout)).await,
        Some(Cmd::Status) => status(dir).await,
        Some(Cmd::Open) => {
            let rt = runtime::running(dir).await.ok_or_else(|| Error::invalid("ocdeck läuft nicht."))?;
            open::that_detached(rt.url()).map_err(|e| Error::io(format!("Der Browser ließ sich nicht öffnen: {e}")))
        }
        Some(Cmd::Quit) => quit(dir).await,
    }
}

fn show(url: &str, open_browser: bool) {
    if open_browser {
        if let Err(e) = open::that_detached(url) {
            eprintln!("Der Browser ließ sich nicht öffnen ({e}). Bitte den Link oben selbst öffnen.");
        }
    }
}

async fn serve(options: &Options, open_browser: bool) -> Result<(), Error> {
    if let Some(rt) = runtime::running(&options.config_dir).await {
        println!("ocdeck läuft schon: {}", rt.url());
        show(&rt.url(), open_browser);
        return Ok(());
    }
    let mut instance = ocdeck::launch(options).await?;
    let url = instance.runtime.url();
    println!("ocdeck läuft: {url}");
    println!("Profile liegen in {}", options.config_dir.display());
    show(&url, open_browser);
    let result = instance.until_shutdown().await;
    instance.shutdown().await;
    result
}

/// Liefert das laufende ocdeck oder startet eines im Hintergrund. Ein ocdeck anderer Version lehnt
/// es ab: `up` und `local` lösen etwas aus und lesen die Antwort erst danach.
async fn ensure_running(options: &Options) -> Result<Runtime, Error> {
    let dir = &options.config_dir;
    if let Some(rt) = runtime::running(dir).await {
        rt.same_version()?;
        return Ok(rt);
    }
    let exe = std::env::current_exe().map_err(|e| Error::io(format!("Eigener Programmpfad unbekannt: {e}")))?;
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("--no-open")
        .args(["--port", &options.port.to_string(), "--oc", &options.oc])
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
    spawned.map_err(|e| Error::io(format!("ocdeck ließ sich nicht im Hintergrund starten: {e}")))?;
    let started = async {
        loop {
            tokio::time::sleep(Duration::from_millis(150)).await;
            if let Some(rt) = runtime::running(dir).await {
                return rt;
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(15), started)
        .await
        .map_err(|_| Error::io(format!("ocdeck ist im Hintergrund nicht gestartet. Ist Port {} belegt?", options.port)))
}

/// Sucht ein Profil nach Kennung oder Name (Groß- und Kleinschreibung egal).
async fn find_profile(rt: &Runtime, wanted: &str) -> Result<Profile, Error> {
    let profiles = rt.profiles().await?;
    if let Some(profile) = profiles.iter().find(|p| p.id == wanted || p.name.to_lowercase() == wanted.to_lowercase()) {
        return Ok(profile.clone());
    }
    let known: Vec<&str> = profiles.iter().map(|p| p.name.as_str()).collect();
    Err(Error::missing(if known.is_empty() {
        format!("Es gibt kein Profil „{wanted}“; es ist noch keines angelegt.")
    } else {
        format!("Es gibt kein Profil „{wanted}“. Vorhanden: {}", known.join(", "))
    }))
}

/// Fragt nach, bis die Forwards `keys` stehen, einer aufgibt oder `timeout` um ist; liefert die
/// Zustände, die zuletzt gemeldet wurden.
async fn wait_for_forwards(rt: &Runtime, keys: &[Key], timeout: Duration) -> Result<Vec<ForwardStatus>, Error> {
    let deadline = Instant::now() + timeout;
    loop {
        let states = rt.forwards().await?;
        let failed = keys.iter().any(|k| state_of(&states, k).is_some_and(|s| s.state == FwState::Failed));
        if all_active(&states, keys) || failed || Instant::now() >= deadline {
            return Ok(states);
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

fn state_of<'a>(states: &'a [ForwardStatus], key: &Key) -> Option<&'a ForwardStatus> {
    states.iter().find(|s| &s.key == key)
}

fn all_active(states: &[ForwardStatus], keys: &[Key]) -> bool {
    keys.iter().all(|k| state_of(states, k).is_some_and(|s| s.state == FwState::Active))
}

/// Nach der Ausgabe: Ein Befehl, der auf Forwards gewartet hat, scheitert, wenn nicht alle stehen.
fn ensure_active(states: &[ForwardStatus], keys: &[Key]) -> Result<(), Error> {
    if all_active(states, keys) {
        Ok(())
    } else {
        Err(Error::other("Nicht alle Forwards stehen."))
    }
}

fn label(state: FwState) -> &'static str {
    match state {
        FwState::Active => "aktiv",
        FwState::Starting => "verbindet",
        FwState::Reconnecting => "verbindet neu",
        FwState::PortBusy => "Port belegt",
        FwState::Failed => "fehlgeschlagen",
        FwState::Stopped => "aus",
    }
}

/// Zustand eines Forwards als Text; steht er nicht, mit der Meldung dazu.
fn state_text(states: &[ForwardStatus], key: &Key) -> String {
    let Some(status) = state_of(states, key) else { return label(FwState::Stopped).to_string() };
    match status.detail.as_deref() {
        Some(detail) if !detail.is_empty() && status.state != FwState::Active => format!("{} ({detail})", label(status.state)),
        _ => label(status.state).to_string(),
    }
}

fn print_forwards(profile: &Profile, states: &[ForwardStatus]) {
    for f in &profile.forwards {
        // Bei einer Adresse außerhalb steht dabei, über welchen Pod es läuft.
        let from = match f.host.as_str() {
            "" => format!("{}:{}", f.target, f.remote_port),
            host => format!("{host}:{} über {}", f.remote_port, f.target),
        };
        println!("  {from} -> localhost:{}  {}", f.local_port, state_text(states, &Key::of(profile, f)));
    }
}

async fn up(options: &Options, wanted: &str, timeout: Duration) -> Result<(), Error> {
    let rt = ensure_running(options).await?;
    let profile = find_profile(&rt, wanted).await?;
    let started = rt.start_profile(&profile.id).await?;
    let keys: Vec<Key> = profile.forwards.iter().map(|f| Key::of(&profile, f)).collect();
    let states = wait_for_forwards(&rt, &keys, timeout).await?;
    println!("{}", profile.name);
    print_forwards(&profile, &states);
    ensure_active(&states, &keys)?;
    if let Some(path) = started.written {
        println!("Properties: {path}");
    }
    match started.warning {
        Some(warning) => Err(Error::other(warning)),
        None => Ok(()),
    }
}

async fn local(options: &Options, id: &str, stop: bool, timeout: Duration) -> Result<(), Error> {
    if stop {
        let Some(rt) = runtime::running(&options.config_dir).await else {
            println!("ocdeck läuft nicht, es gibt nichts zu beenden.");
            return Ok(());
        };
        rt.stop_local(id).await?;
        println!("{id}: beendet, der Dienst läuft wieder im Cluster.");
        return Ok(());
    }
    let rt = ensure_running(options).await?;
    let run = rt.prepare_local(id).await?;
    let keys: Vec<Key> = run.links.iter().map(LinkState::key).collect();
    let states = wait_for_forwards(&rt, &keys, timeout).await?;
    println!("{} in {}: Start auf diesem Rechner", run.workload.target(), run.workload.namespace());
    println!("  Env-Datei: {}", run.env_file);
    for state in &run.links {
        let link = &state.link;
        // Ein Broker von Kafka: der Pod mit seinem Headless-Service.
        let service = match &link.pod {
            Some(pod) => format!("{pod}.{}", link.service),
            None => link.service.clone(),
        };
        println!("  {service}:{} -> localhost:{}  {}", link.port, link.local_port, state_text(&states, &state.key()));
    }
    if !run.hosts.is_empty() {
        println!("  Kafka behält seine Namen ({}); der Agent in JAVA_TOOL_OPTIONS lässt sie auf ocdeck zeigen.", run.hosts.len());
    }
    match &run.redirect {
        Some(r) if r.stopped_only => println!("  Die Pods im Cluster sind gestoppt. Zurück mit: ocdeck local {id} --stop"),
        Some(r) => {
            let ports: Vec<String> = r.ports.iter().map(|(pod, local)| format!("{pod} -> localhost:{local}")).collect();
            println!("  Anfragen aus dem Cluster kommen zu dir, sobald die App antwortet (Port {}).", ports.join(", "));
        }
        None => {}
    }
    ensure_active(&states, &keys)
}

async fn down(dir: &Path, wanted: &str) -> Result<(), Error> {
    let Some(rt) = runtime::running(dir).await else {
        println!("ocdeck läuft nicht, es gibt nichts zu stoppen.");
        return Ok(());
    };
    let profile = find_profile(&rt, wanted).await?;
    rt.stop_profile(&profile.id).await?;
    println!("{} gestoppt.", profile.name);
    Ok(())
}

async fn status(dir: &Path) -> Result<(), Error> {
    let Some(rt) = runtime::running(dir).await else {
        println!("ocdeck läuft nicht.");
        return Ok(());
    };
    let profiles = rt.profiles().await?;
    if profiles.is_empty() {
        println!("Noch kein Profil angelegt.");
    }
    let states = rt.forwards().await?;
    for profile in &profiles {
        println!("{}  ({})", profile.name, profile.namespace);
        print_forwards(profile, &states);
    }
    Ok(())
}

async fn quit(dir: &Path) -> Result<(), Error> {
    let Some(rt) = runtime::running(dir).await else {
        println!("ocdeck läuft nicht.");
        return Ok(());
    };
    rt.quit().await?;
    let ended = async {
        while rt.alive().await {
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(10), ended).await.map_err(|_| Error::other("ocdeck hat sich nicht beendet."))?;
    println!("ocdeck beendet.");
    Ok(())
}
