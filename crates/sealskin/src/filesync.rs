// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Every user's shared files kept in the store, as the Python server's `filesync` keeps them.
//!
//! A session mounts its user's shared files at `Desktop/files`. With more than one node, the
//! store holds the copy every node works from. A session starts without waiting for the files:
//! the node's copy catches up in the background as the session comes up ([`pull_later`]), and a
//! launch that opens one file of the directory fetches that file alone first ([`pull_file`]).
//! What a session changed is sent when it stops and every `usage_flush_seconds` while it runs
//! ([`sync`]). Files are written whole and moved into place, so a running session never sees a
//! half-written one, and never through a link: a user's link in the directory, which a session can
//! make, is not followed.
//!
//! Each file is the object `files/<user>/<path>`, sealed under the user's key when the cluster
//! has a store key ([`crate::filecrypt::seal`]). A node remembers the entity tag, size, and time
//! of every file as of its last sync (`<node state>/files/<user>.yml`), which tells a file changed
//! here from one changed elsewhere. The last writer wins; when both sides changed a file and they
//! differ, this node's version is kept beside the store's under a `.conflict-<node>` name. Files
//! larger than [`MAX_BYTES`] stay on their node, and a file this node cannot open is left as it
//! is on both sides.

use std::collections::BTreeMap;
use std::io::{self, Read as _, Write as _};
use std::os::fd::AsFd as _;
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use nix::errno::Errno;
use nix::fcntl::{OFlag, openat, renameat};
use nix::sys::stat::{Mode, SFlag, fstat};
use nix::unistd::{UnlinkatFlags, unlinkat};
use serde_json::{Map, Value, json};

use crate::filecrypt::{self, Trouble};
use crate::fsutil::{self, Refusal};
use crate::server::App;
use crate::{persistence, store};

/// The largest file that is synced; larger ones stay on their node.
pub const MAX_BYTES: u64 = 512 * 1024 * 1024;

/// Passes of a sync that finds another node sending the same files; the next sync goes on.
const PASSES: u32 = 3;

/// A sync of each user's files at a time.
static LOCKS: Mutex<BTreeMap<String, Arc<Mutex<()>>>> = Mutex::new(BTreeMap::new());

fn lock_of(username: &str) -> Arc<Mutex<()>> {
    LOCKS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .entry(username.to_owned())
        .or_default()
        .clone()
}

/// Whether shared files are synced: `files_sync` on, or `auto` with a second node in the cluster.
#[must_use]
pub fn enabled(app: &App) -> bool {
    let mode = app.settings.files_sync.to_lowercase();
    mode == "on" || (mode == "auto" && app.cluster.is_clustered())
}

fn manifest_path(app: &App, username: &str) -> PathBuf {
    Path::new(&app.settings.node_state_path)
        .join("files")
        .join(format!("{username}.yml"))
}

fn read_manifest(app: &App, username: &str) -> io::Result<Map<String, Value>> {
    Ok(
        match persistence::read_yaml(&manifest_path(app, username))? {
            Value::Object(manifest) => manifest,
            _ => Map::new(),
        },
    )
}

fn write_manifest(app: &App, username: &str, manifest: Map<String, Value>) -> io::Result<()> {
    let path = manifest_path(app, username);
    if let Some(directory) = path.parent() {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(directory)?;
    }
    persistence::write_yaml(&path, &Value::Object(manifest))
}

/// The size and modification time of every regular file under `root` by relative path, no link
/// followed.
fn local_files(root: &Path) -> BTreeMap<String, (u64, i64)> {
    fn walk(root: &Path, directory: &Path, found: &mut BTreeMap<String, (u64, i64)>) {
        let Ok(entries) = std::fs::read_dir(directory) else {
            return;
        };
        for entry in entries.filter_map(Result::ok) {
            let path = entry.path();
            let Ok(metadata) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if metadata.is_dir() {
                walk(root, &path, found);
            } else if metadata.is_file()
                && let Some(relative) = path.strip_prefix(root).ok().and_then(Path::to_str)
            {
                found.insert(relative.to_owned(), (metadata.len(), metadata.mtime()));
            }
        }
    }
    let mut found = BTreeMap::new();
    walk(root, root, &mut found);
    found
}

/// Where the shared file `name` goes under `root`; none where the path leaves the directory or
/// crosses a link. The directory is a session's to write, so a link in it may point anywhere.
fn place(root: &Path, name: &str) -> Option<PathBuf> {
    let base = fsutil::realpath(root);
    let target = PathBuf::from(fsutil::normpath(&format!("{}/{name}", base.display())));
    let parent = target.parent()?;
    if !parent.starts_with(&base) {
        return None;
    }
    let linked = std::fs::symlink_metadata(&target).is_ok_and(|found| found.is_symlink());
    (fsutil::realpath(parent) == parent && !linked).then_some(target)
}

/// Write a file whole beside its place and move it there, within its directory opened inside
/// `root`, so a link swapped in on the way takes nothing out of the user's files; the replaced
/// file kept under `keep_as` where one is given. Its manifest entry.
fn write(
    app: &App,
    root: &Path,
    target: &Path,
    data: &[u8],
    tag: &str,
    keep_as: &str,
) -> Result<Value, Refusal> {
    let directory = target.parent().unwrap_or(root);
    std::fs::create_dir_all(directory)?;
    let name = target
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    let partial = format!("{name}.partial-{}", app.node_id);
    let dir_fd = fsutil::open_directory_within(&fsutil::realpath(root), directory)?;
    if !keep_as.is_empty() {
        renameat(&dir_fd, name, &dir_fd, format!("{name}{keep_as}").as_str())?;
    }
    match unlinkat(&dir_fd, partial.as_str(), UnlinkatFlags::NoRemoveDir) {
        Ok(()) | Err(Errno::ENOENT) => {}
        Err(errno) => return Err(errno.into()),
    }
    let fd = openat(
        dir_fd.as_fd(),
        partial.as_str(),
        OFlag::O_WRONLY | OFlag::O_CREAT | OFlag::O_EXCL | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC,
        Mode::from_bits_truncate(0o644),
    )?;
    std::fs::File::from(fd).write_all(data)?;
    renameat(&dir_fd, partial.as_str(), &dir_fd, name)?;
    let placed = fsutil::lstat_at(&dir_fd, std::ffi::OsStr::new(name))?;
    Ok(json!({ "etag": tag, "size": placed.st_size, "mtime": placed.st_mtime }))
}

/// The shared file `name`, opened; none where it is no regular file inside `root` any more, or
/// too large.
fn open(root: &Path, name: &str) -> Option<std::fs::File> {
    let fd = fsutil::open_within(
        &fsutil::realpath(root),
        &root.join(name),
        OFlag::O_RDONLY,
        0o644,
    )
    .ok()?;
    let status = fstat(&fd).ok()?;
    let regular = SFlag::from_bits_truncate(status.st_mode) & SFlag::S_IFMT == SFlag::S_IFREG;
    if !regular || u64::try_from(status.st_size).unwrap_or(u64::MAX) > MAX_BYTES {
        return None;
    }
    Some(fd.into())
}

/// The content of the shared file `name`, where [`open`] opens it.
fn read(root: &Path, name: &str) -> Option<Vec<u8>> {
    let mut content = Vec::new();
    open(root, name)?
        .take(MAX_BYTES)
        .read_to_end(&mut content)
        .ok()?;
    Some(content)
}

/// Whether the shared file `name` holds `content`, read no further than where it differs.
fn holds(root: &Path, name: &str, content: &[u8]) -> bool {
    let Some(mut file) = open(root, name) else {
        return false;
    };
    let mut rest = content;
    let mut chunk = vec![0; 1 << 16];
    loop {
        match file.read(&mut chunk) {
            Ok(0) => return rest.is_empty(),
            Ok(count) => match rest.strip_prefix(&chunk[..count]) {
                Some(after) => rest = after,
                None => return false,
            },
            Err(_) => return false,
        }
    }
}

fn tag_of(value: Option<&Value>) -> Option<&str> {
    value
        .and_then(|entry| entry.get("etag"))
        .and_then(Value::as_str)
}

fn stamp_of(value: Option<&Value>) -> Option<(u64, i64)> {
    let entry = value?;
    Some((entry.get("size")?.as_u64()?, entry.get("mtime")?.as_i64()?))
}

/// Fetch one of a user's shared files from the store unless this node's copy is current:
/// whether the file is here, and the bytes placed.
fn pull_file_now(app: &App, username: &str, root: &Path, name: &str) -> io::Result<(bool, u64)> {
    let key = format!("files/{username}/{name}");
    let Some(target) = place(root, name) else {
        log::warn!(
            "Shared file '{name}' of '{username}' is not placed: its path leaves the directory or crosses a link."
        );
        return Ok((false, 0));
    };
    let lock = lock_of(username);
    let _held = lock.lock().unwrap_or_else(PoisonError::into_inner);
    let mut manifest = read_manifest(app, username)?;
    let listed = store::list(app, &key);
    let Some(tag) = listed.get(&key).and_then(Value::as_str) else {
        return Ok((target.is_file(), 0));
    };
    if tag_of(manifest.get(name)) == Some(tag) && target.is_file() {
        return Ok((true, 0));
    }
    let Some((data, found_tag)) = store::get(app, &key).map_err(io::Error::from)? else {
        return Ok((target.is_file(), 0));
    };
    let content = match filecrypt::unseal(
        &app.settings.store_key,
        &app.settings.cluster_path,
        username,
        &data,
    ) {
        Ok(content) => content,
        Err(Trouble::Unreadable(why)) => {
            log::warn!("Shared file '{name}' of '{username}' is not readable on this node: {why}");
            return Ok((target.is_file(), 0));
        }
        Err(Trouble::Failed(error)) => return Err(error),
    };
    let entry =
        write(app, root, &target, &content, &found_tag, "").map_err(|refusal| match refusal {
            Refusal::Io(error) => error,
            Refusal::Outside => io::Error::other(format!(
                "Path '{}' is outside '{}'.",
                target.display(),
                root.display()
            )),
        })?;
    manifest.insert(name.to_owned(), entry);
    write_manifest(app, username, manifest)?;
    Ok((true, content.len() as u64))
}

/// Bring `root` and the store's copy of a user's shared files together, sending what changed here
/// where `send` asks it: whether a file was placed in or removed from `root`. Where another node
/// got in ahead with a file, what it sent is met as a file changed on both sides.
fn sync_now(app: &App, username: &str, root: &Path, send: bool) -> io::Result<bool> {
    let mut touched = false;
    for _ in 0..PASSES {
        let (moved, ahead) = sync_once(app, username, root, send)?;
        touched |= moved;
        if !ahead {
            break;
        }
    }
    Ok(touched)
}

/// One pass of [`sync_now`]: whether a file was placed or removed, and whether another node sent
/// one of those changed here since the pass looked.
fn sync_once(app: &App, username: &str, root: &Path, send: bool) -> io::Result<(bool, bool)> {
    let prefix = format!("files/{username}/");
    let lock = lock_of(username);
    let _held = lock.lock().unwrap_or_else(PoisonError::into_inner);
    let mut manifest = read_manifest(app, username)?;
    let remote: Vec<(String, String)> = store::list(app, &prefix)
        .into_iter()
        .map(|(key, tag)| {
            (
                key[prefix.len()..].to_owned(),
                tag.as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect();
    std::fs::create_dir_all(root)?;
    let local = local_files(root);
    let mut refused = Vec::new();
    let mut touched = false;
    let changed_here = |manifest: &Map<String, Value>, name: &str| {
        local.contains_key(name) && stamp_of(manifest.get(name)) != local.get(name).copied()
    };
    for (name, tag) in &remote {
        let known = tag_of(manifest.get(name)) == Some(tag.as_str());
        if known && local.contains_key(name) {
            continue;
        }
        if known {
            if send {
                store::delete(app, &format!("{prefix}{name}"))?;
                manifest.shift_remove(name);
            }
            continue;
        }
        let Some(target) = place(root, name) else {
            refused.push(name.clone());
            continue;
        };
        let Some((data, found_tag)) = store::get(app, &format!("{prefix}{name}"))? else {
            continue;
        };
        let content = match filecrypt::unseal(
            &app.settings.store_key,
            &app.settings.cluster_path,
            username,
            &data,
        ) {
            Ok(content) => content,
            Err(Trouble::Unreadable(why)) => {
                log::warn!(
                    "Shared file '{name}' of '{username}' is not readable on this node: {why}"
                );
                continue;
            }
            Err(Trouble::Failed(error)) => return Err(error),
        };
        // A node that lost its manifest takes every file for changed: one that holds what the
        // store does is current.
        if let Some((size, mtime)) = local.get(name)
            && *size == content.len() as u64
            && holds(root, name, &content)
        {
            manifest.insert(
                name.clone(),
                json!({ "etag": found_tag, "size": size, "mtime": mtime }),
            );
            continue;
        }
        let keep_as = if changed_here(&manifest, name) {
            format!(".conflict-{}", app.node_id)
        } else {
            String::new()
        };
        match write(app, root, &target, &content, &found_tag, &keep_as) {
            Ok(entry) => {
                manifest.insert(name.clone(), entry);
                touched = true;
            }
            Err(Refusal::Outside) => refused.push(name.clone()),
            Err(Refusal::Io(error)) => return Err(error),
        }
    }
    let gone: Vec<String> = manifest
        .keys()
        .filter(|name| !remote.iter().any(|(listed, _)| listed == *name))
        .cloned()
        .collect();
    for name in gone {
        let target = place(root, &name);
        if local.contains_key(&name)
            && let Some(target) = target.filter(|_| !changed_here(&manifest, &name))
        {
            std::fs::remove_file(target)?;
            manifest.shift_remove(&name);
            touched = true;
        } else if !local.contains_key(&name) {
            manifest.shift_remove(&name);
        }
    }
    if !refused.is_empty() {
        refused.sort();
        log::warn!(
            "{} shared file(s) of '{username}' were not placed, their paths leave the directory or cross a link: {}",
            refused.len(),
            refused
                .iter()
                .take(5)
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    let mut ahead = false;
    if send {
        for (name, (size, mtime)) in local_files(root) {
            if stamp_of(manifest.get(&name)) == Some((size, mtime)) {
                continue;
            }
            if size > MAX_BYTES {
                log::warn!(
                    "Shared file '{name}' of '{username}' is too large to sync; it stays on this node."
                );
                continue;
            }
            let Some(content) = read(root, &name) else {
                continue;
            };
            let sealed = filecrypt::seal(
                &app.settings.store_key,
                &app.settings.cluster_path,
                username,
                &content,
            )
            .map_err(|trouble| match trouble {
                Trouble::Failed(error) => error,
                Trouble::Unreadable(why) => io::Error::other(why),
            })?;
            // Over the version this pass knows alone: one sent since is another node's change.
            let known = remote
                .iter()
                .find(|(listed, _)| *listed == name)
                .map(|(_, tag)| tag_of(manifest.get(&name)).unwrap_or(tag).to_owned());
            let key = format!("{prefix}{name}");
            let tag = match store::put(app, &key, &sealed, known.as_deref(), known.is_none()) {
                Err(store::Failed::Conflict) => {
                    ahead = true;
                    continue;
                }
                put => put?,
            };
            manifest.insert(name, json!({ "etag": tag, "size": size, "mtime": mtime }));
        }
    }
    write_manifest(app, username, manifest)?;
    Ok((touched, ahead))
}

/// Sync on a blocking thread and log, rather than return, what goes wrong.
async fn run(app: &Arc<App>, username: &str, root: &Path, send: bool) {
    if !enabled(app) {
        return;
    }
    let (synced, name, path) = (app.clone(), username.to_owned(), root.to_path_buf());
    let touched = match tokio::task::spawn_blocking(move || sync_now(&synced, &name, &path, send))
        .await
        .map_err(io::Error::other)
        .and_then(|done| done)
    {
        Ok(touched) => touched,
        Err(error) => {
            log::warn!("Could not sync the shared files of '{username}': {error}");
            true
        }
    };
    if touched {
        app.storage_usage.changed(root);
    }
}

/// Bring a user's shared files on this node up to date, taking what the store has and sending
/// nothing.
pub async fn pull(app: &Arc<App>, username: &str, root: &Path) {
    run(app, username, root, false).await;
}

/// [`pull`] in the background, as a session starts over the files.
pub fn pull_later(app: &Arc<App>, username: &str, root: &Path) {
    let (app, username, root) = (app.clone(), username.to_owned(), root.to_path_buf());
    tokio::spawn(async move { pull(&app, &username, &root).await });
}

/// Fetch the one shared file a launch opens, and tell whether it is on this node.
pub async fn pull_file(app: &Arc<App>, username: &str, root: &Path, name: &str) -> bool {
    let here = || root.join(name).is_file();
    if !enabled(app) {
        return here();
    }
    let (fetched, owner, path, file) = (
        app.clone(),
        username.to_owned(),
        root.to_path_buf(),
        name.to_owned(),
    );
    match tokio::task::spawn_blocking(move || pull_file_now(&fetched, &owner, &path, &file))
        .await
        .map_err(io::Error::other)
        .and_then(|done| done)
    {
        Ok((is_here, placed)) => {
            app.storage_usage.stored(root, placed);
            is_here
        }
        Err(error) => {
            log::warn!("Could not fetch the shared file '{name}' of '{username}': {error}");
            here()
        }
    }
}

/// Remove a deleted user's shared files from the store, and the key they were sealed under.
///
/// # Errors
///
/// The store failed.
pub fn forget(app: &App, username: &str) -> io::Result<()> {
    for key in store::list(app, &format!("files/{username}/")).keys() {
        store::delete(app, key)?;
    }
    filecrypt::forget(&app.settings.cluster_path, username)?;
    match std::fs::remove_file(manifest_path(app, username)) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// Send what changed in a user's shared files here and take what changed elsewhere.
pub async fn sync(app: &Arc<App>, username: &str, root: &Path) {
    run(app, username, root, true).await;
}

/// [`sync`] in the background, as when a session stops.
pub fn push_later(app: &Arc<App>, username: &str, root: &Path) {
    let (app, username, root) = (app.clone(), username.to_owned(), root.to_path_buf());
    tokio::spawn(async move { sync(&app, &username, &root).await });
}
