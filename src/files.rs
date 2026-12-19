//! Files in a container. Lists folders, and reads, writes, deletes and downloads files.
//!
//! Everything goes through `oc exec` with a short `sh` script in the container. Paths go to the
//! script as arguments and never into the script text, so no file name is read as a command. The
//! scripts get by with what busybox and the GNU tools have in common (`stat -c`, `head -c`, `tar`).
//! A container without a shell, for example from a distroless image, can't be looked at this way.
//! Then there is a message instead of an empty list.

use std::{
    collections::HashMap,
    process::ExitStatus,
    sync::Mutex,
    time::{Duration, Instant},
};

use axum::body::Bytes;
use futures_util::{stream, Stream, StreamExt};
use serde::Serialize;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::{Child, ChildStdout},
};

use crate::{
    kube::PodContainer,
    oc::{missing_shell, wait_output, waiting_failed, with_stdin, LogEntry, Oc, Stderr, RUN_TIMEOUT},
    Error, ErrorKind,
};

/// The most the view reads. Larger files can only be downloaded.
const READ_LIMIT: u64 = 2 * 1024 * 1024;
/// A folder shows no more entries than this.
const MAX_ENTRIES: usize = 5000;
/// How much a download reads from `oc exec` at once.
const CHUNK: usize = 64 * 1024;
/// How long a download link is valid.
const TICKET_LIFETIME: Duration = Duration::from_secs(60);
/// Uploading may take a while. The rest has the usual time limit of `oc`.
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// Lists the folders from the arguments. `.` stands for the container's working directory.
/// Per folder one line `D path`, then `S mode size time user group uid gid name` per entry
/// (without `stat`, `F kind name`), then `L kind name` per link with what it points to.
/// `X reason` if the folder can't be read. The script writes names with `printf`, because `echo`
/// in dash interprets backslashes in them.
const LIST: &str = r#"w=$(pwd)
for d do
  [ "$d" = . ] && d=$w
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
      if [ -L "$f" ]; then k=l; elif [ -d "$f" ]; then k=d; elif [ -e "$f" ]; then k=f; else continue; fi
      printf 'F %s %s\n' "$k" "$f"
    done
  fi
  for f in * .[!.]* ..?*; do
    [ -L "$f" ] || continue
    if [ -d "$f" ]; then k=d; elif [ -e "$f" ]; then k=f; else k=x; fi
    printf 'L %s %s\n' "$k" "$f"
  done
done"#;

/// Reads a file. First a line `size time writable`, then at most `$2 + 1` bytes of content. If
/// `stat` says the file is larger than `$2`, no content comes. Files under /proc report size 0, so
/// otherwise the amount read decides.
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

/// Writes the standard input to the file `$1`. `$2` is the modification time the file must still
/// have (`-` means any). `$3 = new` requires that the name doesn't exist yet.
/// Then prints `size time` of the written file.
const WRITE: &str = r#"f=$1
if [ -d "$f" ]; then echo ocdeck:isdir >&2; exit 3; fi
if [ "$3" = new ] && { [ -e "$f" ] || [ -L "$f" ]; }; then echo ocdeck:exists >&2; exit 3; fi
if [ "$2" != - ] && command -v stat >/dev/null 2>&1 && [ "$(stat -L -c %Y -- "$f" 2>/dev/null)" != "$2" ]; then echo ocdeck:changed >&2; exit 3; fi
cat > "$f" || exit 3
stat -L -c '%s %Y' -- "$f" 2>/dev/null || echo '- -'"#;

/// Deletes `$1`. A folder only with `$2 = 1`, and then with its content.
const DELETE: &str = r#"f=$1
if [ ! -e "$f" ] && [ ! -L "$f" ]; then echo ocdeck:missing >&2; exit 3; fi
if [ -d "$f" ] && [ ! -L "$f" ]; then
  [ "$2" = 1 ] || { echo ocdeck:isdir >&2; exit 3; }
  exec rm -rf -- "$f"
fi
exec rm -f -- "$f""#;

const MKDIR: &str = r#"if [ -e "$1" ] || [ -L "$1" ]; then echo ocdeck:exists >&2; exit 3; fi
exec mkdir -- "$1""#;

/// Prints a file (`$2 = 0`) or a folder as a tar archive (`$2 = 1`).
/// With `$3 = 1` it only checks whether that would work.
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

/// The command that runs `script` with `args`. The `sh` after the script becomes `$0`. The paths
/// follow as `$1`, `$2` ...
fn sh<'a>(script: &'a str, args: &[&'a str]) -> Vec<&'a str> {
    [&["sh", "-c", script, "sh"], args].concat()
}

/// An absolute path without control characters. Line breaks would break up the scripts' output.
pub fn valid_path(path: &str) -> bool {
    path.starts_with('/') && path.len() <= 4096 && !path.chars().any(char::is_control)
}

/// A path where writing, creating or deleting is allowed. Not the root, without `.` and `..` and
/// without a slash at the end, so it is clear what is meant.
pub fn changeable_path(path: &str) -> bool {
    valid_path(path) && path.len() > 1 && path[1..].split('/').all(|part| !part.is_empty() && part != "." && part != "..")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Dir,
    File,
    /// Device, pipe, socket.
    Other,
    /// A link whose target doesn't exist.
    Broken,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Entry {
    pub name: String,
    /// For a link, the kind of its target.
    pub kind: Kind,
    pub link: bool,
    pub size: Option<u64>,
    /// Seconds since 1970.
    pub modified: Option<u64>,
    /// Permissions as in `ls -l`, for example `rw-r--r--`.
    pub mode: Option<String>,
    pub user: Option<String>,
    pub group: Option<String>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Listing {
    pub path: String,
    pub entries: Vec<Entry>,
    pub error: Option<String>,
    /// There were more entries than are shown.
    pub truncated: bool,
}

/// Permissions as in `ls -l` from the mode that `stat -c %f` returns.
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

/// The name, or the number if it has no name (the rule on OpenShift).
fn known(name: &str, id: &str) -> Option<String> {
    [name, id].into_iter().find(|f| !f.is_empty() && *f != "-" && *f != "UNKNOWN").map(str::to_string)
}

/// A line `S mode size time user group uid gid name`.
pub(crate) fn parse_stat(line: &str) -> Option<Entry> {
    let mut parts = line.splitn(8, ' ');
    let (mode, size, modified, user, group) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?, parts.next()?);
    let (uid, gid, name) = (parts.next()?, parts.next()?, parts.next()?);
    let mode = u32::from_str_radix(mode, 16).ok()?;
    let (kind, link) = match mode & 0o170000 {
        0o040000 => (Kind::Dir, false),
        0o100000 => (Kind::File, false),
        // What the link points to is in a line of its own further down.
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

/// A line `F kind name`, when the container has no `stat`.
pub(crate) fn parse_plain(line: &str) -> Option<Entry> {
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
        "missing" => "This folder doesn't exist (any more).",
        "notdir" => "This is not a folder.",
        _ => "The user in the container may not read this folder.",
    }
    .to_string()
}

/// Splits the output of `LIST` into single folders.
pub(crate) fn parse_listing(out: &str) -> Vec<Listing> {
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
        // Folders first, then by name, ignoring case.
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

/// Turns the error output of the scripts and of `oc exec` into a message.
fn explain(stderr: &str, status: ExitStatus) -> Error {
    let marker = stderr.lines().find_map(|l| l.trim().strip_prefix("ocdeck:"));
    let (kind, message) = match marker {
        Some("missing") => (ErrorKind::NotFound, "This doesn't exist in the container (any more)."),
        Some("isdir") => (ErrorKind::Other, "This is a folder."),
        Some("notdir") => (ErrorKind::Other, "This is not a folder."),
        Some("special") => (ErrorKind::Other, "This is not an ordinary file but, for example, a device or a pipe."),
        Some("denied") => (ErrorKind::Forbidden, "The user in the container may not read this file."),
        Some("exists") => (ErrorKind::Conflict, "Something with this name already exists."),
        Some("changed") => (ErrorKind::Conflict, "The file was changed in the container in the meantime."),
        Some("notar") => (ErrorKind::Other, "The container has no tar, so folders can't be downloaded as a whole."),
        _ => {
            let s = stderr.to_lowercase();
            if missing_shell(stderr) {
                (
                    ErrorKind::Other,
                    "This container has no shell (sh), for example because its image is distroless. Without a shell ocdeck can't show its files.",
                )
            } else if s.contains("read-only file system") {
                (ErrorKind::Forbidden, "The file system is read-only here. Mounted ConfigMaps and Secrets can't be changed in the pod.")
            } else if s.contains("permission denied") || s.contains("operation not permitted") {
                (ErrorKind::Forbidden, "The user in the container may not do that here.")
            } else if s.contains("no space left on device") || s.contains("disk quota exceeded") {
                (ErrorKind::Other, "There is no free space left in the container.")
            } else if s.contains("container not found") || s.contains("completed pod") || s.contains("is not running") {
                (ErrorKind::Other, "The container is not running right now.")
            } else {
                return crate::oc::explain(stderr, status);
            }
        }
    };
    Error::new(kind, message)
}

pub(crate) fn split_stat(line: &str) -> (Option<u64>, Option<u64>) {
    let mut parts = line.split_whitespace();
    (parts.next().and_then(|s| s.parse().ok()), parts.next().and_then(|s| s.parse().ok()))
}

async fn exec(oc: &Oc, target: &PodContainer, script: &str, args: &[&str]) -> Result<Vec<u8>, Error> {
    oc.run_raw(RUN_TIMEOUT, &target.exec(&[], &sh(script, args)), explain).await
}

/// Lists folders. Without a path, the container's working directory.
pub async fn list(oc: &Oc, target: &PodContainer, paths: &[&str]) -> Result<Vec<Listing>, Error> {
    let paths = if paths.is_empty() { &["."][..] } else { paths };
    let out = exec(oc, target, LIST, paths).await?;
    Ok(parse_listing(&String::from_utf8_lossy(&out)))
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Content {
    pub path: String,
    pub size: Option<u64>,
    pub modified: Option<u64>,
    /// May the user in the container change the file?
    pub writable: bool,
    /// Larger than `READ_LIMIT`. Then `text` is missing.
    pub too_large: bool,
    /// Not text (null bytes or no valid UTF-8). Then `text` is missing.
    pub binary: bool,
    pub text: Option<String>,
}

/// Reads the output of `READ`.
pub(crate) fn parse_content(path: &str, out: &[u8]) -> Content {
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
        // Files under /proc report 0 bytes. Then the bytes that arrived count.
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

pub async fn read(oc: &Oc, target: &PodContainer, path: &str) -> Result<Content, Error> {
    let out = exec(oc, target, READ, &[path, &READ_LIMIT.to_string()]).await?;
    Ok(parse_content(path, &out))
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Written {
    pub size: Option<u64>,
    pub modified: Option<u64>,
}

/// Writes `body` to the file. `expect` is the modification time the file had when it was loaded.
/// If it changed since then, nothing is written. `new` requires a new file.
pub async fn write<S, E>(oc: &Oc, target: &PodContainer, path: &str, expect: Option<u64>, new: bool, body: S) -> Result<Written, Error>
where
    S: Stream<Item = Result<Bytes, E>> + Send + Unpin + 'static,
    E: std::fmt::Display + Send + 'static,
{
    let expect = expect.map(|e| e.to_string()).unwrap_or_else(|| "-".into());
    let args = target.exec(&["--stdin"], &sh(WRITE, &[path, &expect, if new { "new" } else { "replace" }]));
    let (mut child, mut entry) = oc.start(&args, with_stdin)?;
    let mut stdin = child.stdin.take().expect("stdin is piped");
    // The content flows through piece by piece, also for large files.
    let feed = tokio::spawn(async move {
        let mut body = body;
        while let Some(chunk) = body.next().await {
            let chunk = chunk.map_err(|e| e.to_string())?;
            if stdin.write_all(&chunk).await.is_err() {
                // The script already stopped, for example because the file already exists. Its message counts.
                return Ok(());
            }
        }
        // Closing the input ends `cat` in the container.
        drop(stdin);
        Ok::<(), String>(())
    });
    let too_slow = format!("Cancelled after {} minutes", UPLOAD_TIMEOUT.as_secs() / 60);
    let output = wait_output(child, &mut entry, UPLOAD_TIMEOUT, too_slow, explain).await?;
    let code = output.status.code();
    if let Ok(Err(e)) = feed.await {
        let message = format!("The transfer broke off and the file in the container is incomplete: {e}");
        return Err(entry.fail(code, Error::other(message)));
    }
    entry.finish(code, None);
    let (size, modified) = split_stat(&String::from_utf8_lossy(&output.stdout));
    Ok(Written { size, modified })
}

pub async fn delete(oc: &Oc, target: &PodContainer, path: &str, recursive: bool) -> Result<(), Error> {
    exec(oc, target, DELETE, &[path, if recursive { "1" } else { "0" }]).await.map(|_| ())
}

pub async fn mkdir(oc: &Oc, target: &PodContainer, path: &str) -> Result<(), Error> {
    exec(oc, target, MKDIR, &[path]).await.map(|_| ())
}

/// What a download link returns.
#[derive(Clone, Debug)]
pub struct Download {
    pub target: PodContainer,
    pub path: String,
    /// A folder comes as a tar archive.
    pub dir: bool,
}

impl Download {
    /// File name for the browser.
    pub fn file_name(&self) -> String {
        let base = self.path.rsplit('/').find(|p| !p.is_empty()).unwrap_or("file");
        if self.dir {
            format!("{base}.tar")
        } else {
            base.to_string()
        }
    }

    /// The arguments for `OUT`. With `dry` it only checks.
    fn out_args(&self, dry: bool) -> [&str; 3] {
        [&self.path, if self.dir { "1" } else { "0" }, if dry { "1" } else { "0" }]
    }
}

/// Download links for the browser. A link `<a download>` can't carry a header with the token, so
/// each download gets a ticket that is valid only once and only briefly.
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

/// Checks whether the download can start, so errors show in the UI and not only as a cancelled
/// download in the browser.
pub async fn check_download(oc: &Oc, download: &Download) -> Result<(), Error> {
    exec(oc, &download.target, OUT, &download.out_args(true)).await.map(|_| ())
}

/// Holds a running download and records it in the command log as soon as it ends, also when the
/// browser cancels before that.
struct Pump {
    entry: LogEntry,
    child: Child,
    stdout: ChildStdout,
    stderr: Stderr,
    /// `oc exec` ended. The stream returns nothing more.
    done: bool,
}

impl Pump {
    /// Waits for `oc exec` to end and records it. If the command failed, returns the error.
    async fn finish(&mut self) -> Option<Error> {
        self.done = true;
        let status = match self.child.wait().await {
            Ok(status) => status,
            Err(e) => return Some(self.entry.fail(None, waiting_failed(e))),
        };
        if status.success() {
            self.entry.finish(status.code(), None);
            return None;
        }
        let stderr = self.stderr.text().await;
        Some(self.entry.fail(status.code(), explain(&stderr, status)))
    }

    async fn next(mut self) -> Option<(Result<Bytes, std::io::Error>, Self)> {
        if self.done {
            return None;
        }
        let mut buffer = vec![0u8; CHUNK];
        match self.stdout.read(&mut buffer).await {
            Ok(0) => {
                // An error at the end only goes into the log, because the browser already got data.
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
        // The browser cancelled. `kill_on_drop` ends `oc exec`. If the end is already in the log,
        // this changes nothing.
        self.entry.finish(None, Some("Download cancelled".into()));
    }
}

/// Starts the download and returns the content as a stream. If the command fails before the
/// first byte comes, returns the error instead.
pub async fn download(oc: &Oc, download: &Download) -> Result<impl Stream<Item = Result<Bytes, std::io::Error>> + Send + 'static, Error> {
    let (mut child, entry) = oc.start(&download.target.exec(&[], &sh(OUT, &download.out_args(false))), |_| {})?;
    let mut stdout = child.stdout.take().expect("stdout is piped");
    let stderr = Stderr::drain(child.stderr.take().expect("stderr is piped"));
    let mut buffer = vec![0u8; CHUNK];
    let read = tokio::time::timeout(RUN_TIMEOUT, stdout.read(&mut buffer)).await;
    let mut pump = Pump { entry, child, stdout, stderr, done: false };
    let first = match read {
        Ok(Ok(0)) => {
            // Empty file or an error before the first byte.
            if let Some(error) = pump.finish().await {
                return Err(error);
            }
            None
        }
        Ok(Ok(n)) => {
            buffer.truncate(n);
            Some(Ok(Bytes::from(buffer)))
        }
        Ok(Err(e)) => return Err(pump.entry.fail(None, Error::other(format!("Error while reading from oc: {e}")))),
        Err(_) => {
            let message = format!("No answer after {} seconds", RUN_TIMEOUT.as_secs());
            return Err(pump.entry.fail(None, Error::new(ErrorKind::Unreachable, message)));
        }
    };
    Ok(stream::iter(first).chain(stream::unfold(pump, Pump::next)))
}

/// `Content-Disposition` for a file name with any characters (RFC 6266 and 5987).
pub fn content_disposition(name: &str) -> String {
    let plain: String = name.chars().map(|c| if c.is_ascii_graphic() && c != '"' && c != '\\' || c == ' ' { c } else { '_' }).collect();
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
        assert!(valid_path("/data/with spaces/é.txt"));
        assert!(!valid_path("app"));
        assert!(!valid_path("/a\nb"));
        assert!(!valid_path(""));

        assert!(changeable_path("/app/data/new.txt"));
        assert!(!changeable_path("/"));
        assert!(!changeable_path("/app/"));
        assert!(!changeable_path("/app/../etc"));
        assert!(!changeable_path("/app//x"));
        assert!(!changeable_path("/app/."));
    }

    #[test]
    fn exec_passes_paths_as_arguments() {
        let target = PodContainer::new("dev", "ns", "api-1", Some("app")).unwrap();
        let args = target.exec(&["--stdin"], &sh("cat > \"$1\"", &["/tmp/$(rm -rf /)"]));
        assert_eq!(
            args,
            [
                "--context=dev",
                "exec",
                "--stdin",
                "--namespace=ns",
                "pod/api-1",
                "--container=app",
                "--",
                "sh",
                "-c",
                "cat > \"$1\"",
                "sh",
                "/tmp/$(rm -rf /)"
            ]
        );
    }

    #[test]
    fn listings_are_parsed_sorted_and_links_resolved() {
        let out = "D /app/config\n\
            S a1ff 23 1796158523 root UNKNOWN 0 1000 application.yaml\n\
            S 45ed 4096 1796158523 root UNKNOWN 0 1000 ..2026_12_01\n\
            S a1ff 32 1796158523 root UNKNOWN 0 1000 ..data\n\
            S 81a4 52 1796158536 UNKNOWN UNKNOWN 1000680000 1000 Notes with spaces.md\n\
            S 2190 0 1796158536 root root 0 0 tty\n\
            S a1ff 7 1796158536 root root 0 0 broken\n\
            L f application.yaml\n\
            L d ..data\n\
            L x broken\n\
            D /root\n\
            X denied\n";
        let listings = parse_listing(out);
        assert_eq!(listings.len(), 2);
        let names: Vec<&str> = listings[0].entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["..2026_12_01", "..data", "application.yaml", "broken", "Notes with spaces.md", "tty"]);
        let entry = |name: &str| listings[0].entries.iter().find(|e| e.name == name).unwrap();
        assert_eq!((entry("..data").kind, entry("..data").link), (Kind::Dir, true));
        assert_eq!((entry("application.yaml").kind, entry("application.yaml").link), (Kind::File, true));
        assert_eq!(entry("broken").kind, Kind::Broken);
        assert_eq!(entry("tty").kind, Kind::Other);
        let notes = entry("Notes with spaces.md");
        assert_eq!((notes.size, notes.modified, notes.mode.as_deref()), (Some(52), Some(1796158536), Some("rw-r--r--")));
        assert_eq!((notes.user.as_deref(), notes.group.as_deref()), (Some("1000680000"), Some("1000")));
        assert_eq!((entry("tty").user.as_deref(), entry("tty").group.as_deref()), (Some("root"), Some("root")));
        assert_eq!(entry("..2026_12_01").mode.as_deref(), Some("rwxr-sr-x"));
        assert!(listings[1].entries.is_empty());
        assert!(listings[1].error.as_deref().unwrap().contains("may not read"));
    }

    #[test]
    fn listings_work_without_stat() {
        let listings = parse_listing("D /\nF d bin\nF f init\nF l lib\nL d lib\n");
        let kinds: Vec<(&str, Kind, bool)> = listings[0].entries.iter().map(|e| (e.name.as_str(), e.kind, e.link)).collect();
        assert_eq!(kinds, [("bin", Kind::Dir, false), ("lib", Kind::Dir, true), ("init", Kind::File, false)]);
        assert_eq!(listings[0].entries[0].size, None);
    }

    #[cfg(unix)]
    #[test]
    #[expect(clippy::disallowed_methods, reason = "the test runs the list script in a real shell")]
    fn the_list_script_finds_the_working_directory_after_other_folders_and_keeps_backslashes() {
        use crate::disk::TempDir;
        use std::{fs, path::Path, process::Command};

        let dir = TempDir::new("files-list");
        fs::create_dir(dir.join("sub")).unwrap();
        std::os::unix::fs::symlink("sub", dir.join(r"a\cb")).unwrap();
        // Without `stat` in the PATH, the script reports the entries as `F` lines.
        let out = Command::new("/bin/sh")
            .args(&sh(LIST, &["/", "."])[1..])
            .current_dir(&*dir)
            .env("PATH", "/ocdeck-no-programs")
            .env_remove("PWD")
            .output()
            .unwrap();
        let listings = parse_listing(&String::from_utf8(out.stdout).unwrap());
        assert_eq!(Path::new(&listings[1].path), fs::canonicalize(&*dir).unwrap());
        let kinds: Vec<(&str, Kind, bool)> = listings[1].entries.iter().map(|e| (e.name.as_str(), e.kind, e.link)).collect();
        assert_eq!(kinds, [(r"a\cb", Kind::Dir, true), ("sub", Kind::Dir, false)]);
    }

    #[test]
    fn content_is_text_binary_or_too_large() {
        let text = parse_content("/a", b"11 1796158495 1\nhello\nworld");
        assert_eq!(text.text.as_deref(), Some("hello\nworld"));
        assert_eq!(
            (text.size, text.modified, text.writable, text.binary, text.too_large),
            (Some(11), Some(1796158495), true, false, false)
        );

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
        let msg = |stderr: &str| explain(stderr, ExitStatus::default());
        assert_eq!(msg("ocdeck:missing\ncommand terminated with exit code 3").kind, ErrorKind::NotFound);
        assert_eq!(msg("ocdeck:changed\n").kind, ErrorKind::Conflict);
        assert_eq!(msg("ocdeck:exists\n").kind, ErrorKind::Conflict);
        let ro = msg("sh: 1: cannot create /app/config/application.yaml: Read-only file system\ncommand terminated with exit code 2");
        assert!(ro.message.contains("read-only"));
        assert_eq!(msg("sh: can't create /app/x: Permission denied").kind, ErrorKind::Forbidden);
        let shell = msg(
            r#"error: Internal error occurred: error executing command in container: failed to exec in container: failed to start exec "7a": OCI runtime exec failed: exec failed: unable to start container process: exec: "sh": executable file not found in $PATH"#,
        );
        assert!(shell.message.contains("no shell"));
        assert!(msg(r#"error: unable to upgrade connection: container not found ("worker")"#).message.contains("not running right now"));
        assert_eq!(msg("error: You must be logged in to the server (Unauthorized)").kind, ErrorKind::Unauthorized);
    }

    #[test]
    fn download_names_and_headers() {
        let target = PodContainer::new("c", "n", "p", None).unwrap();
        let file = Download { target: target.clone(), path: "/app/data/Report café.csv".into(), dir: false };
        assert_eq!(file.file_name(), "Report café.csv");
        assert_eq!(Download { target, path: "/app/config".into(), dir: true }.file_name(), "config.tar");
        assert_eq!(
            content_disposition("Report café.csv"),
            "attachment; filename=\"Report caf_.csv\"; filename*=UTF-8''Report%20caf%C3%A9.csv"
        );
        assert_eq!(content_disposition("a\"b"), "attachment; filename=\"a_b\"; filename*=UTF-8''a%22b");
    }

    #[test]
    fn tickets_are_single_use() {
        let tickets = Tickets::default();
        let target = PodContainer::new("c", "n", "p", None).unwrap();
        let ticket = tickets.issue(Download { target, path: "/x".into(), dir: false });
        assert_eq!(tickets.redeem(&ticket).map(|d| d.path), Some("/x".into()));
        assert!(tickets.redeem(&ticket).is_none());
        assert!(tickets.redeem("unknown").is_none());
    }
}

#[cfg(test)]
mod proptests {
    use proptest::prelude::*;

    use super::*;
    use crate::strategies::path;

    proptest! {
        /// Paths go into the scripts as arguments. A line break would break up the scripts' output.
        #[test]
        fn accepted_paths_are_absolute_and_on_one_line(p in path()) {
            if valid_path(&p) {
                prop_assert!(p.starts_with('/') && !p.contains(['\n', '\r', '\0']), "{p:?}");
            }
        }

        /// A path to change names exactly one file below the root, written the one way it can be.
        #[cfg(unix)]
        #[test]
        fn changeable_paths_name_one_file(p in path()) {
            use std::path::{Component, Path, PathBuf};
            if changeable_path(&p) {
                let path = Path::new(&p);
                prop_assert!(path.components().all(|c| matches!(c, Component::RootDir | Component::Normal(_))), "{p:?}");
                let normal: PathBuf = path.components().collect();
                prop_assert!(normal.to_str() == Some(p.as_str()) && p != "/", "{p:?}");
                prop_assert!(valid_path(&p), "{p:?}");
            }
        }

        /// What comes back from the pod can be anything. Reading it never panics.
        #[test]
        fn any_output_from_the_pod_can_be_read(out in any::<Vec<u8>>(), listing in any::<String>()) {
            let _ = parse_content("/x", &out);
            let _ = parse_listing(&listing);
        }
    }
}
