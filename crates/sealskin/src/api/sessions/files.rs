// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The file manager over a user's home directories.
//!
//! Every path it acts on lies inside the home it names, and is checked again against the object
//! it opened ([`fsutil::open_within`]): the user's session containers write the tree, and can
//! swap a link in after a path was resolved.

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use axum::Router;
use axum::extract::{Path as Param, Query, State};
use axum::http::StatusCode;
use axum::response::Response;
use axum::routing::{get, post};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Map, Value, json};

use super::super::accounts::WithStorage;
use super::super::{Document, HttpError, Shared, SignedIn, answer};
use super::uploads::{place, reassemble, size_of};
use super::{model, query_int, text};
use crate::form::{Field, Kind};
use crate::{fsutil, users};

/// The bytes of one downloaded chunk.
const CHUNK_SIZE: u64 = 2 * 1024 * 1024;

pub(super) fn routes() -> Router<Shared> {
    Router::new()
        .route("/api/files/download/chunk/{home_dir}", get(download_chunk))
        .route("/api/files/create_folder/{home_dir}", post(create_folder))
        .route("/api/files/delete/{home_dir}", post(delete))
        .route("/api/files/delete_status/{task_id}", get(delete_status))
        .route("/api/files/list/{home_dir}", get(list))
        .route("/api/files/upload_to_dir/{home_dir}", post(upload_to_dir))
        .route("/api/files/launch_from_storage", post(launch_from_storage))
}

/// The resolved root of one of a user's home directories, or of their shared files, which are
/// there before their first session too.
pub(in crate::api) fn home_base(
    app: &Shared,
    username: &str,
    home: &str,
) -> Result<PathBuf, HttpError> {
    if !users::is_plain_name(home) {
        return Err(HttpError::new(
            StatusCode::BAD_REQUEST,
            "Invalid home directory name.",
        ));
    }
    let storage = Path::new(&app.settings.storage_path);
    let denied = || {
        HttpError::new(
            StatusCode::FORBIDDEN,
            &format!("Access to home directory '{home}' denied."),
        )
    };
    if home == users::SHARED_FILES_DIR {
        users::make_shared_files(storage, username);
    }
    if !users::home_dirs(storage, username)
        .iter()
        .any(|name| name == home)
    {
        return Err(denied());
    }
    let base = fsutil::safe_join(storage, &[username, home]).ok_or_else(denied)?;
    if !base.is_dir() {
        return Err(HttpError::new(
            StatusCode::NOT_FOUND,
            "Home directory not found.",
        ));
    }
    Ok(base)
}

/// A path inside one of a user's home directories, refusing traversal; `files.get_validated_path`.
pub(in crate::api) fn validated_path(
    app: &Shared,
    username: &str,
    home: &str,
    sub_path: &str,
    check_existence: bool,
) -> Result<PathBuf, HttpError> {
    let base = home_base(app, username, home)?;
    let normalized = fsutil::normpath(sub_path);
    let normalized = normalized.trim_start_matches('/');
    let traversal = || {
        HttpError::new(
            StatusCode::FORBIDDEN,
            "Directory traversal attempt detected.",
        )
    };
    if normalized.split('/').any(|part| part == "..") {
        return Err(traversal());
    }
    let full = fsutil::safe_join(&base, &[normalized]).ok_or_else(traversal)?;
    if check_existence && !full.exists() {
        return Err(HttpError::new(StatusCode::NOT_FOUND, "Path not found."));
    }
    #[cfg(test)]
    swap_after_validation(&full);
    Ok(full)
}

/// Paths a test swaps for a link as they are validated: the path, how many levels above it the
/// swap is made, and the link's target.
#[cfg(test)]
pub(in crate::api) static SWAPS: std::sync::Mutex<Vec<(PathBuf, usize, PathBuf)>> =
    std::sync::Mutex::new(Vec::new());

/// Make the swap a test asked for once `path` is validated, as a session's user can between the
/// check and the use.
#[cfg(test)]
fn swap_after_validation(path: &Path) {
    let mut swaps = SWAPS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(at) = swaps.iter().position(|(validated, _, _)| validated == path) else {
        return;
    };
    let (_, up, target) = swaps.remove(at);
    let mut spot = path.to_path_buf();
    for _ in 0..up {
        spot.pop();
    }
    let aside = PathBuf::from(format!("{}.aside", spot.display()));
    std::fs::rename(&spot, aside).expect("moved aside");
    std::os::unix::fs::symlink(target, &spot).expect("a link");
}

/// `GET /api/files/download/chunk/{home_dir}`: one 2 MiB chunk of a file as base64.
async fn download_chunk(
    State(app): State<Shared>,
    WithStorage(user): WithStorage,
    Param(home): Param<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Response, HttpError> {
    let index = query_int(&query, "chunk_index", None, Some(0), None);
    let path = query
        .get("path")
        .cloned()
        .ok_or_else(|| super::query_refusal("missing", "path", "Field required", None));
    let (path, index) = super::super::apps::both(path, index)?;
    let validated = validated_path(&app, &user.username, &home, &path, true)?;
    let gone = || HttpError::new(StatusCode::NOT_FOUND, "File not found or is a directory.");
    if !validated.is_file() {
        return Err(gone());
    }
    let base = home_base(&app, &user.username, &home)?;
    let offset = u64::try_from(index)
        .unwrap_or_default()
        .saturating_mul(CHUNK_SIZE);
    let read = tokio::task::spawn_blocking(move || -> Result<Vec<u8>, fsutil::Refusal> {
        let fd = fsutil::open_within(&base, &validated, nix::fcntl::OFlag::O_RDONLY, 0o644)?;
        let mut file = std::fs::File::from(fd);
        if !file.metadata()?.is_file() {
            return Err(std::io::Error::from(std::io::ErrorKind::IsADirectory).into());
        }
        file.seek(SeekFrom::Start(offset))?;
        let mut data = Vec::new();
        file.take(CHUNK_SIZE).read_to_end(&mut data)?;
        Ok(data)
    })
    .await
    .map_err(|error| super::super::accounts::internal(&error.to_string()))?;
    let data = match read {
        Ok(data) => data,
        Err(fsutil::Refusal::Outside) => return Err(gone()),
        Err(fsutil::Refusal::Io(error)) => {
            log::error!("Error reading chunk for file {path}: {error}");
            return Err(HttpError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Error reading file chunk.",
            ));
        }
    };
    Ok(answer(
        StatusCode::OK,
        &json!({
            "chunk_data_b64": STANDARD.encode(&data),
            "is_last_chunk": (data.len() as u64) < CHUNK_SIZE,
        }),
    ))
}

/// `POST /api/files/create_folder/{home_dir}`: a folder.
async fn create_folder(
    State(app): State<Shared>,
    WithStorage(user): WithStorage,
    Param(home): Param<String>,
    Document(body): Document,
) -> Result<Response, HttpError> {
    let taken = model(
        "CreateFolderRequest",
        &[
            Field::required("path", Kind::Text),
            Field::required("folder_name", Kind::Text).matching(r"^[^/\\]+$"),
        ],
        &body,
    )?;
    let name = text(&taken, "folder_name");
    let parent = validated_path(&app, &user.username, &home, text(&taken, "path"), true)?;
    let folder = fsutil::safe_join(&parent, &[name])
        .ok_or_else(|| HttpError::new(StatusCode::BAD_REQUEST, "Invalid folder name."))?;
    let exists = || {
        HttpError::new(
            StatusCode::CONFLICT,
            &format!("Folder '{name}' already exists."),
        )
    };
    if folder == parent || folder.exists() {
        return Err(exists());
    }
    let base = home_base(&app, &user.username, &home)?;
    let parent_fd = fsutil::open_directory_within(&base, &parent).map_err(|_| {
        HttpError::new(StatusCode::FORBIDDEN, "Path is outside the home directory.")
    })?;
    match nix::sys::stat::mkdirat(
        &parent_fd,
        name,
        nix::sys::stat::Mode::from_bits_truncate(0o777),
    ) {
        Ok(()) => {}
        Err(nix::errno::Errno::EEXIST) => return Err(exists()),
        Err(errno) => {
            return Err(HttpError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                &format!(
                    "Could not create folder: {}",
                    crate::fsutil::python_os_error(&std::io::Error::from(errno), &folder)
                ),
            ));
        }
    }
    Ok(answer(
        StatusCode::OK,
        &json!({ "message": format!("Folder '{name}' created successfully.") }),
    ))
}

/// What a deletion task in the background ends with, as its status words it.
async fn perform_deletion(
    app: Shared,
    task_id: String,
    username: String,
    home: String,
    paths: Vec<String>,
) {
    let set = |status: &str, message: Option<&str>| {
        let mut tasks = app
            .running
            .deletions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(task) = tasks.get_mut(&task_id) {
            task.insert("status".into(), json!(status));
            if let Some(message) = message {
                task.insert("message".into(), json!(message));
            }
        }
    };
    set("processing", None);
    let storage = fsutil::safe_join(Path::new(&app.settings.storage_path), &[&username]);
    let outcome = async {
        let base = home_base(&app, &username, &home)?;
        let mut deleted = 0;
        for path in &paths {
            let validated = validated_path(&app, &username, &home, path, true)?;
            let base = base.clone();
            tokio::task::spawn_blocking(move || remove(&base, &validated))
                .await
                .map_err(|error| super::super::accounts::internal(&error.to_string()))??;
            deleted += 1;
        }
        Ok::<_, HttpError>(deleted)
    }
    .await;
    match outcome {
        Ok(deleted) => set(
            "completed",
            Some(&format!("Successfully deleted {deleted} items.")),
        ),
        Err(refused) if refused.status != StatusCode::INTERNAL_SERVER_ERROR => {
            set("error", refused.detail.as_str());
        }
        Err(refused) => {
            log::error!("Deletion task {task_id} failed: {}", refused.detail);
            set("error", Some("An error occurred during deletion."));
        }
    }
    if let Some(storage) = storage {
        app.storage_usage.changed(&storage);
    }
}

/// Remove a file or a tree through its opened parent, no link followed.
fn remove(base: &Path, target: &Path) -> Result<(), HttpError> {
    let (parent_fd, name) = fsutil::open_parent_within(base, target).map_err(|_| {
        HttpError::new(StatusCode::FORBIDDEN, "Path is outside the home directory.")
    })?;
    let failed = |error: std::io::Error| {
        if error.raw_os_error() == Some(13) {
            HttpError::new(
                StatusCode::FORBIDDEN,
                "Directory cannot be deleted because of perms: there are non PUID and PGID user owned files in those directories and we are not able to remove them",
            )
        } else {
            super::super::accounts::internal(&error.to_string())
        }
    };
    let stat = fsutil::lstat_at(&parent_fd, &name)
        .map_err(|error| super::super::accounts::internal(&error.to_string()))?;
    if fsutil::is_dir(&stat) {
        fsutil::rmtree_at(&parent_fd, &name).map_err(failed)
    } else {
        nix::unistd::unlinkat(
            &parent_fd,
            name.as_os_str(),
            nix::unistd::UnlinkatFlags::NoRemoveDir,
        )
        .map_err(|errno| super::super::accounts::internal(&errno.to_string()))
    }
}

/// `POST /api/files/delete/{home_dir}`: start deleting files and folders in the background.
async fn delete(
    State(app): State<Shared>,
    WithStorage(user): WithStorage,
    Param(home): Param<String>,
    Document(body): Document,
) -> Result<Response, HttpError> {
    let taken = model(
        "DeleteItemsRequest",
        &[Field::required("paths", Kind::Texts)],
        &body,
    )?;
    let paths: Vec<String> = taken["paths"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|path| path.as_str().map(str::to_owned))
        .collect();
    let task_id = crate::catalog::random_uuid();
    let mut task = Map::new();
    task.insert("status".into(), json!("pending"));
    task.insert("username".into(), json!(user.username));
    app.running
        .deletions
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(task_id.clone(), task);
    tokio::spawn(perform_deletion(
        app,
        task_id.clone(),
        user.username,
        home,
        paths,
    ));
    Ok(answer(
        StatusCode::OK,
        &json!({ "message": "Deletion task started.", "task_id": task_id }),
    ))
}

/// `GET /api/files/delete_status/{task_id}`: where a deletion is, here or on the node of the home
/// it is of; one that ended is forgotten once told.
async fn delete_status(
    State(app): State<Shared>,
    WithStorage(_): WithStorage,
    user: SignedIn,
    Param(task_id): Param<String>,
    axum::Extension(target): axum::Extension<super::super::RawTarget>,
) -> Result<Response, HttpError> {
    if let Some(told) = deletion_here(&app, &user.username, &task_id) {
        return Ok(answer(StatusCode::OK, &told));
    }
    let limit = Some(std::time::Duration::from_secs(5));
    let method = axum::http::Method::GET;
    super::super::cluster::gather_within(&app, &method, &target.0, &user, limit)
        .await
        .first()
        .map(|told| answer(StatusCode::OK, told))
        .ok_or_else(|| HttpError::new(StatusCode::NOT_FOUND, "Task not found."))
}

fn deletion_here(app: &Shared, username: &str, task_id: &str) -> Option<Value> {
    let mut tasks = app
        .running
        .deletions
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let task = tasks
        .get(task_id)
        .filter(|task| task.get("username").and_then(Value::as_str) == Some(username))
        .cloned()?;
    let status = task.get("status").cloned().unwrap_or(Value::Null);
    if matches!(status.as_str(), Some("completed" | "error")) {
        tasks.remove(task_id);
    }
    Some(json!({ "status": status, "message": task.get("message") }))
}

/// `GET /api/files/list/{home_dir}`: a directory, a page at a time, folders first.
async fn list(
    State(app): State<Shared>,
    WithStorage(user): WithStorage,
    Param(home): Param<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Response, HttpError> {
    let path = query.get("path").cloned().unwrap_or_else(|| "/".into());
    let page = query_int(&query, "page", Some(1), Some(1), None);
    let per_page = query_int(&query, "per_page", Some(50), Some(1), Some(200));
    let (page, per_page) = super::super::apps::both(page, per_page)?;
    let validated = validated_path(&app, &user.username, &home, &path, true)?;
    if !validated.is_dir() {
        return Err(HttpError::new(
            StatusCode::BAD_REQUEST,
            "Path is not a valid directory.",
        ));
    }
    let base = home_base(&app, &user.username, &home)?;
    let relative = validated
        .strip_prefix(&base)
        .map(|relative| relative.to_string_lossy().into_owned())
        .unwrap_or_default();
    let prefix = if relative.is_empty() {
        String::new()
    } else {
        format!("/{relative}")
    };
    let scanned =
        tokio::task::spawn_blocking(move || scan(&base, &validated, &prefix, page, per_page))
            .await
            .map_err(|error| super::super::accounts::internal(&error.to_string()))??;
    let (total, items) = scanned;
    Ok(answer(
        StatusCode::OK,
        &json!({ "items": items, "path": path, "page": page, "per_page": per_page, "total": total }),
    ))
}

/// The page of a directory's entries, folders first and by name in any case, and their count.
fn scan(
    base: &Path,
    directory: &Path,
    prefix: &str,
    page: i64,
    per_page: i64,
) -> Result<(usize, Vec<Value>), HttpError> {
    let reading = |error: std::io::Error| {
        HttpError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!(
                "Error reading directory: {}",
                fsutil::python_os_error(&error, directory)
            ),
        )
    };
    let dir_fd = match fsutil::open_directory_within(base, directory) {
        Ok(fd) => fd,
        Err(fsutil::Refusal::Outside) => {
            return Err(HttpError::new(
                StatusCode::FORBIDDEN,
                "Path is outside the home directory.",
            ));
        }
        Err(fsutil::Refusal::Io(error)) => return Err(reading(error)),
    };
    let mut entries: Vec<(bool, String)> = fsutil::list_at(&dir_fd)
        .map_err(reading)?
        .into_iter()
        .map(|name| {
            let is_dir = fsutil::lstat_at(&dir_fd, &name).is_ok_and(|stat| fsutil::is_dir(&stat));
            (is_dir, name.to_string_lossy().into_owned())
        })
        .collect();
    entries.sort_by_key(|(is_dir, name)| (!is_dir, name.to_lowercase()));
    let start = usize::try_from((page - 1).saturating_mul(per_page)).unwrap_or(usize::MAX);
    let mut items = Vec::new();
    for (_, name) in entries
        .iter()
        .skip(start)
        .take(usize::try_from(per_page).unwrap_or_default())
    {
        let Ok(stat) = fsutil::lstat_at(&dir_fd, std::ffi::OsStr::new(name)) else {
            continue;
        };
        #[expect(
            clippy::cast_precision_loss,
            reason = "Python's st_mtime is the same double"
        )]
        let mtime = stat.st_mtime as f64 + stat.st_mtime_nsec as f64 * 1e-9;
        items.push(json!({
            "name": name,
            "path": format!("{prefix}/{name}"),
            "is_dir": fsutil::is_dir(&stat),
            "size": stat.st_size,
            "mtime": mtime,
        }));
    }
    Ok((entries.len(), items))
}

/// `POST /api/files/upload_to_dir/{home_dir}`: a finished upload moved into a directory of a
/// home directory.
async fn upload_to_dir(
    State(app): State<Shared>,
    WithStorage(user): WithStorage,
    Param(home): Param<String>,
    Document(body): Document,
) -> Result<Response, HttpError> {
    let taken = model(
        "FinalizeUploadToDirRequest",
        &[
            Field::required("path", Kind::Text),
            Field::required("filename", Kind::Text),
            Field::required("upload_id", Kind::Text),
            Field::required("total_chunks", Kind::Int),
        ],
        &body,
    )?;
    let username = user.username.as_str();
    let destination = validated_path(&app, username, &home, text(&taken, "path"), true)?;
    if !destination.is_dir() {
        return Err(HttpError::new(
            StatusCode::BAD_REQUEST,
            "Destination path is not a valid directory.",
        ));
    }
    let base = home_base(&app, username, &home)?;
    let total = taken["total_chunks"].as_i64().unwrap_or_default();
    let reassembled = reassemble(&app, username, text(&taken, "upload_id"), total).await?;
    let size = size_of(&reassembled);
    let actual = match place(
        reassembled,
        base,
        destination.clone(),
        text(&taken, "filename"),
    )
    .await?
    {
        Ok(actual) => actual,
        Err(fsutil::Refusal::Outside) => {
            return Err(HttpError::new(
                StatusCode::FORBIDDEN,
                "Destination is outside the home directory.",
            ));
        }
        Err(fsutil::Refusal::Io(error)) => {
            log::error!("Failed to move finalized upload for user '{username}': {error}");
            return Err(HttpError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Could not place file in destination.",
            ));
        }
    };
    app.storage_usage.stored(&destination, size);
    log::info!(
        "User '{username}' uploaded '{actual}' to '{home}{}'",
        text(&taken, "path")
    );
    Ok(answer(
        StatusCode::OK,
        &json!({ "message": "File uploaded successfully." }),
    ))
}

/// `POST /api/files/launch_from_storage`: the launch context of a file of the shared files,
/// which the client opens the launcher with.
async fn launch_from_storage(
    WithStorage(_): WithStorage,
    Document(body): Document,
) -> Result<Response, HttpError> {
    let taken = model(
        "LaunchFromStorageRequest",
        &[Field::required("filename", Kind::Text)],
        &body,
    )?;
    Ok(answer(
        StatusCode::OK,
        &json!({
            "action": "launch",
            "context": { "action": "server-file", "filename": text(&taken, "filename") },
        }),
    ))
}
