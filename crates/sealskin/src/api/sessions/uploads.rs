// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Chunked uploads, scoped to the uploading user: an upload lives under
//! `<upload_dir>/<username>/<upload uuid>/` beside its `metadata.json`, and every consumer names
//! the authenticated user, so no user reads or completes another's.

use std::path::{Path, PathBuf};

use axum::Router;
use axum::extract::{FromRequest, Path as Param, Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, post};
use base64::Engine as _;
use serde_json::{Value, json};

use super::super::accounts::WithStorage;
use super::super::{Document, HttpError, Shared, SignedIn, answer};
use super::{check_storage, model, text};
use crate::form::{Field, Kind};
use crate::{audit, fsutil, users};

/// The most one chunk may carry; the clients send 1-2 MiB.
pub(super) const MAX_CHUNK_BYTES: usize = 8 * 1024 * 1024;
/// Chunk files one upload may hold.
const MAX_CHUNKS: usize = 1_000_000;
/// Uploads a user may have open at once.
pub(super) const MAX_OPEN_UPLOADS: usize = 16;
/// Seconds an upload may sit unfinished before the next one its user starts clears it.
const UPLOAD_TTL_SECONDS: f64 = 24.0 * 3600.0;
/// Seconds without a new chunk after which an upload gives way to a new one of its user's that
/// would be one too many. A chunk takes far less on any connection an upload ends on.
const GIVES_WAY_SECONDS: f64 = 30.0 * 60.0;
/// What the name of an upload that gave way, or that its user gave up, starts with until its files
/// are deleted.
const GONE: &str = "gone-";

pub(super) fn routes() -> Router<Shared> {
    Router::new()
        .route("/api/upload/initiate", post(initiate))
        .route("/api/upload/chunk", post(chunk))
        .route("/api/upload/to_storage", post(to_storage))
        .route("/api/upload/{upload_id}", delete(give_up))
}

fn no_upload() -> HttpError {
    HttpError::new(StatusCode::NOT_FOUND, "Upload session not found.")
}

/// An upload's id: a lower-case UUID.
fn validate_upload_id(upload_id: &str) -> Result<&str, HttpError> {
    let lower = upload_id
        .bytes()
        .all(|byte| byte == b'-' || byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
    if lower && crate::running::is_uuid(upload_id) {
        Ok(upload_id)
    } else {
        Err(HttpError::new(
            StatusCode::BAD_REQUEST,
            "Invalid upload id.",
        ))
    }
}

/// A user's upload directory, made where it is missing.
pub(in crate::api) fn user_upload_root(app: &Shared, username: &str) -> Result<PathBuf, HttpError> {
    let refused = || HttpError::new(StatusCode::BAD_REQUEST, "Invalid username.");
    if !users::is_plain_name(username) {
        return Err(refused());
    }
    let root =
        fsutil::safe_join(Path::new(&app.settings.upload_dir), &[username]).ok_or_else(refused)?;
    let mut builder = std::fs::DirBuilder::new();
    std::os::unix::fs::DirBuilderExt::mode(builder.recursive(true), 0o700);
    let _ = builder.create(&root);
    Ok(root)
}

/// The directory of one of a user's uploads.
pub(in crate::api) fn upload_path(
    app: &Shared,
    username: &str,
    upload_id: &str,
) -> Result<PathBuf, HttpError> {
    let upload_id = validate_upload_id(upload_id)?;
    fsutil::safe_join(&user_upload_root(app, username)?, &[upload_id])
        .ok_or_else(|| HttpError::new(StatusCode::BAD_REQUEST, "Invalid upload id."))
}

/// A reassembled upload's bytes, `None` where it is larger than `limit`; the file is gone
/// after either way.
pub(in crate::api) async fn take_reassembled(
    path: PathBuf,
    limit: Option<u64>,
) -> std::io::Result<Option<Vec<u8>>> {
    fsutil::joined(tokio::task::spawn_blocking(move || {
        let too_large = limit.is_some_and(|limit| {
            std::fs::metadata(&path).map_or(0, |metadata| metadata.len()) > limit
        });
        let read = if too_large {
            Ok(None)
        } else {
            std::fs::read(&path).map(Some)
        };
        let _ = std::fs::remove_file(&path);
        read
    }))
    .await
}

/// An upload's chunks put together in a file of its own, which the caller removes; the upload
/// is gone after.
pub(in crate::api) async fn reassemble(
    app: &Shared,
    username: &str,
    upload_id: &str,
    total_chunks: i64,
) -> Result<PathBuf, HttpError> {
    let directory = upload_path(app, username, upload_id)?;
    if !directory.is_dir() {
        return Err(no_upload());
    }
    for index in 0..total_chunks.max(0) {
        if !directory.join(format!("chunk_{index}")).exists() {
            return Err(HttpError::new(
                StatusCode::BAD_REQUEST,
                &format!("Missing chunk {index} for upload."),
            ));
        }
    }
    let root = user_upload_root(app, username)?;
    let upload_id = upload_id.to_owned();
    tokio::task::spawn_blocking(move || {
        // Put together, which takes a large one a while, it is under way.
        let _ = std::fs::File::open(&directory)
            .and_then(|directory| directory.set_modified(std::time::SystemTime::now()));
        let joined = (|| -> std::io::Result<PathBuf> {
            let mut file = tempfile::Builder::new()
                .prefix("reassembled-")
                .tempfile_in(&root)?;
            for index in 0..total_chunks.max(0) {
                let mut chunk = std::fs::File::open(directory.join(format!("chunk_{index}")))?;
                std::io::copy(&mut chunk, file.as_file_mut())?;
            }
            Ok(file.keep()?.1)
        })();
        let _ = std::fs::remove_dir_all(&directory);
        joined.map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                // Given up meanwhile.
                return no_upload();
            }
            log::error!("Failed to reassemble file for upload {upload_id}: {error}");
            HttpError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to reassemble file.",
            )
        })
    })
    .await
    .unwrap_or_else(|_| {
        Err(HttpError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to reassemble file.",
        ))
    })
}

/// Room for one more of a user's uploads, after clearing those idle past [`UPLOAD_TTL_SECONDS`].
/// Where as many are open as a user may have, the one idle the longest gives way, if it has been
/// for [`GIVES_WAY_SECONDS`]: it broke off, as nothing under way sends so little.
fn make_room(app: &Shared, root: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(root) else {
        return true;
    };
    let now = std::time::SystemTime::now();
    let mut open = Vec::new();
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let idle = std::fs::metadata(&path)
            .and_then(|metadata| metadata.modified())
            .ok()
            .and_then(|modified| now.duration_since(modified).ok())
            .map_or(0.0, |idle| idle.as_secs_f64());
        let gone = entry
            .file_name()
            .as_encoded_bytes()
            .starts_with(GONE.as_bytes());
        if gone || idle > UPLOAD_TTL_SECONDS {
            let _ = std::fs::remove_dir_all(&path);
        } else {
            open.push((idle, path));
        }
    }
    if open.len() < MAX_OPEN_UPLOADS {
        return true;
    }
    let taken_out = root.join(format!("{GONE}{}", crate::catalog::random_uuid()));
    let writing = app
        .running
        .writing
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let broken_off = open
        .iter()
        .filter(|(idle, path)| *idle > GIVES_WAY_SECONDS && !writing.contains_key(path))
        .max_by(|(one, _), (other, _)| one.total_cmp(other));
    let gave_way = broken_off.is_some_and(|(_, path)| std::fs::rename(path, &taken_out).is_ok());
    drop(writing);
    // Every user's chunks wait for that lock, and an upload may hold a great many files.
    if gave_way {
        let _ = std::fs::remove_dir_all(&taken_out);
    }
    gave_way && open.len() == MAX_OPEN_UPLOADS
}

/// `POST /api/upload/initiate`: start an upload that fits the user's storage limit.
async fn initiate(
    State(app): State<Shared>,
    user: SignedIn,
    request: Request,
) -> Result<Response, HttpError> {
    check_storage(&app, &user).await?;
    let Document(body) = Document::from_request(request, &app).await?;
    let taken = model(
        "UploadInitiateRequest",
        &[
            Field::required("filename", Kind::Text),
            Field::required("total_size", Kind::Int),
        ],
        &body,
    )?;
    let total_size = taken["total_size"].as_i64().unwrap_or_default();
    let limit = user.effective.get("storage_limit").and_then(Value::as_f64);
    #[expect(
        clippy::cast_precision_loss,
        reason = "Python compares the int as a float"
    )]
    let too_large = limit.is_some_and(|limit| {
        !user.is_admin && limit >= 0.0 && total_size as f64 > limit * 1024f64.powi(3)
    });
    if total_size < 0 || too_large {
        return Err(HttpError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "The file is larger than this account may store.",
        ));
    }
    let root = user_upload_root(&app, &user.username)?;
    let of = app.clone();
    let room = tokio::task::spawn_blocking(move || make_room(&of, &root)).await;
    if !room.unwrap_or(false) {
        return Err(HttpError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "Too many uploads in progress; finish or wait for one.",
        ));
    }
    let upload_id = crate::catalog::random_uuid();
    let directory = upload_path(&app, &user.username, &upload_id)?;
    let metadata = audit::python_json(&json!({
        "filename": text(&taken, "filename"),
        "size": total_size,
        "started": crate::running::now(),
    }));
    fsutil::joined(tokio::task::spawn_blocking(move || {
        let mut builder = std::fs::DirBuilder::new();
        std::os::unix::fs::DirBuilderExt::mode(builder.recursive(true), 0o700);
        builder.create(&directory)?;
        std::fs::write(directory.join("metadata.json"), metadata)
    }))
    .await
    .map_err(|error| super::super::accounts::internal(&error.to_string()))?;
    Ok(answer(StatusCode::OK, &json!({ "upload_id": upload_id })))
}

/// Python's `base64.b64decode` without `validate`: what is not of the alphabet skipped, the
/// padding required.
fn lenient_b64(text: &str) -> Result<Vec<u8>, String> {
    let kept: String = text
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '+' | '/' | '='))
        .collect();
    let data = kept.trim_end_matches('=');
    if data.len() % 4 == 1 {
        return Err(format!(
            "Invalid base64-encoded string: number of data characters ({}) cannot be 1 more than a multiple of 4",
            data.len()
        ));
    }
    super::super::STRICT
        .decode(kept.as_bytes())
        .map_err(|_| "Incorrect padding".to_owned())
}

/// Hold a chunk of `length` bytes against its upload's declared size and `most_chunks`, and record
/// it as being written; the directory's listing and the writes under way are read under one lock.
pub(super) fn admit_chunk(
    app: &Shared,
    directory: &Path,
    name: &str,
    index: i64,
    length: u64,
    ticket: u64,
    most_chunks: usize,
) -> Result<(), HttpError> {
    let declared = std::fs::read(directory.join("metadata.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .and_then(|metadata| metadata.get("size").and_then(Value::as_i64))
        .unwrap_or_default();
    // Each chunk before this one holds a byte at least: an empty chunk is an empty file's only one.
    if (length == 0 && (declared != 0 || index != 0)) || index >= declared.max(1) {
        return Err(HttpError::new(
            StatusCode::BAD_REQUEST,
            "Invalid chunk index.",
        ));
    }
    let mut writing = app
        .running
        .writing
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut sizes: std::collections::HashMap<String, u64> = std::fs::read_dir(directory)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            name.starts_with("chunk_")
                .then(|| Some((name, entry.metadata().ok()?.len())))
                .flatten()
        })
        .collect();
    let writers = writing.entry(directory.to_path_buf()).or_default();
    for (_, other, size) in writers.iter() {
        let kept = sizes.get(other).copied().unwrap_or_default().max(*size);
        sizes.insert(other.clone(), kept);
    }
    sizes.remove(name);
    let refuse = |writing: &mut crate::running::Writing, detail: &str| {
        if writing.get(directory).is_some_and(Vec::is_empty) {
            writing.remove(directory);
        }
        HttpError::new(StatusCode::PAYLOAD_TOO_LARGE, detail)
    };
    if sizes.len() >= most_chunks {
        return Err(refuse(&mut writing, "The upload has too many chunks."));
    }
    let held: u64 = sizes.values().sum();
    if i64::try_from(held + length).unwrap_or(i64::MAX) > declared {
        return Err(refuse(
            &mut writing,
            "The upload's chunks pass its declared size.",
        ));
    }
    writing
        .entry(directory.to_path_buf())
        .or_default()
        .push((ticket, name.to_owned(), length));
    Ok(())
}

/// `POST /api/upload/chunk`: one chunk of an upload, the chunks together held to its size.
async fn chunk(
    State(app): State<Shared>,
    user: SignedIn,
    Document(body): Document,
) -> Result<Response, HttpError> {
    let taken = model(
        "UploadChunkRequest",
        &[
            Field::required("upload_id", Kind::Text),
            Field::required("chunk_index", Kind::Int),
            Field::required("chunk_data_b64", Kind::Text),
        ],
        &body,
    )?;
    let index = taken["chunk_index"].as_i64().unwrap_or(-1);
    let invalid = || HttpError::new(StatusCode::BAD_REQUEST, "Invalid chunk index.");
    if index < 0 {
        return Err(invalid());
    }
    let directory = upload_path(&app, &user.username, text(&taken, "upload_id"))?;
    if !directory.is_dir() {
        return Err(no_upload());
    }
    let too_large = || HttpError::new(StatusCode::PAYLOAD_TOO_LARGE, "Chunk too large.");
    let encoded = text(&taken, "chunk_data_b64");
    if encoded.chars().count() > 4 * MAX_CHUNK_BYTES.div_ceil(3) {
        return Err(too_large());
    }
    let data = lenient_b64(encoded).map_err(|why| {
        HttpError::new(
            StatusCode::BAD_REQUEST,
            &format!("Invalid Base64 chunk data: {why}"),
        )
    })?;
    if data.len() > MAX_CHUNK_BYTES {
        return Err(too_large());
    }
    let name = format!("chunk_{index}");
    let ticket = app.running.ticket();
    let (admitting, room, chunk, length) = (
        app.clone(),
        directory.clone(),
        name.clone(),
        data.len() as u64,
    );
    tokio::task::spawn_blocking(move || {
        admit_chunk(&admitting, &room, &chunk, index, length, ticket, MAX_CHUNKS)
    })
    .await
    .map_err(|error| super::super::accounts::internal(&error.to_string()))??;
    let path = directory.join(&name);
    let written = tokio::task::spawn_blocking(move || std::fs::write(path, data)).await;
    {
        let mut writing = app
            .running
            .writing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(writers) = writing.get_mut(&directory) {
            writers.retain(|(other, _, _)| *other != ticket);
            if writers.is_empty() {
                writing.remove(&directory);
            }
        }
    }
    match written {
        Ok(Ok(())) => Ok(answer(
            StatusCode::OK,
            &json!({ "status": "ok", "chunk_index": index }),
        )),
        // Given up meanwhile.
        Ok(Err(error)) if error.kind() == std::io::ErrorKind::NotFound => Err(no_upload()),
        Ok(Err(error)) => Err(super::super::accounts::internal(&error.to_string())),
        Err(error) => Err(super::super::accounts::internal(&error.to_string())),
    }
}

/// `DELETE /api/upload/{upload_id}`: an upload its user gives up, whose place another may take at
/// once, also while a chunk of it is written or it is put together.
async fn give_up(
    State(app): State<Shared>,
    user: SignedIn,
    Param(upload_id): Param<String>,
) -> Result<Response, HttpError> {
    let directory = upload_path(&app, &user.username, &upload_id)?;
    let taken_out = directory.with_file_name(format!("{GONE}{}", crate::catalog::random_uuid()));
    fsutil::joined(tokio::task::spawn_blocking(move || {
        std::fs::rename(&directory, &taken_out)?;
        let _ = std::fs::remove_dir_all(&taken_out);
        Ok(())
    }))
    .await
    .map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => no_upload(),
        _ => super::super::accounts::internal(&error.to_string()),
    })?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// Move a reassembled upload into a directory under `filename`, or the next free variant; the
/// name it took. A name that is no file's is refused and the upload removed.
pub(in crate::api) async fn place(
    reassembled: PathBuf,
    base: PathBuf,
    directory: PathBuf,
    filename: &str,
) -> Result<Result<String, fsutil::Refusal>, HttpError> {
    let name = fsutil::basename(filename).to_owned();
    if matches!(name.as_str(), "" | "." | "..") {
        let _ = fsutil::joined(tokio::task::spawn_blocking(move || {
            std::fs::remove_file(reassembled)
        }))
        .await;
        return Err(HttpError::new(
            StatusCode::BAD_REQUEST,
            "Invalid file name.",
        ));
    }
    let placed = tokio::task::spawn_blocking(move || {
        let placed = fsutil::place_file(&reassembled, &base, &directory, &name, 0o644);
        if placed.is_err() && reassembled.exists() {
            let _ = std::fs::remove_file(&reassembled);
        }
        placed
    })
    .await
    .map_err(|error| super::super::accounts::internal(&error.to_string()))?;
    Ok(placed)
}

/// The size of a file, none for one that cannot be read.
pub(in crate::api) fn size_of(path: &Path) -> u64 {
    std::fs::metadata(path)
        .map(|metadata| metadata.len())
        .unwrap_or_default()
}

/// `POST /api/upload/to_storage`: an upload kept in the user's shared files.
async fn to_storage(
    State(app): State<Shared>,
    WithStorage(user): WithStorage,
    request: Request,
) -> Result<Response, HttpError> {
    check_storage(&app, &user).await?;
    let Document(body) = Document::from_request(request, &app).await?;
    let taken = model(
        "UploadToStorageRequest",
        &[
            Field::required("filename", Kind::Text),
            Field::required("upload_id", Kind::Text),
            Field::required("total_chunks", Kind::Int),
            Field::required("home_name", Kind::Text),
        ],
        &body,
    )?;
    let username = user.username.as_str();
    let storage = Path::new(&app.settings.storage_path);
    let home = text(&taken, "home_name");
    // The shared files' own directory is made below.
    if home != users::SHARED_FILES_DIR
        && !users::home_dirs(storage, username)
            .iter()
            .any(|name| name == home)
    {
        return Err(HttpError::new(
            StatusCode::NOT_FOUND,
            &format!("Home directory '{home}' not found for user."),
        ));
    }
    let total = taken["total_chunks"].as_i64().unwrap_or_default();
    let reassembled = reassemble(&app, username, text(&taken, "upload_id"), total).await?;
    let filename = text(&taken, "filename");
    let destination = storage.join(username).join(users::SHARED_FILES_DIR);
    let _ = fsutil::make_dirs(destination.clone(), 0o755).await;
    let size = size_of(&reassembled);
    let placed = place(
        reassembled,
        destination.clone(),
        destination.clone(),
        filename,
    )
    .await?;
    let actual = placed.map_err(|error| {
        log::error!("Failed to move reassembled file to storage for user '{username}': {error}");
        HttpError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not place file in session storage.",
        )
    })?;
    app.storage_usage.stored(&destination, size);
    let safe = fsutil::basename(filename);
    log::info!("User '{username}' uploaded file '{actual}' (as '{safe}') to shared storage.");
    Ok(answer(
        StatusCode::OK,
        &json!({ "status": "success", "message": format!("File '{safe}' uploaded successfully.") }),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_upload_id_is_a_lower_case_uuid() {
        let good = "123e4567-e89b-12d3-a456-426614174000";
        assert_eq!(validate_upload_id(good).ok(), Some(good));
        for bad in ["", "../etc", "123E4567-E89B-12D3-A456-426614174000", "abc"] {
            assert!(validate_upload_id(bad).is_err(), "{bad}");
        }
    }

    #[tokio::test]
    async fn upload_id_validation_and_user_scoping() {
        let state = tempfile::tempdir().expect("a directory");
        let app = crate::api::tests::start_with(state.path(), &[]);
        let good = "123e4567-e89b-12d3-a456-426614174000";
        let path = upload_path(&app, "alice", good).expect("a path");
        assert!(path.starts_with(Path::new(&app.settings.upload_dir).join("alice")));
        assert!(upload_path(&app, "../bob", good).is_err());
    }

    #[tokio::test]
    async fn names_ending_in_a_newline_are_refused() {
        let state = tempfile::tempdir().expect("a directory");
        let app = crate::api::tests::start_with(state.path(), &[]);
        let good = "123e4567-e89b-12d3-a456-426614174000";
        assert!(validate_upload_id(&format!("{good}\n")).is_err());
        assert!(upload_path(&app, "alice\n", good).is_err());
        assert!(super::super::files::validated_path(&app, "alice", "home\n", "", false).is_err());
        let storage = state.path().join("homes");
        assert!(crate::users::create_home_dir(&storage, "alice", "home\n").is_err());
        assert!(!crate::config_store::is_safe_name("Default\n"));
        assert!(!crate::launch::is_valid_timezone("Etc/UTC\n"));
    }

    #[test]
    fn base64_is_read_as_python_reads_it_without_validate() {
        assert_eq!(lenient_b64("aGVs\nbG8=").as_deref(), Ok(&b"hello"[..]));
        assert!(lenient_b64("a").is_err());
        assert!(lenient_b64("aGVsbG8").is_err());
    }
}
