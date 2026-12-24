// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The files the server keeps its records in, read and written as the Python server's
//! `persistence` does.
//!
//! A path under one of the store's mounts names an object the nodes of a cluster share. While
//! the store is this node's own files that changes nothing; with a remote store installed
//! ([`crate::store::install`]) such a read or write goes to it instead, each write conditional on
//! the object being as this node last read it, so two nodes never overwrite each other unseen.
//!
//! A write replaces the file through a temporary file in its directory (`.tmp-*.yml`, made with
//! mode 0600), flushed to disk before it is renamed over the old one, so a reader never sees half
//! a file; the file keeps the permissions it had, and a new one has 0600. A missing file reads as
//! none, and a directory lists the regular files in it that do not start with a dot, sorted.
//!
//! A file of which something could not be read (it is not YAML, or a record in it does not
//! validate, [`note_unread`]) is set aside as `.<name>.unread` beside it when it is next written,
//! since the server then writes back only what it read.

use std::fs;
use std::io::{self, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

use crate::yaml::{self, Value};

/// The content of a file, or none where there is no such file.
///
/// # Errors
///
/// A file that exists but cannot be read.
pub fn read_bytes(path: &Path) -> io::Result<Option<Vec<u8>>> {
    if let Some((store, key)) = crate::store::shared(path) {
        return Ok(store.read(&key));
    }
    match fs::read(path) {
        Ok(data) => Ok(Some(data)),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound
                    | io::ErrorKind::IsADirectory
                    | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

/// Replace a file with `data`, making its directory where there is none.
///
/// # Errors
///
/// The directory cannot be made, or the file written or moved into place; for a shared object,
/// another node changed it since this node read it ([`crate::store::CONFLICT`]), or the store
/// did not answer.
pub fn write_bytes(path: &Path, data: &[u8]) -> io::Result<()> {
    if let Some((store, key)) = crate::store::shared(path) {
        store.write(&key, data)?;
        note_written(path, data);
        return Ok(());
    }
    let directory = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(directory)?;
    set_unread_aside(path);
    let mut temporary = tempfile::Builder::new()
        .prefix(".tmp-")
        .suffix(".yml")
        .tempfile_in(directory)?;
    temporary.write_all(data)?;
    temporary.as_file().sync_all()?;
    if let Ok(existing) = fs::metadata(path) {
        // Best effort, as the Python server keeps it: a file that cannot take them keeps 0600.
        let _ = temporary
            .as_file()
            .set_permissions(fs::Permissions::from_mode(
                existing.permissions().mode() & 0o777,
            ));
    }
    temporary.persist(path).map_err(|error| error.error)?;
    note_written(path, data);
    Ok(())
}

/// The SHA-256 of what this server last wrote to each file, by its absolute path.
static WRITTEN: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<std::path::PathBuf, Vec<u8>>>,
> = std::sync::LazyLock::new(Default::default);

fn sha256(data: &[u8]) -> Vec<u8> {
    aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, data)
        .as_ref()
        .to_vec()
}

fn note_written(path: &Path, data: &[u8]) {
    if let Ok(absolute) = std::path::absolute(path) {
        WRITTEN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(absolute, sha256(data));
    }
}

/// The SHA-256 of each file as it was when something in it could not be read, by its absolute path.
static UNREAD: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<std::path::PathBuf, Vec<u8>>>,
> = std::sync::LazyLock::new(Default::default);

/// Note that the server read less of a file on this node than it holds, so that the next write
/// keeps a copy of it.
pub fn note_unread(path: &Path) {
    if crate::store::shared(path).is_none()
        && let (Ok(absolute), Ok(data)) = (std::path::absolute(path), fs::read(path))
    {
        UNREAD
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(absolute, sha256(&data));
    }
}

/// Where what a file held is kept: `.<name>.unread` beside it.
fn aside_of(path: &Path) -> Option<std::path::PathBuf> {
    let name = path.file_name()?.to_string_lossy();
    Some(path.with_file_name(format!(".{name}.unread")))
}

/// Copy a file about to be replaced to [`aside_of`] it where it still is as [`note_unread`] saw it.
fn set_unread_aside(path: &Path) {
    let noted = std::path::absolute(path).ok().and_then(|absolute| {
        UNREAD
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&absolute)
    });
    let (Some(noted), Some(aside)) = (noted, aside_of(path)) else {
        return;
    };
    if !fs::read(path).is_ok_and(|data| sha256(&data) == noted) {
        return;
    }
    // A copy, which takes the permissions along, so the file is there until it is replaced.
    match fs::copy(path, &aside) {
        Ok(_) => log::warn!(
            "{} held what could not be read; what it held is kept in {}.",
            path.display(),
            aside.display()
        ),
        Err(error) => log::error!(
            "Could not keep what {} held in {}: {error}",
            path.display(),
            aside.display()
        ),
    }
}

/// Whether a file holds what this server last wrote to it, so a watcher's event is its own write
/// rather than an edit, as `was_written_by_us` tells.
#[must_use]
pub fn written_by_us(path: &Path) -> bool {
    let Ok(absolute) = std::path::absolute(path) else {
        return false;
    };
    let last = WRITTEN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&absolute)
        .cloned();
    last.is_some_and(|last| fs::read(path).is_ok_and(|data| sha256(&data) == last))
}

/// Delete a file, with what was kept of it where it was not read whole; a missing one is not an
/// error.
///
/// # Errors
///
/// A file that is there and cannot be removed.
pub fn remove(path: &Path) -> io::Result<()> {
    if let Some((store, key)) = crate::store::shared(path) {
        return Ok(store.remove(&key)?);
    }
    if let Some(aside) = aside_of(path) {
        let _ = fs::remove_file(aside);
    }
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// Delete a file, or a shared object only where it is still as this node last read it, as
/// [`write_bytes`] writes one.
///
/// # Errors
///
/// As [`remove`]; a shared object another node changed since ([`crate::store::CONFLICT`]).
pub fn remove_as_read(path: &Path) -> io::Result<()> {
    if let Some((store, key)) = crate::store::shared(path) {
        return Ok(store.remove_as_read(&key)?);
    }
    remove(path)
}

/// Whether a file or shared object exists.
#[must_use]
pub fn exists(path: &Path) -> bool {
    if let Some((store, key)) = crate::store::shared(path) {
        return store.list(&key).contains_key(&key);
    }
    path.is_file()
}

/// The names of the regular files directly in a directory, those starting with a dot left out,
/// sorted; none for a directory that does not exist.
#[must_use]
pub fn list_names(directory: &Path) -> Vec<String> {
    if let Some((store, key)) = crate::store::shared(directory) {
        let prefix = if key.ends_with('/') {
            key
        } else {
            format!("{key}/")
        };
        return store.children(&prefix);
    }
    let Ok(entries) = fs::read_dir(directory) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .filter_map(Result::ok)
        .filter(|entry| fs::metadata(entry.path()).is_ok_and(|metadata| metadata.is_file()))
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| !name.starts_with('.'))
        .collect();
    names.sort();
    names
}

/// A YAML file's document, or null where there is no file.
///
/// # Errors
///
/// A file that cannot be read, or is not YAML.
pub fn read_yaml(path: &Path) -> io::Result<Value> {
    let Some(data) = read_bytes(path)? else {
        return Ok(Value::Null);
    };
    String::from_utf8(data)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
        .and_then(|text| {
            yaml::parse(&text).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
        })
        .inspect_err(|_| note_unread(path))
}

/// Replace a YAML file with a document, written as every record of the server is.
///
/// # Errors
///
/// As [`write_bytes`].
pub fn write_yaml(path: &Path, document: &Value) -> io::Result<()> {
    write_bytes(path, yaml::dump(document, true).as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_write_replaces_the_file_and_keeps_its_permissions() {
        let directory = tempfile::tempdir().expect("a directory");
        let path = directory.path().join("nested/records.yml");
        write_bytes(&path, b"one\n").expect("written");
        let mode = |path: &Path| fs::metadata(path).expect("metadata").permissions().mode() & 0o777;
        assert_eq!(mode(&path), 0o600, "a new file is the server's alone");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).expect("chmod");
        write_bytes(&path, b"two\n").expect("written");
        assert_eq!(fs::read(&path).expect("read"), b"two\n");
        assert_eq!(mode(&path), 0o644);
        assert_eq!(
            list_names(path.parent().expect("parent")),
            ["records.yml"],
            "no temporary file is left"
        );
    }

    fn temporaries(directory: &Path) -> Vec<String> {
        fs::read_dir(directory)
            .expect("a directory")
            .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
            .filter(|name| name.starts_with(".tmp-"))
            .collect()
    }

    #[test]
    fn write_yaml_sync_is_atomic_and_records_hash() {
        let directory = tempfile::tempdir().expect("a directory");
        let path = directory.path().join("data.yml");
        let document = serde_json::json!({"a": 1, "b": [1, 2]});
        write_yaml(&path, &document).expect("written");
        assert_eq!(read_yaml(&path).expect("read"), document);
        assert!(written_by_us(&path));
        assert!(temporaries(directory.path()).is_empty());
        fs::write(&path, "a: 2\n").expect("edited");
        assert!(!written_by_us(&path));
    }

    #[test]
    fn what_could_not_be_read_is_kept_when_the_file_is_written() {
        let directory = tempfile::tempdir().expect("a directory");
        let path = directory.path().join("records.yml");
        let aside = directory.path().join(".records.yml.unread");
        let document = serde_json::json!([{"id": "a"}]);
        let broken = "  - id: a\n- id: b\n";
        fs::write(&path, broken).expect("written");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).expect("chmod");
        read_yaml(&path).expect_err("not YAML");
        write_yaml(&path, &document).expect("written");
        assert_eq!(fs::read_to_string(&aside).expect("kept"), broken);
        let mode = fs::metadata(&aside).expect("kept").permissions().mode();
        assert_eq!(mode & 0o777, 0o640);
        // It goes with its file: a user who is deleted leaves none of theirs.
        remove(&path).expect("removed");
        assert!(!aside.exists());
        // Once: what the server wrote, and a file mended before the write, are no loss.
        write_yaml(&path, &document).expect("written");
        fs::write(&path, broken).expect("written");
        read_yaml(&path).expect_err("not YAML");
        fs::write(&path, "- id: a\n- id: b\n").expect("mended");
        write_yaml(&path, &document).expect("written");
        assert!(!aside.exists());
        assert_eq!(list_names(directory.path()), ["records.yml"]);
    }

    #[test]
    fn write_yaml_serialises_concurrent_writers() {
        let directory = tempfile::tempdir().expect("a directory");
        let path = directory.path().join("concurrent.yml");
        std::thread::scope(|scope| {
            for value in 0..10 {
                let path = &path;
                scope.spawn(move || {
                    write_yaml(path, &serde_json::json!({ "value": value })).expect("written");
                });
            }
        });
        let data = read_yaml(&path).expect("read");
        let keys: Vec<&String> = data.as_object().expect("a mapping").keys().collect();
        assert_eq!(keys, ["value"]);
        assert!((0..10).contains(&data["value"].as_i64().expect("a number")));
        assert!(temporaries(directory.path()).is_empty());
    }

    #[test]
    fn a_missing_file_reads_as_none_and_a_directory_lists_its_files_alone() {
        let directory = tempfile::tempdir().expect("a directory");
        assert_eq!(
            read_bytes(&directory.path().join("missing")).expect("read"),
            None
        );
        assert_eq!(
            read_yaml(&directory.path().join("missing")).expect("read"),
            Value::Null
        );
        for name in ["b", "a", ".hidden"] {
            fs::write(directory.path().join(name), "x").expect("written");
        }
        fs::create_dir(directory.path().join("c")).expect("a directory");
        assert_eq!(list_names(directory.path()), ["a", "b"]);
        assert!(list_names(&directory.path().join("none")).is_empty());
    }
}
