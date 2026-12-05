//! Startet `oc`-Befehle und führt Buch darüber.
//!
//! ocdeck meldet sich nie selbst an und liest keine Tokens: Es ruft nur das `oc` auf,
//! mit dem der Nutzer sich angemeldet hat. Jeder Aufruf landet im Befehlsprotokoll,
//! damit die Oberfläche zeigen kann, was tatsächlich ausgeführt wurde.

use std::{
    collections::VecDeque,
    process::{ExitStatus, Stdio},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use serde::Serialize;
use tokio::{
    process::{Child, Command},
    sync::broadcast,
};

use crate::events::Event;

const LOG_CAPACITY: usize = 200;
pub const RUN_TIMEOUT: Duration = Duration::from_secs(25);

#[derive(Clone, Debug, Serialize)]
pub struct CommandRecord {
    pub id: u64,
    /// Startzeit in Millisekunden seit 1970.
    pub started_ms: u64,
    pub command: String,
    /// `None`, solange der Befehl läuft (Port-Forwards) oder wenn er nicht starten konnte.
    pub exit_code: Option<i32>,
    pub duration_ms: Option<u64>,
    pub error: Option<String>,
    /// Wie oft derselbe Befehl schon ausgeführt wurde (regelmäßige Abfragen füllen so nicht das Protokoll).
    pub runs: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OcErrorKind {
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
    NotFound,
    /// Es gibt gerade keinen bereiten Pod hinter dem Ziel.
    NoPod,
    /// Im Container gibt es schon etwas unter dem Namen, oder es wurde inzwischen geändert.
    Conflict,
    Other,
}

#[derive(Clone, Debug)]
pub struct OcError {
    pub kind: OcErrorKind,
    pub message: String,
}

impl OcError {
    pub fn other(message: impl Into<String>) -> Self {
        Self { kind: OcErrorKind::Other, message: message.into() }
    }
}

/// Ordnet die Fehlerausgabe von `oc` einer Ursache zu, damit die Oberfläche passend reagieren kann.
pub fn classify(stderr: &str) -> OcErrorKind {
    let s = stderr.to_lowercase();
    if s.contains("unauthorized") || s.contains("you must be logged in") || s.contains("token has expired") {
        OcErrorKind::Unauthorized
    } else if s.contains("forbidden") {
        OcErrorKind::Forbidden
    } else if s.contains("doesn't have a resource type") || s.contains("no matches for kind") {
        OcErrorKind::UnknownResource
    } else if s.contains("unable to connect to the server")
        || s.contains("dial tcp")
        || s.contains("no such host")
        || s.contains("i/o timeout")
        || s.contains("connection refused")
        || s.contains("context deadline exceeded")
        || s.contains("was refused")
    {
        OcErrorKind::Unreachable
    } else if s.contains("notfound") || s.contains("not found") {
        OcErrorKind::NotFound
    } else {
        OcErrorKind::Other
    }
}

/// Kürzt Protokollzeilen von oc ("E1113 09:12:34.806244  264755 portforward.go:522] ...") auf ihren Inhalt.
pub fn tidy_line(line: &str) -> String {
    let line = line.trim();
    let b = line.as_bytes();
    let is_log_line = b.len() > 6
        && matches!(b[0], b'E' | b'W' | b'I' | b'F')
        && b[1..5].iter().all(u8::is_ascii_digit)
        && b[5] == b' ';
    if !is_log_line {
        return line.to_string();
    }
    let rest = line.split_once("] ").map(|(_, r)| r).unwrap_or(line);
    match rest.find("err=\"") {
        Some(start) => {
            let inner = &rest[start + 5..];
            inner.strip_suffix('"').unwrap_or(inner).replace("\\\"", "\"").trim().to_string()
        }
        None => rest.trim().to_string(),
    }
}

/// Wählt aus der Fehlerausgabe die Zeile, die dem Nutzer etwas sagt.
pub fn tidy_stderr(stderr: &str) -> String {
    let lines: Vec<&str> = stderr.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    match lines.iter().rev().find(|l| l.starts_with("error:") || l.starts_with("Error from server")) {
        Some(line) => line.to_string(),
        None => lines.last().map(|l| tidy_line(l)).unwrap_or_default(),
    }
}

pub fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// Stellt ein Argument so dar, wie man es in eine Shell tippen würde.
fn shell_quote(arg: &str) -> String {
    let plain = !arg.is_empty()
        && arg.chars().all(|c| c.is_ascii_alphanumeric() || "-_./:=,@%+{}".contains(c));
    if plain {
        arg.to_string()
    } else {
        format!("'{}'", arg.replace('\'', r"'\''"))
    }
}

/// Das Befehlsprotokoll. Ein eigener Teil von `Oc`, damit ein laufender Eintrag es aus jeder
/// Aufgabe heraus erreicht.
struct Log {
    records: Mutex<VecDeque<CommandRecord>>,
    events: broadcast::Sender<Event>,
}

impl Log {
    fn finish(&self, id: u64, exit_code: Option<i32>, duration: Duration, error: Option<String>) {
        let mut log = self.records.lock().unwrap();
        let Some(pos) = log.iter().position(|r| r.id == id) else { return };
        // Lief derselbe Befehl gleichzeitig mehrfach, gäbe es sonst mehrere fertige Einträge dafür:
        // Die älteren gehen in diesem auf.
        let command = log[pos].command.clone();
        let mut absorbed = 0;
        log.retain(|r| {
            let twin = r.id != id && r.command == command && r.duration_ms.is_some();
            if twin {
                absorbed += r.runs;
            }
            !twin
        });
        let Some(rec) = log.iter_mut().find(|r| r.id == id) else { return };
        rec.exit_code = exit_code;
        rec.duration_ms = Some(duration.as_millis() as u64);
        rec.error = error;
        rec.runs += absorbed;
        let rec = rec.clone();
        drop(log);
        let _ = self.events.send(Event::Command(rec));
    }
}

/// Ein laufender Befehl im Protokoll. `finish` trägt sein Ende ein. Fällt der Eintrag vorher weg,
/// etwa weil seine Aufgabe abgebrochen wurde, gilt der Befehl als beendet, ohne Exit-Code und
/// ohne Fehler: Sonst stünde er für immer als laufend da.
pub struct LogEntry {
    log: Arc<Log>,
    id: u64,
    started: Instant,
    open: bool,
}

impl LogEntry {
    /// Trägt das Ende ein. Ein zweiter Aufruf ändert nichts mehr.
    pub fn finish(&mut self, exit_code: Option<i32>, error: Option<String>) {
        if std::mem::take(&mut self.open) {
            self.log.finish(self.id, exit_code, self.started.elapsed(), error);
        }
    }
}

impl Drop for LogEntry {
    fn drop(&mut self) {
        self.finish(None, None);
    }
}

pub struct Oc {
    bin: String,
    log: Arc<Log>,
    next_id: AtomicU64,
}

impl Oc {
    pub fn new(bin: String, events: broadcast::Sender<Event>) -> Self {
        Self { bin, log: Arc::new(Log { records: Mutex::new(VecDeque::new()), events }), next_id: AtomicU64::new(1) }
    }

    pub fn bin(&self) -> &str {
        &self.bin
    }

    /// Vollständige Argumentliste inklusive Kontext.
    pub fn full_args(context: Option<&str>, args: &[&str]) -> Vec<String> {
        let mut out = Vec::with_capacity(args.len() + 1);
        if let Some(c) = context.filter(|c| !c.is_empty()) {
            out.push(format!("--context={c}"));
        }
        out.extend(args.iter().map(|a| a.to_string()));
        out
    }

    pub fn display(&self, full_args: &[String]) -> String {
        let mut s = String::from("oc");
        for a in full_args {
            s.push(' ');
            s.push_str(&shell_quote(a));
        }
        s
    }

    fn command(&self, full_args: &[String]) -> Command {
        let mut cmd = Command::new(&self.bin);
        cmd.args(full_args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
        // Mit Konsole teilen die `oc`-Prozesse sie und enden mit ihr, wenn das Fenster geschlossen wird.
        // Ohne (Fenster-Hülle, Start im Hintergrund) bekäme sonst jeder ein eigenes Fenster.
        #[cfg(windows)]
        if !has_console() {
            hide_window(&mut cmd);
        }
        cmd
    }

    /// Trägt einen Befehl als laufend ins Protokoll ein.
    /// Ein Befehl, der so schon einmal gelaufen und fertig ist, bekommt keinen zweiten Eintrag:
    /// Sein Eintrag wandert nach vorn und zählt mit.
    pub fn log_start(&self, full_args: &[String]) -> LogEntry {
        let command = self.display(full_args);
        let mut log = self.log.records.lock().unwrap();
        let rec = match log.iter().rposition(|r| r.command == command && r.duration_ms.is_some()) {
            Some(pos) => {
                let mut rec = log.remove(pos).expect("Position stammt aus dieser Liste");
                rec.started_ms = now_ms();
                rec.exit_code = None;
                rec.duration_ms = None;
                rec.error = None;
                rec.runs += 1;
                rec
            }
            None => CommandRecord {
                id: self.next_id.fetch_add(1, Ordering::Relaxed),
                started_ms: now_ms(),
                command,
                exit_code: None,
                duration_ms: None,
                error: None,
                runs: 1,
            },
        };
        let id = rec.id;
        if log.len() == LOG_CAPACITY {
            log.pop_front();
        }
        log.push_back(rec.clone());
        drop(log);
        let _ = self.log.events.send(Event::Command(rec));
        LogEntry { log: self.log.clone(), id, started: Instant::now(), open: true }
    }

    /// Startet `oc` und trägt den Befehl ins Protokoll ein. `prepare` passt den Aufruf vorher an,
    /// etwa um die Eingabe zu öffnen.
    pub fn start(&self, full_args: &[String], prepare: impl FnOnce(&mut Command)) -> Result<(Child, LogEntry), OcError> {
        let mut entry = self.log_start(full_args);
        let mut cmd = self.command(full_args);
        prepare(&mut cmd);
        match cmd.spawn() {
            Ok(child) => Ok((child, entry)),
            Err(e) => {
                let message = format!("`{}` ließ sich nicht starten: {e}", self.bin);
                entry.finish(None, Some(message.clone()));
                Err(OcError { kind: OcErrorKind::NotInstalled, message })
            }
        }
    }

    /// Neueste Befehle zuerst.
    pub fn history(&self) -> Vec<CommandRecord> {
        self.log.records.lock().unwrap().iter().rev().cloned().collect()
    }

    /// Führt einen kurzen Befehl aus und liefert seine Standardausgabe.
    pub async fn run(&self, context: Option<&str>, args: &[&str]) -> Result<String, OcError> {
        self.run_within(RUN_TIMEOUT, context, args).await
    }

    /// Wie `run`, aber mit eigener Wartezeit (z. B. für die Anmeldung im Browser).
    pub async fn run_within(&self, limit: Duration, context: Option<&str>, args: &[&str]) -> Result<String, OcError> {
        let stdout = self.run_raw(limit, context, args, explain).await?;
        Ok(String::from_utf8_lossy(&stdout).into_owned())
    }

    /// Wie `run_within`, liefert aber die rohen Bytes der Standardausgabe. `explain` deutet die
    /// Fehlerausgabe, wenn der Befehl scheitert.
    pub async fn run_raw(
        &self,
        limit: Duration,
        context: Option<&str>,
        args: &[&str],
        explain: impl FnOnce(&str, ExitStatus) -> OcError,
    ) -> Result<Vec<u8>, OcError> {
        let (child, mut entry) = self.start(&Self::full_args(context, args), |_| {})?;
        let output = match tokio::time::timeout(limit, child.wait_with_output()).await {
            Ok(Ok(o)) => o,
            Ok(Err(e)) => {
                let message = format!("Fehler beim Warten auf oc: {e}");
                entry.finish(None, Some(message.clone()));
                return Err(OcError::other(message));
            }
            Err(_) => {
                let message = format!("Keine Antwort nach {} Sekunden", limit.as_secs());
                entry.finish(None, Some(message.clone()));
                return Err(OcError { kind: OcErrorKind::Unreachable, message });
            }
        };
        if output.status.success() {
            entry.finish(output.status.code(), None);
            Ok(output.stdout)
        } else {
            let error = explain(&String::from_utf8_lossy(&output.stderr), output.status);
            entry.finish(output.status.code(), Some(error.message.clone()));
            Err(error)
        }
    }
}

/// Für `Oc::start`: öffnet die Eingabe des Befehls zum Schreiben.
pub fn with_stdin(cmd: &mut Command) {
    cmd.stdin(Stdio::piped());
}

/// Die übliche Deutung einer Fehlerausgabe von `oc`.
pub fn explain(stderr: &str, status: ExitStatus) -> OcError {
    let message = match tidy_stderr(stderr) {
        m if m.is_empty() => format!("oc endete mit {status}"),
        m => m,
    };
    // Die Ursache steht manchmal nur in den Protokollzeilen, deshalb die ganze Ausgabe einordnen.
    OcError { kind: classify(stderr), message }
}

/// Windows: startet ein Konsolenprogramm ohne eigenes Fenster.
#[cfg(windows)]
pub(crate) fn hide_window(cmd: &mut Command) {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(CREATE_NO_WINDOW);
}

/// Windows: Hat ocdeck ein Konsolenfenster?
#[cfg(windows)]
fn has_console() -> bool {
    // SAFETY: GetConsoleWindow hat keine Vorbedingungen und liefert nur einen Wert.
    !unsafe { windows_sys::Win32::System::Console::GetConsoleWindow() }.is_null()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_common_failures() {
        assert_eq!(classify("error: You must be logged in to the server (Unauthorized)"), OcErrorKind::Unauthorized);
        assert_eq!(
            classify("Error from server (Forbidden): pods is forbidden: User \"x\" cannot list resource"),
            OcErrorKind::Forbidden
        );
        assert_eq!(classify("error: the server doesn't have a resource type \"projects\""), OcErrorKind::UnknownResource);
        assert_eq!(
            classify("Unable to connect to the server: dial tcp: lookup api.dev.example: no such host"),
            OcErrorKind::Unreachable
        );
        assert_eq!(classify("Error from server (NotFound): services \"x\" not found"), OcErrorKind::NotFound);
        assert_eq!(classify("something else"), OcErrorKind::Other);
    }

    #[test]
    fn noisy_error_output_is_reduced_to_the_message() {
        let forward = r#"E1113 09:12:34.806244  264755 portforward.go:522] "Unhandled Error" err="an error occurred forwarding 18200 -> 8080: connect: connection refused""#;
        assert_eq!(tidy_line(forward), "an error occurred forwarding 18200 -> 8080: connect: connection refused");
        assert_eq!(tidy_line("error: lost connection to pod"), "error: lost connection to pod");
        assert_eq!(tidy_line("Error from server (NotFound): pods \"x\" not found"), "Error from server (NotFound): pods \"x\" not found");

        let login = "E1113 09:17:54.753752  281055 memcache.go:265] \"Unhandled Error\" err=\"couldn't get current server API group list\"\nerror: You must be logged in to the server (Unauthorized)\n";
        assert_eq!(tidy_stderr(login), "error: You must be logged in to the server (Unauthorized)");
        assert_eq!(tidy_stderr("Unable to connect to the server: dial tcp: i/o timeout\n"), "Unable to connect to the server: dial tcp: i/o timeout");
        assert_eq!(tidy_stderr(""), "");
    }

    #[test]
    fn a_repeated_command_reuses_its_log_entry() {
        let (tx, _) = broadcast::channel(16);
        let oc = Oc::new("oc".into(), tx);
        let pods = Oc::full_args(None, &["get", "pods"]);
        let mut first = oc.log_start(&pods);
        // Solange der Befehl läuft, ist ein zweiter Start ein eigener Eintrag.
        let second = oc.log_start(&pods);
        assert_ne!(second.id, first.id);
        first.finish(Some(0), None);
        oc.log_start(&Oc::full_args(None, &["get", "services"])).finish(Some(0), None);
        let again = oc.log_start(&pods);
        assert_eq!(again.id, first.id);
        let history = oc.history();
        assert_eq!(history.len(), 3);
        assert_eq!((history[0].id, history[0].runs, history[0].duration_ms), (first.id, 2, None));
    }

    #[test]
    fn a_command_whose_task_was_dropped_counts_as_ended() {
        let (tx, _) = broadcast::channel(16);
        let oc = Oc::new("oc".into(), tx);
        drop(oc.log_start(&Oc::full_args(None, &["get", "pod", "x", "--watch"])));
        let history = oc.history();
        assert!(history[0].duration_ms.is_some() && history[0].exit_code.is_none() && history[0].error.is_none());
        // Ein eingetragenes Ende bleibt stehen, wenn der Eintrag danach wegfällt.
        let mut failed = oc.log_start(&Oc::full_args(None, &["get", "services"]));
        failed.finish(Some(1), Some("verboten".into()));
        drop(failed);
        let history = oc.history();
        assert_eq!((history[0].exit_code, history[0].error.as_deref()), (Some(1), Some("verboten")));
    }

    #[test]
    fn commands_that_ran_side_by_side_end_up_in_one_entry() {
        let (tx, _) = broadcast::channel(16);
        let oc = Oc::new("oc".into(), tx);
        let pods = Oc::full_args(None, &["get", "pods"]);
        let (mut a, mut b) = (oc.log_start(&pods), oc.log_start(&pods));
        a.finish(Some(0), None);
        b.finish(Some(0), None);
        let history = oc.history();
        assert_eq!(history.len(), 1);
        assert_eq!((history[0].id, history[0].runs), (b.id, 2));
        // Ein noch laufender Zwilling bleibt unberührt.
        let (c, mut d) = (oc.log_start(&pods), oc.log_start(&pods));
        assert_eq!(c.id, b.id);
        d.finish(Some(0), None);
        assert_eq!(oc.history().len(), 2);
    }

    #[test]
    fn displays_commands_like_a_shell_line() {
        let (tx, _) = broadcast::channel(4);
        let oc = Oc::new("oc".into(), tx);
        let args = Oc::full_args(Some("dev/api:6443/me"), &["get", "pods", "-n", "payments-dev", "-o", "json"]);
        assert_eq!(oc.display(&args), "oc --context=dev/api:6443/me get pods -n payments-dev -o json");
        let odd = Oc::full_args(None, &["patch", "x", "-p", r#"{"a":"b c"}"#]);
        assert_eq!(oc.display(&odd), r#"oc patch x -p '{"a":"b c"}'"#);
    }
}
