//! ocdeck, a local UI for `oc`, plus commands to call from scripts and the IDE.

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
    about = "Local UI for oc with namespaces, pods and port-forward profiles",
    after_help = "© 2026 John Söllner · MIT license"
)]
struct Cli {
    /// Port of the local UI (0 picks a free one).
    #[arg(long, global = true, env = Options::PORT_VAR, default_value_t = Options::DEFAULT_PORT)]
    port: u16,
    /// Don't open the browser automatically.
    #[arg(long, global = true)]
    no_open: bool,
    /// Path to `oc` if it isn't on the PATH.
    #[arg(long, global = true, env = Options::OC_VAR, default_value = Options::DEFAULT_OC)]
    oc: String,
    /// Folder for profiles and settings.
    #[arg(long, global = true, env = Options::CONFIG_DIR_VAR)]
    config_dir: Option<PathBuf>,
    #[command(subcommand)]
    command: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Starts ocdeck in the foreground (also what happens without a subcommand).
    Serve,
    /// Starts a profile and waits until all forwards are up. If ocdeck isn't running yet, starts it in the background.
    Up {
        /// Name or ID of the profile.
        profile: String,
        /// The most seconds to wait.
        #[arg(long, default_value_t = 60)]
        timeout: u64,
    },
    /// Stops a profile.
    Down { profile: String },
    /// Prepares a local run of a service. IntelliJ calls this before the start. Fetches the
    /// values from the cluster into the env file, opens the forwards and redirects if asked.
    Local {
        /// ID of the local run, like `orders-api`.
        id: String,
        /// Ends the local run. Brings the redirect back to the cluster and closes the forwards.
        #[arg(long)]
        stop: bool,
        /// The most seconds to wait for the forwards.
        #[arg(long, default_value_t = 60)]
        timeout: u64,
    },
    /// Shows profiles and the state of their forwards.
    Status,
    /// Opens the UI of the running ocdeck in the browser.
    Open,
    /// Quits the running ocdeck along with its forwards.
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
            let rt = runtime::running(dir).await.ok_or_else(|| Error::invalid("ocdeck isn't running."))?;
            open::that_detached(rt.url()).map_err(|e| Error::io(format!("The browser would not open: {e}")))
        }
        Some(Cmd::Quit) => quit(dir).await,
    }
}

fn show(url: &str, open_browser: bool) {
    if open_browser {
        if let Err(e) = open::that_detached(url) {
            eprintln!("The browser would not open ({e}). Open the link above yourself.");
        }
    }
}

async fn serve(options: &Options, open_browser: bool) -> Result<(), Error> {
    if let Some(rt) = runtime::running(&options.config_dir).await {
        println!("ocdeck is already running at {}", rt.url());
        show(&rt.url(), open_browser);
        return Ok(());
    }
    let mut instance = ocdeck::launch(options).await?;
    let url = instance.runtime.url();
    println!("ocdeck is running at {url}");
    println!("Profiles are in {}", options.config_dir.display());
    show(&url, open_browser);
    let result = instance.until_shutdown().await;
    instance.shutdown().await;
    result
}

/// Returns the running ocdeck or starts one in the background. It refuses an ocdeck of another
/// version, because `up` and `local` trigger something and only read the answer afterwards.
#[expect(clippy::disallowed_methods, reason = "starts this program again in the background")]
async fn ensure_running(options: &Options) -> Result<Runtime, Error> {
    let dir = &options.config_dir;
    if let Some(rt) = runtime::running(dir).await {
        rt.same_version()?;
        return Ok(rt);
    }
    let exe = std::env::current_exe().map_err(|e| Error::io(format!("Can't find the path of this program: {e}")))?;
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
        // Its own process group, so the ocdeck in the background keeps running when the caller ends.
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(windows)]
    let spawned = {
        // Its own process group and its own hidden console, so the ocdeck in the background keeps
        // running when the caller ends or its window closes. With DETACHED_PROCESS it would have
        // no console at all, and then every `oc` it starts would open a window.
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::{CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW};
        let flags = CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW;
        // Some callers (IDEs, CI services) end all processes of their job when they end. Leaving the
        // job only works if the job allows it. Otherwise it starts inside the job.
        match cmd.creation_flags(flags | CREATE_BREAKAWAY_FROM_JOB).spawn() {
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => cmd.creation_flags(flags).spawn(),
            other => other,
        }
    };
    #[cfg(not(windows))]
    let spawned = cmd.spawn();
    spawned.map_err(|e| Error::io(format!("ocdeck would not start in the background: {e}")))?;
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
        .map_err(|_| Error::io(format!("ocdeck did not start in the background. Is port {} in use?", options.port)))
}

/// Finds a profile by ID or name (case doesn't matter).
async fn find_profile(rt: &Runtime, wanted: &str) -> Result<Profile, Error> {
    let profiles = rt.profiles().await?;
    if let Some(profile) = profiles.iter().find(|p| p.id == wanted || p.name.to_lowercase() == wanted.to_lowercase()) {
        return Ok(profile.clone());
    }
    let known: Vec<&str> = profiles.iter().map(|p| p.name.as_str()).collect();
    Err(Error::missing(if known.is_empty() {
        format!("There is no profile “{wanted}”. None has been created yet.")
    } else {
        format!("There is no profile “{wanted}”. Available: {}", known.join(", "))
    }))
}

/// Polls until the forwards `keys` are up, one gives up or `timeout` has passed. Returns the
/// states reported last.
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

/// After the output, a command that waited for forwards fails if not all of them are up.
fn ensure_active(states: &[ForwardStatus], keys: &[Key]) -> Result<(), Error> {
    if all_active(states, keys) {
        Ok(())
    } else {
        Err(Error::other("Not all forwards are up."))
    }
}

fn label(state: FwState) -> &'static str {
    match state {
        FwState::Active => "active",
        FwState::Starting => "connecting",
        FwState::Reconnecting => "reconnecting",
        FwState::PortBusy => "port in use",
        FwState::Failed => "failed",
        FwState::Stopped => "off",
    }
}

/// A forward's state as text. If it isn't up, with its message.
fn state_text(states: &[ForwardStatus], key: &Key) -> String {
    let Some(status) = state_of(states, key) else { return label(FwState::Stopped).to_string() };
    match status.detail.as_deref() {
        Some(detail) if !detail.is_empty() && status.state != FwState::Active => format!("{} ({detail})", label(status.state)),
        _ => label(status.state).to_string(),
    }
}

fn print_forwards(profile: &Profile, states: &[ForwardStatus]) {
    for f in &profile.forwards {
        // For an address outside the cluster, this shows which pod it goes through.
        let from = match f.host.as_str() {
            "" => format!("{}:{}", f.target, f.remote_port),
            host => format!("{host}:{} via {}", f.remote_port, f.target),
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
            println!("ocdeck isn't running, so there is nothing to end.");
            return Ok(());
        };
        rt.stop_local(id).await?;
        println!("{id}: ended, the service runs in the cluster again.");
        return Ok(());
    }
    let rt = ensure_running(options).await?;
    let run = rt.prepare_local(id).await?;
    let keys: Vec<Key> = run.links.iter().map(LinkState::key).collect();
    let states = wait_for_forwards(&rt, &keys, timeout).await?;
    println!("{} in {}: run on this machine", run.workload.target(), run.workload.namespace());
    println!("  Env file: {}", run.env_file);
    for state in &run.links {
        let link = &state.link;
        // A Kafka broker, named by the pod and its headless Service.
        let service = match &link.pod {
            Some(pod) => format!("{pod}.{}", link.service),
            None => link.service.clone(),
        };
        println!("  {service}:{} -> localhost:{}  {}", link.port, link.local_port, state_text(&states, &state.key()));
    }
    if !run.hosts.is_empty() {
        println!("  Kafka keeps its names ({}). The agent in JAVA_TOOL_OPTIONS points them to ocdeck.", run.hosts.len());
    }
    match &run.redirect {
        Some(r) if r.stopped_only => println!("  The pods in the cluster are stopped. Bring them back with: ocdeck local {id} --stop"),
        Some(r) => {
            let ports: Vec<String> = r.ports.iter().map(|(pod, local)| format!("{pod} -> localhost:{local}")).collect();
            println!("  Requests from the cluster come to you once the app answers (port {}).", ports.join(", "));
        }
        None => {}
    }
    ensure_active(&states, &keys)
}

async fn down(dir: &Path, wanted: &str) -> Result<(), Error> {
    let Some(rt) = runtime::running(dir).await else {
        println!("ocdeck isn't running, so there is nothing to stop.");
        return Ok(());
    };
    let profile = find_profile(&rt, wanted).await?;
    rt.stop_profile(&profile.id).await?;
    println!("{} stopped.", profile.name);
    Ok(())
}

async fn status(dir: &Path) -> Result<(), Error> {
    let Some(rt) = runtime::running(dir).await else {
        println!("ocdeck isn't running.");
        return Ok(());
    };
    let profiles = rt.profiles().await?;
    if profiles.is_empty() {
        println!("No profile created yet.");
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
        println!("ocdeck isn't running.");
        return Ok(());
    };
    rt.quit().await?;
    let ended = async {
        while rt.alive().await {
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(10), ended).await.map_err(|_| Error::other("ocdeck did not quit."))?;
    println!("ocdeck has quit.");
    Ok(())
}
