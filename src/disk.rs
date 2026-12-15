//! Writes files so that a half-written one never stays behind, reads and holds JSON files, and
//! turns paths into text.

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

/// Writes to a file next to it first and then renames it. With `private`, only the own user may read
/// the file. On Windows that depends on the folder. The folder must already exist.
pub fn replace(path: &Path, content: &[u8], private: bool) -> Result<(), Error> {
    // The whole name stays, with an extension nobody else uses. That way `a.yml` and
    // `a.properties` in the same folder get different neighbors, and none is named like a file
    // that is already there (for example `a.tmp` from the pod).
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
    let write = || -> io::Result<()> {
        options.open(&tmp)?.write_all(content)?;
        fs::rename(&tmp, path)
    };
    write().map_err(|e| cannot_write(path, e))
}

pub fn cannot_write(path: &Path, e: impl Display) -> Error {
    Error::io(format!("Can't write {}: {e}", path.display()))
}

/// Creates the file's folder if it is missing.
fn make_dir(path: &Path) -> Result<(), Error> {
    path.parent().map_or(Ok(()), fs::create_dir_all).map_err(|e| cannot_write(path, e))
}

/// Writes a file only the own user may read.
pub fn write_private(path: &Path, content: &[u8]) -> Result<(), Error> {
    make_dir(path)?;
    replace(path, content, true)
}

/// Writes `value` as JSON, indented to be readable.
fn write_json(path: &Path, value: &impl Serialize) -> Result<(), Error> {
    let text = serde_json::to_string_pretty(value).map_err(|e| cannot_write(path, e))?;
    make_dir(path)?;
    replace(path, (text + "\n").as_bytes(), false)
}

/// Reads `path` as JSON. `None` if the file doesn't exist. A damaged file is an error and doesn't
/// count as empty, otherwise the next save would silently overwrite it.
pub fn read_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>, Error> {
    match fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text).map(Some).map_err(|e| Error::io(format!("{} is damaged: {e}", path.display()))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(Error::io(format!("Can't read {}: {e}", path.display()))),
    }
}

/// A JSON file with its content in memory, for example the settings. A change only counts once it
/// is on disk.
pub struct JsonFile<T> {
    path: PathBuf,
    data: Mutex<T>,
}

impl<T: Clone + PartialEq + Default + Serialize + DeserializeOwned> JsonFile<T> {
    /// Without a file, the default value applies.
    pub fn load(path: PathBuf) -> Result<Self, Error> {
        let data = read_json(&path)?.unwrap_or_default();
        Ok(Self { path, data: Mutex::new(data) })
    }

    pub fn read<R>(&self, look: impl FnOnce(&T) -> R) -> R {
        look(&self.data.lock().unwrap())
    }

    /// Changes the content and writes it. If `edit` or the write fails, everything stays as it was.
    pub fn change<R>(&self, edit: impl FnOnce(&mut T) -> Result<R, Error>) -> Result<R, Error> {
        let mut data = self.data.lock().unwrap();
        let mut next = data.clone();
        let result = edit(&mut next)?;
        if next != *data {
            write_json(&self.path, &next)?;
            *data = next;
        }
        Ok(result)
    }
}

/// Path as text with `/`, also on Windows, because Java takes both.
pub fn slash_path(p: &Path) -> String {
    p.display().to_string().replace('\\', "/")
}

/// Path for display, with the home folder as `~`.
pub fn short_path(p: &Path, home: Option<&Path>) -> String {
    match home.and_then(|h| p.strip_prefix(h).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "~".into(),
        Some(rest) => format!("~/{}", slash_path(rest)),
        None => slash_path(p),
    }
}

/// For tests. A fresh folder that goes away with the test, even when an assert fails.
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
        assert_eq!(
            (read("application.tmp"), read("application.yml"), read("application.properties")),
            ("tmp".into(), "yml".into(), "properties".into())
        );
        assert_eq!(dir.read_dir().unwrap().count(), 3);
    }

    #[test]
    fn short_paths_start_at_home() {
        let home = Path::new("/home/you");
        assert_eq!(short_path(Path::new("/home/you/.config/ocdeck/local/app/files"), Some(home)), "~/.config/ocdeck/local/app/files");
        assert_eq!(short_path(Path::new("/home/you"), Some(home)), "~");
        assert_eq!(short_path(Path::new("/home/youx/files"), Some(home)), "/home/youx/files");
        assert_eq!(short_path(Path::new("/srv/files"), None), "/srv/files");
    }
}
