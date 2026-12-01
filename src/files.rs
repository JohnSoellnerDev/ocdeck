//! Dateien in einem Container: Ordner auflisten, Dateien lesen, schreiben, löschen und herunterladen.
//!
//! Alles läuft über `oc exec` mit einem kurzen `sh`-Skript im Container. Pfade gehen als
//! Argumente an das Skript und nie in den Skripttext, damit kein Dateiname als Befehl gelesen
//! wird. Die Skripte kommen mit dem aus, was busybox und die GNU-Werkzeuge gemeinsam haben
//! (`stat -c`, `head -c`, `tar`). Ein Container ohne Shell, etwa aus einem distroless-Image,
//! lässt sich so nicht ansehen; dann gibt es eine Meldung statt einer leeren Liste.

use std::{
    collections::HashMap,
    process::{ExitStatus, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::body::Bytes;
use futures_util::{stream, Stream, StreamExt};
use serde::Serialize;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    process::{Child, ChildStdout},
    task::JoinHandle,
};

use crate::oc::{classify, tidy_stderr, Oc, OcError, OcErrorKind, RUN_TIMEOUT};

/// So viel liest die Ansicht höchstens; größere Dateien gibt es nur zum Herunterladen.
pub const READ_LIMIT: u64 = 2 * 1024 * 1024;
/// Mehr Einträge zeigt ein Ordner nicht an.
const MAX_ENTRIES: usize = 5000;
/// Wie lange ein Download-Link gilt.
const TICKET_LIFETIME: Duration = Duration::from_secs(60);
/// Hochladen darf dauern; der Rest hat die übliche Wartezeit von `oc`.
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// Listet die Ordner aus den Argumenten. `.` steht für das Arbeitsverzeichnis des Containers.
/// Je Ordner eine Zeile `D pfad`, dann `S modus größe zeit nutzer gruppe uid gid name` je Eintrag
/// (ohne `stat`: `F art name`), dann `L art name` je Verweis mit dem, worauf er zeigt.
/// `X grund`, wenn sich der Ordner nicht lesen lässt.
const LIST: &str = r#"for d do
  [ "$d" = . ] && d=$(pwd)
  printf 'D %s\n' "$d"
  if ! cd "$d" 2>/dev/null; then
    if [ ! -e "$d" ]; then echo X missing; elif [ ! -d "$d" ]; then echo X notdir; else echo X denied; fi
    continue
  fi
  [ -r . ] || { echo X denied; continue; }
  if command -v stat >/dev/null 2>&1; then
    stat -c 'S %f %s %Y %U %G %u %g %n' -- * .[!.]* ..?* 2>/dev/null
  else
    for f in * .[!.]* ..?*; do
      if [ -L "$f" ]; then echo "F l $f"; elif [ -d "$f" ]; then echo "F d $f"; elif [ -e "$f" ]; then echo "F f $f"; fi
    done
  fi
  for f in * .[!.]* ..?*; do
    [ -L "$f" ] || continue
    if [ -d "$f" ]; then echo "L d $f"; elif [ -e "$f" ]; then echo "L f $f"; else echo "L x $f"; fi
  done
done"#;

/// Liest eine Datei: zuerst eine Zeile `größe zeit beschreibbar`, danach höchstens `$2 + 1` Bytes
/// Inhalt. Ist die Datei laut `stat` größer als `$2`, kommt kein Inhalt. Dateien unter /proc
/// melden die Größe 0, deshalb entscheidet sonst die gelesene Menge.
const READ: &str = r#"f=$1
if [ -d "$f" ]; then echo ocdeck:isdir >&2; exit 3; fi
if [ ! -e "$f" ]; then echo ocdeck:missing >&2; exit 3; fi
if [ ! -f "$f" ]; then echo ocdeck:special >&2; exit 3; fi
if [ ! -r "$f" ]; then echo ocdeck:denied >&2; exit 3; fi
w=0; [ -w "$f" ] && w=1
s=$(stat -L -c '%s %Y' -- "$f" 2>/dev/null) || s='- -'
echo "$s $w"
case ${s%% *} in ''|*[!0-9]*) ;; *) [ "${s%% *}" -gt "$2" ] && exit 0 ;; esac
if command -v head >/dev/null 2>&1; then exec head -c "$(($2 + 1))" -- "$f"; else exec cat -- "$f"; fi"#;

/// Schreibt die Standardeingabe in die Datei `$1`. `$2` ist die Änderungszeit, die die Datei noch
/// haben muss (`-` = egal), `$3 = new` verlangt, dass es den Namen noch nicht gibt.
/// Danach `größe zeit` der geschriebenen Datei.
const WRITE: &str = r#"f=$1
if [ -d "$f" ]; then echo ocdeck:isdir >&2; exit 3; fi
if [ "$3" = new ] && { [ -e "$f" ] || [ -L "$f" ]; }; then echo ocdeck:exists >&2; exit 3; fi
if [ "$2" != - ] && command -v stat >/dev/null 2>&1 && [ "$(stat -L -c %Y -- "$f" 2>/dev/null)" != "$2" ]; then echo ocdeck:changed >&2; exit 3; fi
cat > "$f" || exit 3
stat -L -c '%s %Y' -- "$f" 2>/dev/null || echo '- -'"#;

/// Löscht `$1`; einen Ordner nur mit `$2 = 1`, dann samt Inhalt.
const DELETE: &str = r#"f=$1
if [ ! -e "$f" ] && [ ! -L "$f" ]; then echo ocdeck:missing >&2; exit 3; fi
if [ -d "$f" ] && [ ! -L "$f" ]; then
  [ "$2" = 1 ] || { echo ocdeck:isdir >&2; exit 3; }
  exec rm -rf -- "$f"
fi
exec rm -f -- "$f""#;

const MKDIR: &str = r#"if [ -e "$1" ] || [ -L "$1" ]; then echo ocdeck:exists >&2; exit 3; fi
exec mkdir -- "$1""#;

/// Gibt eine Datei aus (`$2 = 0`) oder einen Ordner als tar-Archiv (`$2 = 1`).
/// Mit `$3 = 1` wird nur geprüft, ob das gehen würde.
const OUT: &str = r#"f=$1
if [ ! -e "$f" ]; then echo ocdeck:missing >&2; exit 3; fi
if [ "$2" = 1 ]; then
  [ -d "$f" ] || { echo ocdeck:notdir >&2; exit 3; }
  command -v tar >/dev/null 2>&1 || { echo ocdeck:notar >&2; exit 3; }
else
  [ -f "$f" ] || { echo ocdeck:special >&2; exit 3; }
fi
[ -r "$f" ] || { echo ocdeck:denied >&2; exit 3; }
[ "$3" = 1 ] && exit 0
if [ "$2" = 1 ]; then cd "$f/.." && exec tar cf - "./${f##*/}"; fi
exec cat -- "$f""#;

/// Der Container, um den es geht.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub context: String,
    pub namespace: String,
    pub pod: String,
    pub container: Option<String>,
}

impl Target {
    /// Vollständige Argumente für `oc exec`, das `script` mit `args` ausführt.
    fn args(&self, stdin: bool, script: &str, args: &[&str]) -> Vec<String> {
        let ns = format!("--namespace={}", self.namespace);
        let pod = format!("pod/{}", self.pod);
        let container = self.container.as_ref().map(|c| format!("--container={c}"));
        let mut all = vec!["exec"];
        if stdin {
            all.push("--stdin");
        }
        all.extend([ns.as_str(), pod.as_str()]);
        if let Some(c) = &container {
            all.push(c);
        }
        // Das `sh` nach dem Skript wird zu `$0`; die Pfade folgen als `$1`, `$2` ...
        all.extend(["--", "sh", "-c", script, "sh"]);
        all.extend(args);
        Oc::full_args(Some(&self.context), &all)
    }
}

/// Ein absoluter Pfad ohne Steuerzeichen. Zeilenumbrüche würden die Ausgabe der Skripte zerlegen.
pub fn valid_path(path: &str) -> bool {
    path.starts_with('/') && path.len() <= 4096 && !path.chars().any(char::is_control)
}

/// Ein Pfad, an dem geschrieben, angelegt oder gelöscht werden darf: nicht die Wurzel, ohne
/// `.` und `..` und ohne Schrägstrich am Ende, damit klar ist, was gemeint ist.
pub fn changeable_path(path: &str) -> bool {
    valid_path(path) && path.len() > 1 && path[1..].split('/').all(|part| !part.is_empty() && part != "." && part != "..")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Dir,
    File,
    /// Gerät, Pipe, Socket.
    Other,
    /// Ein Verweis, dessen Ziel es nicht gibt.
    Broken,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Entry {
    pub name: String,
    /// Bei einem Verweis die Art seines Ziels.
    pub kind: Kind,
    pub link: bool,
    pub size: Option<u64>,
    /// Sekunden seit 1970.
    pub modified: Option<u64>,
    /// Rechte wie bei `ls -l`, etwa `rw-r--r--`.
    pub mode: Option<String>,
    pub user: Option<String>,
    pub group: Option<String>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Listing {
    pub path: String,
    pub entries: Vec<Entry>,
    pub error: Option<String>,
    /// Es gab mehr Einträge, als angezeigt werden.
    pub truncated: bool,
}

/// Rechte wie bei `ls -l` aus dem Modus, den `stat -c %f` liefert.
fn permissions(mode: u32) -> String {
    let mut out = String::with_capacity(9);
    for (shift, special, mark) in [(6, 0o4000, 's'), (3, 0o2000, 's'), (0, 0o1000, 't')] {
        let bits = (mode >> shift) & 0o7;
        out.push(if bits & 4 != 0 { 'r' } else { '-' });
        out.push(if bits & 2 != 0 { 'w' } else { '-' });
        out.push(match (bits & 1 != 0, mode & special != 0) {
            (true, true) => mark,
            (false, true) => mark.to_ascii_uppercase(),
            (true, false) => 'x',
            (false, false) => '-',
        });
    }
    out
}

/// Der Name, oder die Nummer, wenn es zu ihr keinen Namen gibt (auf OpenShift die Regel).
fn known(name: &str, id: &str) -> Option<String> {
    [name, id].into_iter().find(|f| !f.is_empty() && *f != "-" && *f != "UNKNOWN").map(str::to_string)
}

/// Eine Zeile `S modus größe zeit nutzer gruppe uid gid name`.
fn parse_stat(line: &str) -> Option<Entry> {
    let mut parts = line.splitn(8, ' ');
    let (mode, size, modified, user, group) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?, parts.next()?);
    let (uid, gid, name) = (parts.next()?, parts.next()?, parts.next()?);
    let mode = u32::from_str_radix(mode, 16).ok()?;
    let (kind, link) = match mode & 0o170000 {
        0o040000 => (Kind::Dir, false),
        0o100000 => (Kind::File, false),
        // Worauf der Verweis zeigt, steht in einer eigenen Zeile weiter unten.
        0o120000 => (Kind::Broken, true),
        _ => (Kind::Other, false),
    };
    Some(Entry {
        name: name.to_string(),
        kind,
        link,
        size: size.parse().ok(),
        modified: modified.parse().ok(),
        mode: Some(permissions(mode)),
        user: known(user, uid),
        group: known(group, gid),
    })
}

/// Eine Zeile `F art name`, wenn es im Container kein `stat` gibt.
fn parse_plain(line: &str) -> Option<Entry> {
    let (kind, name) = line.split_once(' ')?;
    let (kind, link) = match kind {
        "d" => (Kind::Dir, false),
        "l" => (Kind::Broken, true),
        _ => (Kind::File, false),
    };
    Some(Entry { name: name.to_string(), kind, link, size: None, modified: None, mode: None, user: None, group: None })
}

fn listing_error(code: &str) -> String {
    match code {
        "missing" => "Diesen Ordner gibt es nicht (mehr).",
        "notdir" => "Das ist kein Ordner.",
        _ => "Der Benutzer im Container darf diesen Ordner nicht lesen.",
    }
    .to_string()
}

/// Zerlegt die Ausgabe von `LIST` in einzelne Ordner.
pub fn parse_listing(out: &str) -> Vec<Listing> {
    let mut listings: Vec<Listing> = Vec::new();
    let mut targets: Vec<HashMap<String, Kind>> = Vec::new();
    for line in out.lines() {
        if let Some(path) = line.strip_prefix("D ") {
            listings.push(Listing { path: path.to_string(), entries: Vec::new(), error: None, truncated: false });
            targets.push(HashMap::new());
            continue;
        }
        let (Some(listing), Some(links)) = (listings.last_mut(), targets.last_mut()) else { continue };
        if let Some(code) = line.strip_prefix("X ") {
            listing.error = Some(listing_error(code));
        } else if let Some(entry) = line.strip_prefix("S ").and_then(parse_stat) {
            listing.entries.push(entry);
        } else if let Some(entry) = line.strip_prefix("F ").and_then(parse_plain) {
            listing.entries.push(entry);
        } else if let Some((kind, name)) = line.strip_prefix("L ").and_then(|l| l.split_once(' ')) {
            let kind = match kind {
                "d" => Kind::Dir,
                "f" => Kind::File,
                _ => Kind::Broken,
            };
            links.insert(name.to_string(), kind);
        }
    }
    for (listing, links) in listings.iter_mut().zip(targets) {
        for entry in listing.entries.iter_mut().filter(|e| e.link) {
            entry.kind = links.get(&entry.name).copied().unwrap_or(Kind::Broken);
        }
        // Ordner zuerst, dann nach Namen ohne Rücksicht auf Groß- und Kleinschreibung.
        listing.entries.sort_by(|a, b| {
            (a.kind != Kind::Dir, a.name.to_lowercase(), &a.name).cmp(&(b.kind != Kind::Dir, b.name.to_lowercase(), &b.name))
        });
        if listing.entries.len() > MAX_ENTRIES {
            listing.entries.truncate(MAX_ENTRIES);
            listing.truncated = true;
        }
    }
    listings
}

/// Übersetzt die Fehlerausgabe der Skripte und von `oc exec` in eine Meldung.
pub fn explain(stderr: &str, status: Option<ExitStatus>) -> OcError {
    let marker = stderr.lines().find_map(|l| l.trim().strip_prefix("ocdeck:"));
    let (kind, message) = match marker {
        Some("missing") => (OcErrorKind::NotFound, "Das gibt es im Container nicht (mehr)."),
        Some("isdir") => (OcErrorKind::Other, "Das ist ein Ordner."),
        Some("notdir") => (OcErrorKind::Other, "Das ist kein Ordner."),
        Some("special") => (OcErrorKind::Other, "Das ist keine gewöhnliche Datei, sondern zum Beispiel ein Gerät oder eine Pipe."),
        Some("denied") => (OcErrorKind::Forbidden, "Der Benutzer im Container darf diese Datei nicht lesen."),
        Some("exists") => (OcErrorKind::Conflict, "Unter diesem Namen gibt es schon etwas."),
        Some("changed") => (OcErrorKind::Conflict, "Die Datei wurde inzwischen im Container geändert."),
        Some("notar") => (OcErrorKind::Other, "Im Container fehlt tar, deshalb lassen sich Ordner nicht als Ganzes herunterladen."),
        _ => {
            let s = stderr.to_lowercase();
            if s.contains("executable file not found") || s.contains("no such file or directory: unknown") {
                (
                    OcErrorKind::Other,
                    "Dieser Container hat keine Shell (sh), zum Beispiel weil sein Image distroless ist. Ohne Shell kann ocdeck seine Dateien nicht anzeigen.",
                )
            } else if s.contains("read-only file system") {
                (
                    OcErrorKind::Forbidden,
                    "Hier ist das Dateisystem schreibgeschützt. Eingebundene ConfigMaps und Secrets lassen sich im Pod nicht ändern.",
                )
            } else if s.contains("permission denied") || s.contains("operation not permitted") {
                (OcErrorKind::Forbidden, "Der Benutzer im Container darf das hier nicht.")
            } else if s.contains("no space left on device") || s.contains("disk quota exceeded") {
                (OcErrorKind::Other, "Im Container ist kein Platz mehr frei.")
            } else if s.contains("container not found") || s.contains("completed pod") || s.contains("is not running") {
                (OcErrorKind::Other, "Der Container läuft gerade nicht.")
            } else {
                let message = match tidy_stderr(stderr) {
                    m if m.is_empty() => status.map(|s| format!("oc endete mit {s}")).unwrap_or_else(|| "oc ist gescheitert.".into()),
                    m => m,
                };
                return OcError { kind: classify(stderr), message };
            }
        }
    };
    OcError { kind, message: message.to_string() }
}

fn split_stat(line: &str) -> (Option<u64>, Option<u64>) {
    let mut parts = line.split_whitespace();
    (parts.next().and_then(|s| s.parse().ok()), parts.next().and_then(|s| s.parse().ok()))
}

async fn exec(oc: &Oc, target: &Target, script: &str, args: &[&str]) -> Result<Vec<u8>, OcError> {
    let full = target.args(false, script, args);
    let full: Vec<&str> = full.iter().map(String::as_str).collect();
    // Der Kontext steckt schon in den Argumenten.
    oc.run_raw(RUN_TIMEOUT, None, &full, |stderr, status| explain(stderr, Some(status))).await
}

/// Listet Ordner; ohne Pfad das Arbeitsverzeichnis des Containers.
pub async fn list(oc: &Oc, target: &Target, paths: &[&str]) -> Result<Vec<Listing>, OcError> {
    let paths = if paths.is_empty() { &["."][..] } else { paths };
    let out = exec(oc, target, LIST, paths).await?;
    Ok(parse_listing(&String::from_utf8_lossy(&out)))
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Content {
    pub path: String,
    pub size: Option<u64>,
    pub modified: Option<u64>,
    /// Darf der Benutzer im Container die Datei ändern?
    pub writable: bool,
    /// Größer als `READ_LIMIT`; dann fehlt `text`.
    pub too_large: bool,
    /// Kein Text (Nullbytes oder kein gültiges UTF-8); dann fehlt `text`.
    pub binary: bool,
    pub text: Option<String>,
}

/// Wertet die Ausgabe von `READ` aus.
pub fn parse_content(path: &str, out: &[u8]) -> Content {
    let (header, body) = match out.iter().position(|b| *b == b'\n') {
        Some(at) => (&out[..at], &out[at + 1..]),
        None => (out, &[][..]),
    };
    let header = String::from_utf8_lossy(header);
    let (size, modified) = split_stat(&header);
    let writable = header.split_whitespace().nth(2) == Some("1");
    let too_large = size.is_some_and(|s| s > READ_LIMIT) || body.len() as u64 > READ_LIMIT;
    let sample = &body[..body.len().min(8192)];
    let text = if too_large || sample.contains(&0) { None } else { std::str::from_utf8(body).ok().map(str::to_string) };
    Content {
        path: path.to_string(),
        // Dateien unter /proc melden 0 Bytes; dann zählt, was tatsächlich kam.
        size: match size {
            Some(0) if !body.is_empty() => Some(body.len() as u64),
            other => other,
        },
        modified,
        writable,
        too_large,
        binary: !too_large && text.is_none(),
        text,
    }
}

pub async fn read(oc: &Oc, target: &Target, path: &str) -> Result<Content, OcError> {
    let out = exec(oc, target, READ, &[path, &READ_LIMIT.to_string()]).await?;
    Ok(parse_content(path, &out))
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Written {
    pub size: Option<u64>,
    pub modified: Option<u64>,
}

/// Schreibt `body` in die Datei. `expect` ist die Änderungszeit, die die Datei beim Laden hatte:
/// Hat sie sich seitdem geändert, wird nichts geschrieben. `new` verlangt eine neue Datei.
pub async fn write<S, E>(
    oc: &Oc,
    target: &Target,
    path: &str,
    expect: Option<u64>,
    new: bool,
    body: S,
) -> Result<Written, OcError>
where
    S: Stream<Item = Result<Bytes, E>> + Send + Unpin + 'static,
    E: std::fmt::Display + Send + 'static,
{
    let expect = expect.map(|e| e.to_string()).unwrap_or_else(|| "-".into());
    let full = target.args(true, WRITE, &[path, &expect, if new { "new" } else { "replace" }]);
    let id = oc.log_start(&full);
    let started = Instant::now();
    let mut command = oc.command(&full);
    command.stdin(Stdio::piped());
    let mut child = command.spawn().map_err(|e| {
        let message = format!("`{}` ließ sich nicht starten: {e}", oc.bin());
        oc.log_finish(id, None, started.elapsed(), Some(message.clone()));
        OcError { kind: OcErrorKind::NotInstalled, message }
    })?;
    let mut stdin = child.stdin.take().expect("Standardeingabe ist umgeleitet");
    // Der Inhalt fließt Stück für Stück durch, auch bei großen Dateien.
    let feed = tokio::spawn(async move {
        let mut body = body;
        while let Some(chunk) = body.next().await {
            let chunk = chunk.map_err(|e| e.to_string())?;
            if stdin.write_all(&chunk).await.is_err() {
                // Das Skript hat schon aufgehört, etwa weil es die Datei schon gibt. Seine Meldung zählt.
                return Ok(());
            }
        }
        // Mit dem Schließen der Eingabe endet `cat` im Container.
        drop(stdin);
        Ok::<(), String>(())
    });
    let output = match tokio::time::timeout(UPLOAD_TIMEOUT, child.wait_with_output()).await {
        Ok(Ok(o)) => o,
        Ok(Err(e)) => {
            let message = format!("Fehler beim Warten auf oc: {e}");
            oc.log_finish(id, None, started.elapsed(), Some(message.clone()));
            return Err(OcError::other(message));
        }
        Err(_) => {
            let message = format!("Nach {} Minuten abgebrochen", UPLOAD_TIMEOUT.as_secs() / 60);
            oc.log_finish(id, None, started.elapsed(), Some(message.clone()));
            return Err(OcError { kind: OcErrorKind::Unreachable, message });
        }
    };
    if !output.status.success() {
        let error = explain(&String::from_utf8_lossy(&output.stderr), Some(output.status));
        oc.log_finish(id, output.status.code(), started.elapsed(), Some(error.message.clone()));
        return Err(error);
    }
    if let Ok(Err(e)) = feed.await {
        let message = format!("Die Übertragung brach ab, die Datei im Container ist unvollständig: {e}");
        oc.log_finish(id, output.status.code(), started.elapsed(), Some(message.clone()));
        return Err(OcError::other(message));
    }
    oc.log_finish(id, output.status.code(), started.elapsed(), None);
    let (size, modified) = split_stat(&String::from_utf8_lossy(&output.stdout));
    Ok(Written { size, modified })
}

pub async fn delete(oc: &Oc, target: &Target, path: &str, recursive: bool) -> Result<(), OcError> {
    exec(oc, target, DELETE, &[path, if recursive { "1" } else { "0" }]).await.map(|_| ())
}

pub async fn mkdir(oc: &Oc, target: &Target, path: &str) -> Result<(), OcError> {
    exec(oc, target, MKDIR, &[path]).await.map(|_| ())
}

/// Was ein Download-Link liefert.
#[derive(Clone, Debug)]
pub struct Download {
    pub target: Target,
    pub path: String,
    /// Ein Ordner kommt als tar-Archiv.
    pub dir: bool,
}

impl Download {
    /// Dateiname für den Browser.
    pub fn file_name(&self) -> String {
        let base = self.path.rsplit('/').find(|p| !p.is_empty()).unwrap_or("datei");
        if self.dir {
            format!("{base}.tar")
        } else {
            base.to_string()
        }
    }

    fn args(&self, dry: bool) -> Vec<String> {
        self.target.args(false, OUT, &[&self.path, if self.dir { "1" } else { "0" }, if dry { "1" } else { "0" }])
    }
}

/// Download-Links für den Browser. Ein Link `<a download>` kann keinen Kopf mit dem Token tragen,
/// deshalb gibt es je Download einen Schein, der nur einmal und nur kurz gilt.
#[derive(Default)]
pub struct Tickets(Mutex<HashMap<String, (Instant, Download)>>);

impl Tickets {
    pub fn issue(&self, download: Download) -> String {
        let ticket = uuid::Uuid::new_v4().simple().to_string();
        let mut map = self.0.lock().unwrap();
        map.retain(|_, (at, _)| at.elapsed() < TICKET_LIFETIME);
        map.insert(ticket.clone(), (Instant::now(), download));
        ticket
    }

    pub fn redeem(&self, ticket: &str) -> Option<Download> {
        let (at, download) = self.0.lock().unwrap().remove(ticket)?;
        (at.elapsed() < TICKET_LIFETIME).then_some(download)
    }
}

/// Prüft, ob sich der Download starten lässt, damit Fehler in der Oberfläche erscheinen und
/// nicht erst als abgebrochener Download im Browser.
pub async fn check_download(oc: &Oc, download: &Download) -> Result<(), OcError> {
    let full = download.args(true);
    let full: Vec<&str> = full.iter().map(String::as_str).collect();
    oc.run_raw(RUN_TIMEOUT, None, &full, |stderr, status| explain(stderr, Some(status))).await.map(|_| ())
}

/// Liest höchstens `cap` Bytes und verwirft den Rest, damit der Prozess nie an einer vollen Pipe hängt.
fn drain<R: AsyncRead + Unpin + Send + 'static>(mut reader: R, cap: usize) -> JoinHandle<String> {
    tokio::spawn(async move {
        let mut kept = Vec::new();
        let mut buffer = [0u8; 4096];
        while let Ok(n) = reader.read(&mut buffer).await {
            if n == 0 {
                break;
            }
            let room = cap.saturating_sub(kept.len());
            kept.extend_from_slice(&buffer[..n.min(room)]);
        }
        String::from_utf8_lossy(&kept).into_owned()
    })
}

/// Hält einen laufenden Download und trägt ihn ins Befehlsprotokoll ein, sobald er endet,
/// auch wenn der Browser vorher abbricht.
struct Pump {
    oc: Arc<Oc>,
    id: u64,
    started: Instant,
    child: Child,
    stdout: ChildStdout,
    stderr: Option<JoinHandle<String>>,
    first: Option<Bytes>,
    done: bool,
}

impl Pump {
    async fn finish(&mut self) {
        self.done = true;
        let status = self.child.wait().await.ok();
        let stderr = match self.stderr.take() {
            Some(handle) => handle.await.unwrap_or_default(),
            None => String::new(),
        };
        let failed = status.is_none_or(|s| !s.success());
        let message = failed.then(|| explain(&stderr, status).message);
        self.oc.log_finish(self.id, status.and_then(|s| s.code()), self.started.elapsed(), message);
    }

    async fn next(mut self) -> Option<(Result<Bytes, std::io::Error>, Self)> {
        if let Some(first) = self.first.take() {
            return Some((Ok(first), self));
        }
        if self.done {
            return None;
        }
        let mut buffer = vec![0u8; 64 * 1024];
        match self.stdout.read(&mut buffer).await {
            Ok(0) => {
                self.finish().await;
                None
            }
            Ok(n) => {
                buffer.truncate(n);
                Some((Ok(Bytes::from(buffer)), self))
            }
            Err(e) => {
                self.finish().await;
                Some((Err(e), self))
            }
        }
    }
}

impl Drop for Pump {
    fn drop(&mut self) {
        // Der Browser hat abgebrochen; `kill_on_drop` beendet `oc exec`.
        if !self.done {
            self.oc.log_finish(self.id, None, self.started.elapsed(), Some("Download abgebrochen".into()));
        }
    }
}

/// Startet den Download und liefert den Inhalt als Strom. Scheitert der Befehl, bevor das erste
/// Byte kommt, gibt es stattdessen den Fehler.
pub async fn download(
    oc: Arc<Oc>,
    download: &Download,
) -> Result<impl Stream<Item = Result<Bytes, std::io::Error>> + Send + 'static, OcError> {
    let full = download.args(false);
    let id = oc.log_start(&full);
    let started = Instant::now();
    let mut child = oc.command(&full).spawn().map_err(|e| {
        let message = format!("`{}` ließ sich nicht starten: {e}", oc.bin());
        oc.log_finish(id, None, started.elapsed(), Some(message.clone()));
        OcError { kind: OcErrorKind::NotInstalled, message }
    })?;
    let mut stdout = child.stdout.take().expect("Ausgabe ist umgeleitet");
    let stderr = drain(child.stderr.take().expect("Fehlerausgabe ist umgeleitet"), 16 * 1024);
    let mut first = vec![0u8; 64 * 1024];
    let read = tokio::time::timeout(RUN_TIMEOUT, stdout.read(&mut first)).await;
    let mut pump = Pump { oc, id, started, child, stdout, stderr: Some(stderr), first: None, done: false };
    match read {
        Ok(Ok(0)) => {
            // Leere Datei oder ein Fehler vor dem ersten Byte.
            let status = pump.child.wait().await.ok();
            if status.is_none_or(|s| !s.success()) {
                let stderr = pump.stderr.take().expect("noch nicht gelesen").await.unwrap_or_default();
                let error = explain(&stderr, status);
                pump.done = true;
                pump.oc.log_finish(id, status.and_then(|s| s.code()), started.elapsed(), Some(error.message.clone()));
                return Err(error);
            }
            pump.finish().await;
        }
        Ok(Ok(n)) => {
            first.truncate(n);
            pump.first = Some(Bytes::from(first));
        }
        Ok(Err(e)) => {
            pump.done = true;
            let message = format!("Fehler beim Lesen von oc: {e}");
            pump.oc.log_finish(id, None, started.elapsed(), Some(message.clone()));
            return Err(OcError::other(message));
        }
        Err(_) => {
            pump.done = true;
            let message = format!("Keine Antwort nach {} Sekunden", RUN_TIMEOUT.as_secs());
            pump.oc.log_finish(id, None, started.elapsed(), Some(message.clone()));
            return Err(OcError { kind: OcErrorKind::Unreachable, message });
        }
    }
    Ok(stream::unfold(pump, Pump::next))
}

/// `Content-Disposition` für einen Dateinamen mit beliebigen Zeichen (RFC 6266 und 5987).
pub fn content_disposition(name: &str) -> String {
    let plain: String =
        name.chars().map(|c| if c.is_ascii_graphic() && c != '"' && c != '\\' || c == ' ' { c } else { '_' }).collect();
    let mut encoded = String::new();
    for byte in name.bytes() {
        if byte.is_ascii_alphanumeric() || b"!#$&+-.^_`|~".contains(&byte) {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    format!("attachment; filename=\"{plain}\"; filename*=UTF-8''{encoded}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_are_absolute_and_free_of_control_characters() {
        assert!(valid_path("/"));
        assert!(valid_path("/app/config/application.yaml"));
        assert!(valid_path("/data/mit leerzeichen/ä.txt"));
        assert!(!valid_path("app"));
        assert!(!valid_path("/a\nb"));
        assert!(!valid_path(""));

        assert!(changeable_path("/app/data/neu.txt"));
        assert!(!changeable_path("/"));
        assert!(!changeable_path("/app/"));
        assert!(!changeable_path("/app/../etc"));
        assert!(!changeable_path("/app//x"));
        assert!(!changeable_path("/app/."));
    }

    #[test]
    fn exec_passes_paths_as_arguments() {
        let target = Target { context: "dev".into(), namespace: "ns".into(), pod: "api-1".into(), container: Some("app".into()) };
        let args = target.args(true, "cat > \"$1\"", &["/tmp/$(rm -rf /)"]);
        assert_eq!(
            args,
            ["--context=dev", "exec", "--stdin", "--namespace=ns", "pod/api-1", "--container=app", "--", "sh", "-c", "cat > \"$1\"", "sh", "/tmp/$(rm -rf /)"]
        );
    }

    #[test]
    fn listings_are_parsed_sorted_and_links_resolved() {
        let out = "D /app/config\n\
            S a1ff 23 1796158523 root UNKNOWN 0 1000 application.yaml\n\
            S 45ed 4096 1796158523 root UNKNOWN 0 1000 ..2026_12_01\n\
            S a1ff 32 1796158523 root UNKNOWN 0 1000 ..data\n\
            S 81a4 52 1796158536 UNKNOWN UNKNOWN 1000680000 1000 Notes mit Leerzeichen.md\n\
            S 2190 0 1796158536 root root 0 0 tty\n\
            S a1ff 7 1796158536 root root 0 0 kaputt\n\
            L f application.yaml\n\
            L d ..data\n\
            L x kaputt\n\
            D /root\n\
            X denied\n";
        let listings = parse_listing(out);
        assert_eq!(listings.len(), 2);
        let names: Vec<&str> = listings[0].entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["..2026_12_01", "..data", "application.yaml", "kaputt", "Notes mit Leerzeichen.md", "tty"]);
        let entry = |name: &str| listings[0].entries.iter().find(|e| e.name == name).unwrap();
        assert_eq!((entry("..data").kind, entry("..data").link), (Kind::Dir, true));
        assert_eq!((entry("application.yaml").kind, entry("application.yaml").link), (Kind::File, true));
        assert_eq!(entry("kaputt").kind, Kind::Broken);
        assert_eq!(entry("tty").kind, Kind::Other);
        let notes = entry("Notes mit Leerzeichen.md");
        assert_eq!((notes.size, notes.modified, notes.mode.as_deref()), (Some(52), Some(1796158536), Some("rw-r--r--")));
        assert_eq!((notes.user.as_deref(), notes.group.as_deref()), (Some("1000680000"), Some("1000")));
        assert_eq!((entry("tty").user.as_deref(), entry("tty").group.as_deref()), (Some("root"), Some("root")));
        assert_eq!(entry("..2026_12_01").mode.as_deref(), Some("rwxr-sr-x"));
        assert!(listings[1].entries.is_empty());
        assert!(listings[1].error.as_deref().unwrap().contains("nicht lesen"));
    }

    #[test]
    fn listings_work_without_stat() {
        let listings = parse_listing("D /\nF d bin\nF f init\nF l lib\nL d lib\n");
        let kinds: Vec<(&str, Kind, bool)> = listings[0].entries.iter().map(|e| (e.name.as_str(), e.kind, e.link)).collect();
        assert_eq!(kinds, [("bin", Kind::Dir, false), ("lib", Kind::Dir, true), ("init", Kind::File, false)]);
        assert_eq!(listings[0].entries[0].size, None);
    }

    #[test]
    fn content_is_text_binary_or_too_large() {
        let text = parse_content("/a", b"11 1796158495 1\nhello\nworld");
        assert_eq!(text.text.as_deref(), Some("hello\nworld"));
        assert_eq!((text.size, text.modified, text.writable, text.binary, text.too_large), (Some(11), Some(1796158495), true, false, false));

        let proc = parse_content("/proc/self/status", b"0 1796158495 0\nName:\thead\n");
        assert_eq!((proc.size, proc.writable), (Some(11), false));

        let binary = parse_content("/b", b"4 1 1\n\x00\x01\x02\x03");
        assert!(binary.binary && binary.text.is_none());

        let large = parse_content("/c", format!("{} 1 1\n", READ_LIMIT + 1).as_bytes());
        assert!(large.too_large && !large.binary && large.text.is_none());

        let mut long = b"0 1 0\n".to_vec();
        long.extend(std::iter::repeat_n(b'x', READ_LIMIT as usize + 1));
        assert!(parse_content("/proc/x", &long).too_large);

        let unknown = parse_content("/d", b"- - 1\nok");
        assert_eq!((unknown.size, unknown.modified, unknown.text.as_deref()), (None, None, Some("ok")));
    }

    #[test]
    fn errors_say_what_went_wrong() {
        let msg = |stderr: &str| explain(stderr, None);
        assert_eq!(msg("ocdeck:missing\ncommand terminated with exit code 3").kind, OcErrorKind::NotFound);
        assert_eq!(msg("ocdeck:changed\n").kind, OcErrorKind::Conflict);
        assert_eq!(msg("ocdeck:exists\n").kind, OcErrorKind::Conflict);
        let ro = msg("sh: 1: cannot create /app/config/application.yaml: Read-only file system\ncommand terminated with exit code 2");
        assert!(ro.message.contains("schreibgeschützt"));
        assert_eq!(msg("sh: can't create /app/x: Permission denied").kind, OcErrorKind::Forbidden);
        let shell = msg(r#"error: Internal error occurred: error executing command in container: failed to exec in container: failed to start exec "7a": OCI runtime exec failed: exec failed: unable to start container process: exec: "sh": executable file not found in $PATH"#);
        assert!(shell.message.contains("keine Shell"));
        assert!(msg(r#"error: unable to upgrade connection: container not found ("worker")"#).message.contains("läuft gerade nicht"));
        assert_eq!(msg("error: You must be logged in to the server (Unauthorized)").kind, OcErrorKind::Unauthorized);
    }

    #[test]
    fn download_names_and_headers() {
        let target = Target { context: "c".into(), namespace: "n".into(), pod: "p".into(), container: None };
        let file = Download { target: target.clone(), path: "/app/data/Bericht März.csv".into(), dir: false };
        assert_eq!(file.file_name(), "Bericht März.csv");
        assert_eq!(Download { target, path: "/app/config".into(), dir: true }.file_name(), "config.tar");
        assert_eq!(
            content_disposition("Bericht März.csv"),
            "attachment; filename=\"Bericht M_rz.csv\"; filename*=UTF-8''Bericht%20M%C3%A4rz.csv"
        );
        assert_eq!(content_disposition("a\"b"), "attachment; filename=\"a_b\"; filename*=UTF-8''a%22b");
    }

    #[test]
    fn tickets_are_single_use() {
        let tickets = Tickets::default();
        let target = Target { context: "c".into(), namespace: "n".into(), pod: "p".into(), container: None };
        let ticket = tickets.issue(Download { target, path: "/x".into(), dir: false });
        assert_eq!(tickets.redeem(&ticket).map(|d| d.path), Some("/x".into()));
        assert!(tickets.redeem(&ticket).is_none());
        assert!(tickets.redeem("unbekannt").is_none());
    }
}
