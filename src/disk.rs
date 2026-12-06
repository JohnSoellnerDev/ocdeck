//! Dateien schreiben, ohne dass je eine halbe liegen bleibt, JSON-Dateien lesen und halten, Pfade
//! als Text.

use std::{
    ffi::OsString,
    fmt::Display,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::Mutex,
};

use serde::{de::DeserializeOwned, Serialize};

use crate::Error;

/// Schreibt erst in eine Nachbardatei und benennt dann um. `private`: Nur der eigene Nutzer darf
/// die Datei lesen; auf Windows hängt das am Ordner. Den Ordner muss es schon geben.
pub fn replace(path: &Path, content: &[u8], private: bool) -> Result<(), Error> {
    // Der ganze Name bleibt stehen, mit einer Endung, die sonst niemand benutzt: `a.yml` und
    // `a.properties` im selben Ordner bekommen so verschiedene Nachbarn, und keiner heißt wie eine
    // Datei, die schon dort liegt (etwa `a.tmp` aus dem Pod).
    let mut tmp = OsString::from(path);
    tmp.push(".ocdeck-tmp");
    let tmp = PathBuf::from(tmp);
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    if private {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    #[cfg(not(unix))]
    let _ = private;
    options.open(&tmp).and_then(|mut file| file.write_all(content)).and_then(|()| fs::rename(&tmp, path)).map_err(|e| cannot_write(path, e))
}

fn cannot_write(path: &Path, e: impl Display) -> Error {
    Error::io(format!("{} lässt sich nicht schreiben: {e}", path.display()))
}

/// Wie `replace`, legt aber den Ordner der Datei an, falls er fehlt.
fn write_in_dir(path: &Path, content: &[u8], private: bool) -> Result<(), Error> {
    path.parent().map_or(Ok(()), fs::create_dir_all).map_err(|e| cannot_write(path, e))?;
    replace(path, content, private)
}

/// Schreibt eine Datei, die nur der eigene Nutzer lesen darf.
pub fn write_private(path: &Path, content: &[u8]) -> Result<(), Error> {
    write_in_dir(path, content, true)
}

/// Schreibt `value` als JSON, lesbar eingerückt.
pub fn write_json(path: &Path, value: &impl Serialize, private: bool) -> Result<(), Error> {
    let text = serde_json::to_string_pretty(value).map_err(|e| cannot_write(path, e))?;
    write_in_dir(path, (text + "\n").as_bytes(), private)
}

/// Liest `path` als JSON; `None`, wenn es die Datei nicht gibt. Eine beschädigte Datei ist ein Fehler
/// und gilt nicht als leer, sonst überschriebe der nächste Speicherstand sie stillschweigend.
pub fn read_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>, Error> {
    match fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text).map(Some).map_err(|e| Error::io(format!("{} ist beschädigt: {e}", path.display()))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(Error::io(format!("{} lässt sich nicht lesen: {e}", path.display()))),
    }
}

/// Eine JSON-Datei mit ihrem Inhalt im Speicher, etwa die Einstellungen. Eine Änderung gilt erst,
/// wenn sie auf der Platte steht.
pub struct JsonFile<T> {
    path: PathBuf,
    data: Mutex<T>,
}

impl<T: Clone + PartialEq + Default + Serialize + DeserializeOwned> JsonFile<T> {
    /// Ohne Datei gilt der Standardwert.
    pub fn load(path: PathBuf) -> Result<Self, Error> {
        let data = read_json(&path)?.unwrap_or_default();
        Ok(Self { path, data: Mutex::new(data) })
    }

    pub fn read<R>(&self, look: impl FnOnce(&T) -> R) -> R {
        look(&self.data.lock().unwrap())
    }

    /// Ändert den Inhalt und schreibt ihn. Scheitert `edit` oder das Schreiben, bleibt alles, wie es war.
    pub fn change<R>(&self, edit: impl FnOnce(&mut T) -> Result<R, Error>) -> Result<R, Error> {
        let mut data = self.data.lock().unwrap();
        let mut next = data.clone();
        let result = edit(&mut next)?;
        if next != *data {
            write_json(&self.path, &next, false)?;
            *data = next;
        }
        Ok(result)
    }
}

/// Pfad als Text mit `/`, auch auf Windows: Java nimmt beides.
pub fn slash_path(p: &Path) -> String {
    p.display().to_string().replace('\\', "/")
}

/// Pfad zum Anzeigen: der Benutzerordner als `~`.
pub fn short_path(p: &Path, home: Option<&Path>) -> String {
    match home.and_then(|h| p.strip_prefix(h).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "~".into(),
        Some(rest) => format!("~/{}", slash_path(rest)),
        None => slash_path(p),
    }
}

/// Für Tests: ein frischer Ordner, der mit dem Test verschwindet, auch wenn ein assert scheitert.
#[cfg(test)]
pub struct TempDir(PathBuf);

#[cfg(test)]
impl TempDir {
    pub fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("ocdeck-{name}-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

#[cfg(test)]
impl std::ops::Deref for TempDir {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0
    }
}

#[cfg(test)]
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_with_the_same_stem_do_not_get_in_each_others_way() {
        let dir = TempDir::new("disk");
        write_private(&dir.join("application.tmp"), b"tmp").unwrap();
        write_private(&dir.join("application.yml"), b"yml").unwrap();
        write_private(&dir.join("application.properties"), b"properties").unwrap();
        let read = |name: &str| fs::read_to_string(dir.join(name)).unwrap();
        assert_eq!((read("application.tmp"), read("application.yml"), read("application.properties")), ("tmp".into(), "yml".into(), "properties".into()));
        assert_eq!(dir.read_dir().unwrap().count(), 3);
    }

    #[test]
    fn short_paths_start_at_home() {
        let home = Path::new("/home/du");
        assert_eq!(short_path(Path::new("/home/du/.config/ocdeck/local/app/files"), Some(home)), "~/.config/ocdeck/local/app/files");
        assert_eq!(short_path(Path::new("/home/du"), Some(home)), "~");
        assert_eq!(short_path(Path::new("/home/dux/files"), Some(home)), "/home/dux/files");
        assert_eq!(short_path(Path::new("/srv/files"), None), "/srv/files");
    }
}
