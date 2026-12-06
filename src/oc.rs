//! Startet `oc`-Befehle und führt Buch darüber.
//!
//! ocdeck meldet sich nie selbst an und liest keine Tokens: Es ruft nur das `oc` auf,
//! mit dem der Nutzer sich angemeldet hat. Jeder Aufruf landet im Befehlsprotokoll,
//! damit die Oberfläche zeigen kann, was tatsächlich ausgeführt wurde.

use std::{
    collections::VecDeque,
    process::{ExitStatus, Output, Stdio},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use serde::Serialize;
use tokio::{
    io::AsyncReadExt,
    process::{Child, ChildStderr, Command},
    sync::broadcast,
    task::JoinHandle,
};

use crate::{events::Event, Error, ErrorKind};

const LOG_CAPACITY: usize = 200;
pub const RUN_TIMEOUT: Duration = Duration::from_secs(25);
/// So viel Fehlerausgabe behält `Stderr`: genug für jede Meldung von `oc`. Den Rest liest es und
/// verwirft ihn, damit ein gesprächiger Befehl den Speicher nicht füllt.
const STDERR_CAP: usize = 16 * 1024;
/// So lange wartet `Stderr::text` nach dem Ende von `oc` auf den Rest der Fehlerausgabe. Hält ein
/// Kindprozess die Pipe offen, zählt, was bis dahin kam.
const STDERR_REST: Duration = Duration::from_secs(1);

#[derive(Clone, Debug, Serialize)]
pub struct CommandRecord {
    pub id: u64,
    /// Startzeit in Millisekunden seit 1970.
    pub started_ms: u64,
    pub command: String,
    /// `None`, solange der Befehl läuft (Port-Forwards), und wenn er keinen hinterließ: Er konnte nicht
    /// starten, überschritt die Zeit, wurde abgebrochen oder von einem Signal beendet.
    pub exit_code: Option<i32>,
    pub duration_ms: Option<u64>,
    pub error: Option<String>,
    /// Wie oft derselbe Befehl schon ausgeführt wurde (regelmäßige Abfragen füllen so nicht das Protokoll).
    pub runs: u32,
}

/// Ordnet die Fehlerausgabe von `oc` einer Ursache zu, damit die Oberfläche passend reagieren kann.
pub fn classify(stderr: &str) -> ErrorKind {
    let s = stderr.to_lowercase();
    if s.contains("unauthorized") || s.contains("you must be logged in") || s.contains("token has expired") {
        ErrorKind::Unauthorized
    } else if s.contains("forbidden") {
        ErrorKind::Forbidden
    } else if s.contains("doesn't have a resource type") || s.contains("no matches for kind") {
        ErrorKind::UnknownResource
    } else if s.contains("unable to connect to the server")
        || s.contains("dial tcp")
        || s.contains("no such host")
        || s.contains("i/o timeout")
        || s.contains("connection refused")
        || s.contains("context deadline exceeded")
        || s.contains("was refused")
    {
        ErrorKind::Unreachable
    } else if s.contains("notfound") || s.contains("not found") {
        ErrorKind::NotFound
    } else {
        ErrorKind::Other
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

    /// Trägt das Ende mit `error` ein und gibt den Fehler weiter.
    pub fn fail(&mut self, exit_code: Option<i32>, error: Error) -> Error {
        self.finish(exit_code, Some(error.message.clone()));
        error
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
    /// Nur in Tests: beantwortet jeden Aufruf von `run_raw`, statt `oc` zu starten.
    #[cfg(test)]
    fake: Option<Box<dyn Fn(&[String]) -> FakeReply + Send + Sync>>,
}

/// Nur in Tests: die Antwort des falschen `oc` auf einen Aufruf.
#[cfg(test)]
pub struct FakeReply {
    pub code: i32,
    pub stdout: Vec<u8>,
    pub stderr: String,
}

#[cfg(test)]
impl FakeReply {
    /// Gelungen, mit `stdout` als Ausgabe.
    pub fn ok(stdout: impl Into<Vec<u8>>) -> Self {
        Self { code: 0, stdout: stdout.into(), stderr: String::new() }
    }

    /// Gelungen, mit `v` als JSON-Ausgabe.
    pub fn json(v: &serde_json::Value) -> Self {
        Self::ok(v.to_string())
    }

    /// Gescheitert mit Exit-Code `code` und `stderr` als Fehlerausgabe.
    pub fn err(code: i32, stderr: impl Into<String>) -> Self {
        Self { code, stdout: Vec::new(), stderr: stderr.into() }
    }
}

/// Nur in Tests: ein `ExitStatus` mit Exit-Code `code`, auf jedem System.
#[cfg(test)]
fn exit_status(code: i32) -> ExitStatus {
    #[cfg(unix)]
    {
        std::os::unix::process::ExitStatusExt::from_raw((code & 0xff) << 8)
    }
    #[cfg(windows)]
    {
        std::os::windows::process::ExitStatusExt::from_raw(code as u32)
    }
}

impl Oc {
    pub fn new(bin: String, events: broadcast::Sender<Event>) -> Self {
        Self {
            bin,
            log: Arc::new(Log { records: Mutex::new(VecDeque::new()), events }),
            next_id: AtomicU64::new(1),
            #[cfg(test)]
            fake: None,
        }
    }

    /// Nur in Tests: ein `oc`, dessen Aufrufe `handler` beantwortet. Befehlsprotokoll und
    /// `Event::Command` gibt es wie sonst; Prozesse (`start`) startet es nie.
    #[cfg(test)]
    pub fn fake(events: broadcast::Sender<Event>, handler: impl Fn(&[String]) -> FakeReply + Send + Sync + 'static) -> Self {
        Self { fake: Some(Box::new(handler)), ..Self::new("oc".into(), events) }
    }

    pub fn bin(&self) -> &str {
        &self.bin
    }

    /// Die Argumente eines Aufrufs im Kontext `context`, so wie `run` und `start` sie nehmen.
    pub fn args(context: Option<&str>, args: &[&str]) -> Vec<String> {
        let mut out = Vec::with_capacity(args.len() + 1);
        if let Some(c) = context.filter(|c| !c.is_empty()) {
            out.push(format!("--context={c}"));
        }
        out.extend(args.iter().map(|a| a.to_string()));
        out
    }

    /// Wie `args`, für einen Befehl in `namespace`. Der steht zwischen `head`, dem, was getan wird,
    /// und `tail`: `get pods --namespace=shop -o json`; bei `exec` muss er vor `--` stehen.
    pub fn in_namespace(context: &str, namespace: &str, head: &[&str], tail: &[&str]) -> Vec<String> {
        let namespace = format!("--namespace={namespace}");
        Self::args(Some(context), &[head, &[namespace.as_str()], tail].concat())
    }

    pub fn display(&self, args: &[String]) -> String {
        let mut s = String::from("oc");
        for a in args {
            s.push(' ');
            s.push_str(&shell_quote(a));
        }
        s
    }

    fn command(&self, args: &[String]) -> Command {
        let mut cmd = Command::new(&self.bin);
        cmd.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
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
    pub fn log_start(&self, args: &[String]) -> LogEntry {
        let command = self.display(args);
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
    pub fn start(&self, args: &[String], prepare: impl FnOnce(&mut Command)) -> Result<(Child, LogEntry), Error> {
        let mut entry = self.log_start(args);
        // Ein falsches `oc` darf nie ein echtes aus dem PATH starten.
        #[cfg(test)]
        if self.fake.is_some() {
            return Err(entry.fail(None, Error::new(ErrorKind::NotInstalled, "fake oc startet keine Prozesse")));
        }
        let mut cmd = self.command(args);
        prepare(&mut cmd);
        match cmd.spawn() {
            Ok(child) => Ok((child, entry)),
            Err(e) => {
                let message = format!("`{}` ließ sich nicht starten: {e}", self.bin);
                Err(entry.fail(None, Error::new(ErrorKind::NotInstalled, message)))
            }
        }
    }

    /// Neueste Befehle zuerst.
    pub fn history(&self) -> Vec<CommandRecord> {
        self.log.records.lock().unwrap().iter().rev().cloned().collect()
    }

    /// Führt einen kurzen Befehl aus und liefert seine Standardausgabe.
    pub async fn run(&self, args: &[String]) -> Result<String, Error> {
        self.run_within(RUN_TIMEOUT, args).await
    }

    /// Wie `run`, aber mit eigener Wartezeit (z. B. für die Anmeldung im Browser).
    pub async fn run_within(&self, limit: Duration, args: &[String]) -> Result<String, Error> {
        let stdout = self.run_raw(limit, args, explain).await?;
        Ok(String::from_utf8_lossy(&stdout).into_owned())
    }

    /// Wie `run_within`, liefert aber die rohen Bytes der Standardausgabe. `explain` deutet die
    /// Fehlerausgabe, wenn der Befehl scheitert.
    pub async fn run_raw(
        &self,
        limit: Duration,
        args: &[String],
        explain: impl FnOnce(&str, ExitStatus) -> Error,
    ) -> Result<Vec<u8>, Error> {
        #[cfg(test)]
        if let Some(fake) = &self.fake {
            let mut entry = self.log_start(args);
            let reply = fake(args);
            if reply.code == 0 {
                entry.finish(Some(0), None);
                return Ok(reply.stdout);
            }
            let status = exit_status(reply.code);
            return Err(entry.fail(status.code(), explain(&reply.stderr, status)));
        }
        let (child, mut entry) = self.start(args, |_| {})?;
        let too_slow = format!("Keine Antwort nach {} Sekunden", limit.as_secs());
        let output = wait_output(child, &mut entry, limit, too_slow, explain).await?;
        entry.finish(output.status.code(), None);
        Ok(output.stdout)
    }
}

/// Wartet höchstens `limit` auf das Ende von `child` und sammelt seine Ausgaben. `too_slow` ist die
/// Meldung, wenn die Zeit abläuft; scheitert der Befehl, deutet `explain` seine Fehlerausgabe. Jedes
/// Scheitern steht im Protokoll, das Ende eines gelungenen Befehls trägt der Aufrufer ein.
pub async fn wait_output(
    child: Child,
    entry: &mut LogEntry,
    limit: Duration,
    too_slow: String,
    explain: impl FnOnce(&str, ExitStatus) -> Error,
) -> Result<Output, Error> {
    let output = match tokio::time::timeout(limit, child.wait_with_output()).await {
        Ok(Ok(output)) => output,
        Ok(Err(e)) => return Err(entry.fail(None, waiting_failed(e))),
        Err(_) => return Err(entry.fail(None, Error::new(ErrorKind::Unreachable, too_slow))),
    };
    if output.status.success() {
        Ok(output)
    } else {
        Err(entry.fail(output.status.code(), explain(&String::from_utf8_lossy(&output.stderr), output.status)))
    }
}

/// Der Fehler, wenn schon das Warten auf `oc` scheitert.
pub fn waiting_failed(e: std::io::Error) -> Error {
    Error::other(format!("Fehler beim Warten auf oc: {e}"))
}

/// Die Fehlerausgabe eines laufenden `oc`, davon höchstens `STDERR_CAP` Bytes. Gelesen wird sie bis
/// zum Ende, sonst hinge der Prozess an einer vollen Pipe.
pub struct Stderr {
    kept: Arc<Mutex<Vec<u8>>>,
    reader: Option<JoinHandle<()>>,
}

impl Stderr {
    pub fn drain(mut stderr: ChildStderr) -> Self {
        let kept = Arc::new(Mutex::new(Vec::new()));
        let filled = kept.clone();
        let reader = tokio::spawn(async move {
            let mut buffer = [0u8; 4096];
            while let Ok(n) = stderr.read(&mut buffer).await {
                if n == 0 {
                    break;
                }
                let mut kept = filled.lock().unwrap();
                let room = STDERR_CAP.saturating_sub(kept.len());
                kept.extend_from_slice(&buffer[..n.min(room)]);
            }
        });
        Self { kept, reader: Some(reader) }
    }

    /// Die Fehlerausgabe, nachdem `oc` beendet ist.
    pub async fn text(&mut self) -> String {
        if let Some(reader) = self.reader.take() {
            let _ = tokio::time::timeout(STDERR_REST, reader).await;
        }
        String::from_utf8_lossy(&self.kept.lock().unwrap()).into_owned()
    }
}

/// Für `Oc::start`: öffnet die Eingabe des Befehls zum Schreiben.
pub fn with_stdin(cmd: &mut Command) {
    cmd.stdin(Stdio::piped());
}

/// Die übliche Deutung einer Fehlerausgabe von `oc`.
pub fn explain(stderr: &str, status: ExitStatus) -> Error {
    explain_or(stderr, Error::other(format!("oc endete mit {status}")))
}

/// Wie `explain`; ist die Fehlerausgabe leer, gilt `silent`.
pub fn explain_or(stderr: &str, silent: Error) -> Error {
    match tidy_stderr(stderr) {
        m if m.is_empty() => silent,
        // Die Ursache steht manchmal nur in den Protokollzeilen, deshalb die ganze Ausgabe einordnen.
        m => Error::new(classify(stderr), m),
    }
}

/// Fand `oc exec` das Programm im Container nicht? ocdeck startet dort immer `sh`; dann hat der
/// Container keine brauchbare Shell. runc meldet „executable file not found“, crun „executable file
/// `sh` not found“; findet runc die Shell, kann sie aber nicht starten, „exec failed: … no such file
/// or directory“. containerd hängt „: unknown“ an, CRI-O nicht. Braucht die ganze Fehlerausgabe, nicht
/// die Meldung von `explain`: Bei CRI-O steht der Grund nicht in der letzten Zeile.
pub fn missing_shell(stderr: &str) -> bool {
    let s = stderr.to_lowercase();
    (s.contains("executable file") && s.contains("not found")) || (s.contains("exec failed") && s.contains("no such file or directory"))
}

/// Windows: startet ein Konsolenprogramm ohne eigenes Fenster.
#[cfg(windows)]
pub(crate) fn hide_window(cmd: &mut Command) {
    cmd.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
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
        assert_eq!(classify("error: You must be logged in to the server (Unauthorized)"), ErrorKind::Unauthorized);
        assert_eq!(
            classify("Error from server (Forbidden): pods is forbidden: User \"x\" cannot list resource"),
            ErrorKind::Forbidden
        );
        assert_eq!(classify("error: the server doesn't have a resource type \"projects\""), ErrorKind::UnknownResource);
        assert_eq!(
            classify("Unable to connect to the server: dial tcp: lookup api.dev.example: no such host"),
            ErrorKind::Unreachable
        );
        assert_eq!(classify("Error from server (NotFound): services \"x\" not found"), ErrorKind::NotFound);
        assert_eq!(classify("something else"), ErrorKind::Other);
    }

    #[test]
    fn a_container_without_a_shell_is_recognized() {
        let containerd = r#"error: Internal error occurred: error executing command in container: failed to exec in container: failed to start exec "7a": OCI runtime exec failed: exec failed: unable to start container process: exec: "sh": executable file not found in $PATH: unknown"#;
        let cri_o = "time=\"2026-11-20T09:14:02Z\" level=error msg=\"exec failed: unable to start container process: exec /bin/sh: no such file or directory\"\ncommand terminated with exit code 255";
        let crun = "executable file `sh` not found in $PATH: No such file or directory\ncommand terminated with exit code 255";
        assert!(missing_shell(containerd) && missing_shell(cri_o) && missing_shell(crun));
        // Ein Skript, das selbst etwas nicht findet, hat sehr wohl eine Shell.
        assert!(!missing_shell("mkdir: can't create directory '/opt/executor/neu': No such file or directory\ncommand terminated with exit code 1"));
        assert!(!missing_shell("sh: 1: exec: tar: not found"));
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
        let pods = Oc::args(None, &["get", "pods"]);
        let mut first = oc.log_start(&pods);
        // Solange der Befehl läuft, ist ein zweiter Start ein eigener Eintrag.
        let second = oc.log_start(&pods);
        assert_ne!(second.id, first.id);
        first.finish(Some(0), None);
        oc.log_start(&Oc::args(None, &["get", "services"])).finish(Some(0), None);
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
        drop(oc.log_start(&Oc::args(None, &["get", "pod", "x", "--watch"])));
        let history = oc.history();
        assert!(history[0].duration_ms.is_some() && history[0].exit_code.is_none() && history[0].error.is_none());
        // Ein eingetragenes Ende bleibt stehen, wenn der Eintrag danach wegfällt.
        let mut failed = oc.log_start(&Oc::args(None, &["get", "services"]));
        failed.finish(Some(1), Some("verboten".into()));
        drop(failed);
        let history = oc.history();
        assert_eq!((history[0].exit_code, history[0].error.as_deref()), (Some(1), Some("verboten")));
    }

    #[test]
    fn commands_that_ran_side_by_side_end_up_in_one_entry() {
        let (tx, _) = broadcast::channel(16);
        let oc = Oc::new("oc".into(), tx);
        let pods = Oc::args(None, &["get", "pods"]);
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

    #[tokio::test]
    async fn the_fake_answers_and_logs_like_a_real_oc() {
        let (tx, mut rx) = broadcast::channel(16);
        let oc = Oc::fake(tx, |args| match args.last().map(String::as_str) {
            Some("ok") => FakeReply::ok("ja\n"),
            _ => FakeReply::err(1, "Error from server (Forbidden): pods is forbidden"),
        });
        assert_eq!(oc.run(&Oc::args(Some("dev"), &["get", "ok"])).await.unwrap(), "ja\n");
        let started = rx.recv().await.unwrap();
        assert!(matches!(&started, Event::Command(r) if r.command == "oc --context=dev get ok" && r.duration_ms.is_none()));
        let ended = rx.recv().await.unwrap();
        assert!(matches!(&ended, Event::Command(r) if r.exit_code == Some(0) && r.duration_ms.is_some() && r.error.is_none()));

        // Ein Exit-Code ungleich 0 geht durch `explain` und `classify`, wie bei einem echten `oc`.
        let e = oc.run(&Oc::args(None, &["get", "nein"])).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::Forbidden);
        assert_eq!(e.message, "Error from server (Forbidden): pods is forbidden");
        // Ohne Fehlerausgabe nennt der Fehler den Exit-Code.
        let quiet = Oc::fake(broadcast::channel(4).0, |_| FakeReply::err(3, ""));
        let e = quiet.run(&Oc::args(None, &["x"])).await.unwrap_err();
        assert!(e.message.starts_with("oc endete mit") && e.message.contains('3'), "{}", e.message);
        assert_eq!(quiet.history()[0].exit_code, Some(3));

        let history = oc.history();
        assert_eq!(history.len(), 2);
        assert_eq!((history[0].command.as_str(), history[0].exit_code), ("oc get nein", Some(1)));
        assert_eq!(history[0].error.as_deref(), Some("Error from server (Forbidden): pods is forbidden"));
        assert_eq!((history[1].exit_code, history[1].error.as_deref()), (Some(0), None));
    }

    #[test]
    fn the_fake_never_starts_a_process() {
        let oc = Oc::fake(broadcast::channel(4).0, |_| FakeReply::ok(""));
        let e = oc.start(&Oc::args(None, &["port-forward", "pod/x", ":8080"]), |_| {}).err().unwrap();
        assert_eq!(e.kind, ErrorKind::NotInstalled);
        let history = oc.history();
        assert_eq!((history[0].command.as_str(), history[0].error.as_deref()), ("oc port-forward pod/x :8080", Some("fake oc startet keine Prozesse")));
    }

    #[test]
    fn displays_commands_like_a_shell_line() {
        let (tx, _) = broadcast::channel(4);
        let oc = Oc::new("oc".into(), tx);
        let args = Oc::in_namespace("dev/api:6443/me", "payments-dev", &["get", "pods"], &["-o", "json"]);
        assert_eq!(oc.display(&args), "oc --context=dev/api:6443/me get pods --namespace=payments-dev -o json");
        let odd = Oc::args(None, &["patch", "x", "-p", r#"{"a":"b c"}"#]);
        assert_eq!(oc.display(&odd), r#"oc patch x -p '{"a":"b c"}'"#);
    }
}
