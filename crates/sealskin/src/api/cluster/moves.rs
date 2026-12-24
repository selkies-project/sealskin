// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Moving a home directory from the node that holds it to another, as the Python server's `homes`
//! moves one. The move runs on the node that holds the directory: it refuses while a session has
//! it mounted, streams it to the other node as a tar archive over the peer channel, and only when
//! that node has unpacked all of it records the new location and deletes its own copy. A request
//! about a home another node holds is sent on to that node.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{FromRequest, FromRequestParts, Path as Param, Request, State};
use axum::http::StatusCode;
use axum::http::request::Parts;
use axum::response::Response;
use futures_util::{Stream, StreamExt as _};
use http_body_util::BodyExt;
use serde_json::{Map, Value, json};
use tokio::io::AsyncReadExt as _;

use super::super::{Admin, Document, HttpError, RawTarget, Shared, SignedIn, answer, header_text};
use crate::cluster::{self, peer};
use crate::form::{Field, Kind};
use crate::{fsutil, users};

/// Bytes read from tar at a time.
const CHUNK: usize = 1024 * 1024;

/// A home directory, by user and name.
type Home = (String, String);

/// The homes being moved, and how many launches and requests use each of the others.
#[derive(Default)]
struct Busy {
    moving: HashSet<Home>,
    used: HashMap<Home, usize>,
}

static BUSY: LazyLock<Mutex<Busy>> = LazyLock::new(Mutex::default);

fn busy() -> MutexGuard<'static, Busy> {
    BUSY.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A home directory in use by a launch or a request until dropped: no move of it starts.
#[derive(Debug)]
pub(in crate::api) struct InUse(Home);

impl InUse {
    /// # Errors
    ///
    /// 409 while the home is being moved: what is written to it then would go with this copy.
    pub(in crate::api) fn of(username: &str, home: &str) -> Result<Self, HttpError> {
        let key = (username.to_owned(), home.to_owned());
        let mut busy = busy();
        if busy.moving.contains(&key) {
            return Err(being_moved());
        }
        *busy.used.entry(key.clone()).or_default() += 1;
        Ok(Self(key))
    }
}

impl Drop for InUse {
    fn drop(&mut self) {
        let mut busy = busy();
        if let Some(count) = busy.used.get_mut(&self.0) {
            *count -= 1;
            if *count == 0 {
                busy.used.remove(&self.0);
            }
        }
    }
}

/// A move under way until dropped, however it ends.
struct Moving(Home);

impl Moving {
    fn of(username: &str, home: &str) -> Result<Self, HttpError> {
        let key = (username.to_owned(), home.to_owned());
        let mut busy = busy();
        if busy.used.contains_key(&key) {
            return Err(in_use());
        }
        if !busy.moving.insert(key.clone()) {
            return Err(being_moved());
        }
        Ok(Self(key))
    }
}

impl Drop for Moving {
    fn drop(&mut self) {
        busy().moving.remove(&self.0);
    }
}

fn being_moved() -> HttpError {
    HttpError::new(
        StatusCode::CONFLICT,
        "This home directory is being moved already.",
    )
}

fn in_use() -> HttpError {
    HttpError::new(
        StatusCode::CONFLICT,
        "Stop the sessions using this home directory first.",
    )
}

/// The directory of a user's home on this node.
fn home_path(app: &Shared, username: &str, home: &str) -> Result<PathBuf, HttpError> {
    fsutil::safe_join(
        std::path::Path::new(&app.settings.storage_path),
        &[fsutil::basename(username), fsutil::basename(home)],
    )
    .ok_or_else(|| HttpError::new(StatusCode::BAD_REQUEST, "Invalid home directory name."))
}

/// Whether a running session on this node has the home directory mounted.
fn is_mounted(app: &Shared, path: &std::path::Path) -> bool {
    let path = fsutil::realpath(path);
    app.sessions
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .values()
        .filter_map(|session| session.get("host_mount_path").and_then(Value::as_str))
        .any(|mount| !mount.is_empty() && fsutil::realpath(std::path::Path::new(mount)) == path)
}

/// A tar archive of a directory, its chunks as tar writes them; `failed` holds what tar said
/// where it did not finish cleanly.
fn archive(
    directory: PathBuf,
    name: String,
    failed: Arc<Mutex<Option<String>>>,
) -> std::io::Result<impl Stream<Item = Result<Bytes, std::io::Error>>> {
    let mut child = tokio::process::Command::new("tar")
        .arg("-C")
        .arg(directory)
        .args(["-cf", "-", "--"])
        .arg(name)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let stdout = child.stdout.take();
    let (sender, receiver) = tokio::sync::mpsc::channel::<std::io::Result<Bytes>>(4);
    tokio::spawn(async move {
        let Some(mut stdout) = stdout else {
            return;
        };
        loop {
            let mut buffer = vec![0; CHUNK];
            match stdout.read(&mut buffer).await {
                Ok(0) => break,
                Ok(read) => {
                    buffer.truncate(read);
                    if sender.send(Ok(Bytes::from(buffer))).await.is_err() {
                        return;
                    }
                }
                Err(error) => {
                    let _ = sender.send(Err(error)).await;
                    return;
                }
            }
        }
        let mut said = String::new();
        if let Some(mut stderr) = child.stderr.take() {
            let _ = stderr.read_to_string(&mut said).await;
        }
        if !child.wait().await.is_ok_and(|status| status.success()) {
            let tail: String = said
                .chars()
                .rev()
                .take(300)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            *failed.lock().unwrap_or_else(PoisonError::into_inner) = Some(tail);
        }
    });
    Ok(tokio_stream(receiver))
}

fn tokio_stream<T: Send + 'static>(
    mut receiver: tokio::sync::mpsc::Receiver<T>,
) -> impl Stream<Item = T> {
    futures_util::stream::poll_fn(move |context| receiver.poll_recv(context))
}

/// Move a home directory on this node to the node `target`.
///
/// # Errors
///
/// 404 where the directory is not here, 409 while it is in use or already moving, 400 for a
/// target that cannot take it, 502 where the transfer fails, in which case nothing changed.
async fn migrate(
    app: &Shared,
    username: &str,
    home: &str,
    target: &str,
) -> Result<Response, HttpError> {
    if !users::is_plain_name(home) || home == users::SHARED_FILES_DIR {
        return Err(HttpError::new(
            StatusCode::BAD_REQUEST,
            "Invalid home directory name.",
        ));
    }
    let path = home_path(app, username, home)?;
    let user_storage =
        std::path::Path::new(&app.settings.storage_path).join(fsutil::basename(username));
    if !users::dir_names(&user_storage).contains(&home.to_owned()) {
        return Err(HttpError::new(
            StatusCode::NOT_FOUND,
            &format!("Home directory '{home}' is not on this node."),
        ));
    }
    if target == app.cluster.node_id {
        return Err(HttpError::new(
            StatusCode::BAD_REQUEST,
            "The home directory is on that node already.",
        ));
    }
    if !cluster::members(app, Some("runtime"), true)
        .iter()
        .any(|id| id == target)
    {
        return Err(HttpError::new(
            StatusCode::BAD_REQUEST,
            "That node runs no sessions or is not answering.",
        ));
    }
    // Claimed before the look at the sessions: a launch either holds the home by then, or is refused.
    let moving = Moving::of(username, home)?;
    if is_mounted(app, &path) {
        return Err(in_use());
    }
    transfer(app, username, home, target, &path).await?;
    drop(moving);
    Ok(answer(
        StatusCode::OK,
        &json!({ "status": "success", "node": target }),
    ))
}

async fn transfer(
    app: &Shared,
    username: &str,
    home: &str,
    target: &str,
    path: &std::path::Path,
) -> Result<(), HttpError> {
    let transfer_failed = |why: &str| {
        HttpError::new(
            StatusCode::BAD_GATEWAY,
            &format!("The transfer failed: {why}"),
        )
    };
    let failed = Arc::new(Mutex::new(None));
    let parent = path
        .parent()
        .map(std::path::Path::to_path_buf)
        .unwrap_or_default();
    let chunks = archive(parent, home.to_owned(), Arc::clone(&failed))
        .map_err(|error| transfer_failed(&error.to_string()))?;
    let stream =
        http_body_util::StreamBody::new(chunks.map(|chunk| chunk.map(hyper::body::Frame::data)));
    let call = peer::Call {
        stream: Some(BodyExt::boxed(stream)),
        ..peer::Call::default()
    };
    let target_path = format!("/peer/homes/{username}/{home}");
    let answered = peer::call(
        app,
        target,
        "PUT",
        &target_path,
        call,
        Duration::from_secs(6 * 3600),
    )
    .await
    .map_err(|why| transfer_failed(&why))?;
    let said = failed
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    if said.is_some() || answered.status != StatusCode::OK {
        let reason = said.unwrap_or_else(|| {
            String::from_utf8_lossy(&answered.body)
                .chars()
                .take(300)
                .collect()
        });
        if answered.status == StatusCode::OK {
            let _ = peer::call(
                app,
                target,
                "DELETE",
                &target_path,
                peer::Call::default(),
                Duration::from_secs(30),
            )
            .await;
        }
        return Err(transfer_failed(&reason));
    }
    let cluster_path = std::path::Path::new(&app.settings.cluster_path);
    crate::homes::record_home(cluster_path, username, home, Some(target))
        .map_err(|error| super::failed(&error))?;
    // Out of the way at once: one that a stop leaves half removed is no home of that name here,
    // which would refuse it a way back, and goes at the next start.
    let moved = home_path(app, username, &format!("{}{home}", crate::homes::LEAVING))?;
    let from = path.to_path_buf();
    if let Err(error) = fsutil::joined(tokio::task::spawn_blocking(move || {
        let _ = fsutil::remove_dir_all(&moved);
        std::fs::rename(&from, &moved)?;
        fsutil::remove_dir_all(&moved)
    }))
    .await
    {
        log::warn!(
            "What is left here of the home directory '{home}' of '{username}', now on node {target}, could not be removed: {error}"
        );
    }
    app.storage_usage.changed(path);
    peer::announce(app).await;
    log::info!("Moved home directory '{home}' of '{username}' to node {target}.");
    Ok(())
}

/// The chunks of a request's body, read on a blocking thread.
struct Received {
    chunks: tokio::sync::mpsc::Receiver<std::io::Result<Bytes>>,
    current: Bytes,
}

impl std::io::Read for Received {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        while self.current.is_empty() {
            match self.chunks.blocking_recv() {
                Some(chunk) => self.current = chunk?,
                None => return Ok(0),
            }
        }
        let length = buffer.len().min(self.current.len());
        buffer[..length].copy_from_slice(&self.current.split_to(length));
        Ok(length)
    }
}

/// Where `path` of an archive is under the directory `into`, whose real path that is: in a directory
/// that is there and inside it, whatever links lead to it.
fn inside(into: &std::path::Path, path: &std::path::Path) -> std::io::Result<PathBuf> {
    use std::path::Component;
    let out = || std::io::Error::other("a path in it leads out of the home.");
    let plain = path
        .components()
        .all(|part| matches!(part, Component::Normal(_) | Component::CurDir));
    let (Some(parent), Some(name), true) = (path.parent(), path.file_name(), plain) else {
        return Err(out());
    };
    let parent = into.join(parent).canonicalize()?;
    parent
        .starts_with(into)
        .then(|| parent.join(name))
        .ok_or_else(out)
}

/// Unpack a tar archive into the directory `into`, whole or not at all: every mode as it was, the
/// directories' set last, since the image's `tar` cannot fill one that is read-only (a Go module
/// cache is full of them) and leaves out the bits of its umask. A device or pipe, which holds no
/// data, is passed over as `tar` passes a socket over.
fn unpack(mut sent: impl std::io::Read, into: &std::path::Path) -> std::io::Result<()> {
    let into = &into.canonicalize()?;
    let mut archive = tar::Archive::new(&mut sent);
    archive.set_preserve_permissions(true);
    let place = |entry: &mut tar::Entry<'_, _>| {
        if entry.unpack_in(into)? {
            Ok(())
        } else {
            Err(std::io::Error::other("a path in it leads out of the home."))
        }
    };
    let mut directories = Vec::new();
    for entry in archive.entries()? {
        let mut entry = entry?;
        match entry.header().entry_type() {
            tar::EntryType::Directory => {
                match std::fs::create_dir(inside(into, &entry.path()?)?) {
                    // Placed below, which refuses what is no directory.
                    Err(error) if error.kind() != std::io::ErrorKind::AlreadyExists => {
                        return Err(error);
                    }
                    _ => directories.push(entry),
                }
            }
            // To a link itself too, which the crate would follow.
            tar::EntryType::Link => {
                let target = entry.link_name()?.unwrap_or_default();
                std::fs::hard_link(inside(into, &target)?, inside(into, &entry.path()?)?)?;
            }
            tar::EntryType::Fifo | tar::EntryType::Char | tar::EntryType::Block => {}
            _ => place(&mut entry)?,
        }
    }
    // The deepest first: one read-only takes nothing more.
    directories.sort_by(|a, b| b.path_bytes().cmp(&a.path_bytes()));
    directories.iter_mut().try_for_each(place)?;
    drop(directories);
    // What follows the archive's end is padding, but the sender may still be cut off, or fail.
    std::io::copy(&mut sent, &mut std::io::sink()).map(drop)
}

/// Unpack the archive of a home directory another node sends, put in place only when all of it
/// arrived.
///
/// # Errors
///
/// 409 where this node has a directory of that name, 500 where the archive does not unpack.
pub(super) async fn receive(
    app: &Shared,
    username: &str,
    home: &str,
    mut chunks: impl Stream<Item = std::io::Result<Bytes>> + Unpin,
) -> Result<(), HttpError> {
    let path = home_path(app, username, home)?;
    let mark = home_path(app, username, &format!("{}{home}", crate::homes::ARRIVED))?;
    if path.exists() {
        // The records name the sender ([`super::peers::take_home`]): a copy marked as arrived is of
        // a move that ended before they were changed. Any other may be all there is of a home.
        if !mark.exists() {
            return Err(HttpError::new(
                StatusCode::CONFLICT,
                "This node already has a home directory of that name.",
            ));
        }
        log::info!(
            "Replacing the copy of the home directory '{home}' of '{username}' that a move cut short left here."
        );
        fsutil::remove_tree(path.clone())
            .await
            .map_err(|error| super::failed(&error))?;
    }
    let staging = home_path(app, username, &format!("{}{home}", crate::homes::ARRIVING))?;
    let emptied = staging.clone();
    fsutil::joined(tokio::task::spawn_blocking(move || {
        let _ = fsutil::remove_dir_all(&emptied);
        let mut builder = std::fs::DirBuilder::new();
        std::os::unix::fs::DirBuilderExt::mode(builder.recursive(true), 0o700);
        builder.create(&emptied)
    }))
    .await
    .map_err(|error| super::failed(&error))?;
    let unpacked = async {
        let not_unpacked = |why: &str| {
            HttpError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                &format!("The archive did not unpack: {why}"),
            )
        };
        let (sender, receiver) = tokio::sync::mpsc::channel(4);
        let into = staging.clone();
        let unpacking = tokio::task::spawn_blocking(move || {
            unpack(
                Received {
                    chunks: receiver,
                    current: Bytes::new(),
                },
                &into,
            )
        });
        while let Some(chunk) = chunks.next().await {
            let cut = chunk.is_err();
            // One that failed takes no more, and says why below.
            if sender.send(chunk).await.is_err() || cut {
                break;
            }
        }
        drop(sender);
        unpacking
            .await
            .map_err(|error| not_unpacked(&error.to_string()))?
            .map_err(|error| not_unpacked(&crate::fetch::describe(&error)))?;
        let done = staging.join(fsutil::basename(home));
        // Never a link in the home's place, which the user's sessions would mount.
        if !std::fs::symlink_metadata(&done).is_ok_and(|found| found.is_dir()) {
            return Err(not_unpacked("it holds no such directory."));
        }
        let placed = path.clone();
        fsutil::joined(tokio::task::spawn_blocking(move || {
            std::fs::write(&mark, "")?;
            std::fs::rename(done, placed)
        }))
        .await
        .map_err(|error| super::failed(&error))?;
        app.storage_usage.changed(&path);
        Ok(())
    }
    .await;
    let _ = fsutil::joined(tokio::task::spawn_blocking(move || {
        fsutil::remove_dir_all(&staging)
    }))
    .await;
    unpacked
}

/// Remove a home directory this node received in a move that then failed.
pub(super) fn discard(app: &Shared, username: &str, home: &str) {
    if let Ok(path) = home_path(app, username, home) {
        let _ = fsutil::remove_dir_all(&path);
        app.storage_usage.changed(&path);
    }
    crate::homes::unmark(
        std::path::Path::new(&app.settings.storage_path),
        username,
        home,
    );
}

/// Whether a request is answered by this node whatever it concerns: one another node sent on, a
/// key-file client's, which reach one node only, or any where the cluster is this node alone.
pub(in crate::api) fn stays_here(app: &Shared, user: &SignedIn) -> bool {
    user.forwarded || user.via == "key" || !app.cluster.is_clustered()
}

/// A request as it came in, to send on to another node.
pub(in crate::api) struct Asked<'a> {
    /// Its method.
    pub method: &'a axum::http::Method,
    /// Its path and query as they came in.
    pub target: &'a str,
    /// Its `Content-Type`.
    pub content_type: Option<&'a str>,
    /// Its body.
    pub body: &'a [u8],
}

/// Send a request about a home directory another node holds to that node, as
/// `routing.home_node` does, its body (a JSON document) written again as Python's `json.dumps`
/// writes it; none where this node answers it.
///
/// # Errors
///
/// 503 where that node does not answer.
pub(in crate::api) async fn home_elsewhere(
    app: &Shared,
    asked: Asked<'_>,
    owner: &str,
    home: &str,
    user: &SignedIn,
) -> Result<Option<Response>, HttpError> {
    let Asked {
        method,
        target,
        content_type,
        body,
    } = asked;
    if stays_here(app, user) {
        return Ok(None);
    }
    let Some(node_id) = app
        .cluster
        .node_of_home(owner, home)
        .filter(|node| *node != app.cluster.node_id)
    else {
        return Ok(None);
    };
    let mut sent = Vec::new();
    if matches!(method.as_str(), "POST" | "PUT" | "PATCH") {
        let document: Value = serde_json::from_slice(if body.is_empty() { b"{}" } else { body })
            .unwrap_or(Value::Null);
        if document.is_object() {
            sent = crate::audit::python_dumps(&document, false).into_bytes();
        }
    }
    super::peers::forward(app, method, target, content_type, sent, &node_id, user)
        .await
        .map(Some)
}

async fn home_node(
    app: &Shared,
    parts: &Parts,
    body: &Bytes,
    owner: &str,
    home: &str,
    user: &SignedIn,
) -> Result<Option<Response>, HttpError> {
    let target = parts
        .extensions
        .get::<RawTarget>()
        .map_or_else(|| parts.uri.to_string(), |raw| raw.0.clone());
    let asked = Asked {
        method: &parts.method,
        target: &target,
        content_type: header_text(&parts.headers, "content-type"),
        body,
    };
    home_elsewhere(app, asked, owner, home, user).await
}

/// The move's body, `{"node": ...}`.
fn target_of(body: &Map<String, Value>) -> Result<String, HttpError> {
    let request = super::parse(
        "MoveHomeRequest",
        &[Field::required("node", Kind::Text)],
        body,
    )?;
    Ok(request["node"].as_str().unwrap_or_default().to_owned())
}

/// A request's body, read whole.
async fn whole(body: axum::body::Body) -> Result<Bytes, HttpError> {
    axum::body::to_bytes(body, usize::MAX).await.map_err(|_| {
        HttpError::new(
            StatusCode::BAD_REQUEST,
            "The request body could not be read.",
        )
    })
}

async fn document(
    app: &Shared,
    parts: Parts,
    body: Bytes,
) -> Result<Map<String, Value>, HttpError> {
    let Document(body) = Document::from_request(
        Request::from_parts(parts, axum::body::Body::from(body)),
        app,
    )
    .await?;
    Ok(body)
}

/// `POST /api/admin/cluster/users/{username}/homedirs/{home_name}/move`: move a user's home
/// directory to another node.
pub(super) async fn move_user_home(
    State(app): State<Shared>,
    Param((username, home)): Param<(String, String)>,
    request: Request,
) -> Result<Response, HttpError> {
    let (mut parts, body) = request.into_parts();
    let Admin(user) = Admin::from_request_parts(&mut parts, &app).await?;
    let body = whole(body).await?;
    if let Some(forwarded) = home_node(&app, &parts, &body, &username, &home, &user).await? {
        return Ok(forwarded);
    }
    let body = document(&app, parts, body).await?;
    let target = target_of(&body)?;
    migrate(&app, &username, &home, &target).await
}

/// `POST /api/cluster/homedirs/{home_name}/move`: move one of the caller's home directories to
/// another node open to them.
pub(super) async fn move_my_home(
    State(app): State<Shared>,
    Param(home): Param<String>,
    request: Request,
) -> Result<Response, HttpError> {
    let (mut parts, body) = request.into_parts();
    let user = SignedIn::from_request_parts(&mut parts, &app).await?;
    let body = whole(body).await?;
    if let Some(forwarded) = home_node(&app, &parts, &body, &user.username, &home, &user).await? {
        return Ok(forwarded);
    }
    let body = document(&app, parts, body).await?;
    if !(user.is_admin || users::truthy(user.effective.get("home_migration"))) {
        return Err(HttpError::new(
            StatusCode::FORBIDDEN,
            "Moving home directories is not allowed for this account.",
        ));
    }
    let target = target_of(&body)?;
    let pool = app.cluster.pool_of(&target);
    if !cluster::may_use_pool(
        &app.cluster,
        &user.username,
        user.is_admin,
        &user.effective,
        &pool,
    ) {
        return Err(HttpError::new(
            StatusCode::FORBIDDEN,
            "That node is not open to this account.",
        ));
    }
    migrate(&app, &user.username, &home, &target).await
}

/// The node that runs a session, as last heard; asked again of every node once when none is.
pub(in crate::api) async fn find_session(app: &Shared, session_id: &str) -> Option<String> {
    let known = |app: &Shared| {
        cluster::members(app, None, false)
            .into_iter()
            .find(|node_id| {
                cluster::status_of(app, node_id)
                    .and_then(|status| status.get("sessions").and_then(Value::as_array).cloned())
                    .is_some_and(|sessions| {
                        sessions.iter().any(|session| {
                            session.get("session_id").and_then(Value::as_str) == Some(session_id)
                        })
                    })
            })
    };
    if let Some(found) = known(app) {
        return Some(found);
    }
    peer::refresh_peers(app, Duration::from_secs(3), false).await;
    known(app)
}

/// The folder of a user's shared files, which every node keeps.
const SHARED_FILES: &str = "_sealskin_shared_files";

/// How long a user's shared files answer from this node's copy before it is synced again.
const SHARED_SYNC: Duration = Duration::from_secs(15);

/// When each user's shared files were last synced for a request about them.
static SHARED_SYNCED: LazyLock<Mutex<std::collections::HashMap<String, std::time::Instant>>> =
    LazyLock::new(Mutex::default);

/// A request about the caller's shared files, which every node keeps: answered here, from a copy
/// brought up to date at most every [`SHARED_SYNC`], and what it changes sent to the store after.
async fn synced_files(app: Shared, request: Request, next: axum::middleware::Next) -> Response {
    use axum::response::IntoResponse as _;
    let (mut parts, body) = request.into_parts();
    let user = match SignedIn::from_request_parts(&mut parts, &app).await {
        Ok(user) => user,
        Err(refused) => return refused.into_response(),
    };
    let request = Request::from_parts(parts, body);
    if user.forwarded || !users::truthy(user.effective.get("persistent_storage")) {
        return next.run(request).await;
    }
    let path = PathBuf::from(&app.settings.storage_path)
        .join(&user.username)
        .join(SHARED_FILES);
    let due = {
        let mut synced = SHARED_SYNCED.lock().unwrap_or_else(PoisonError::into_inner);
        let due = synced
            .get(&user.username)
            .is_none_or(|at| at.elapsed() > SHARED_SYNC);
        if due {
            synced.insert(user.username.clone(), std::time::Instant::now());
        }
        due
    };
    if due {
        crate::filesync::sync(&app, &user.username, &path).await;
    }
    let changes = request.method() != axum::http::Method::GET;
    let answered = next.run(request).await;
    if changes {
        SHARED_SYNCED
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&user.username);
        crate::filesync::push_later(&app, &user.username, &path);
    }
    answered
}

/// What a request is about that may be on another node, as the Python server's `routing`
/// dependencies read it.
enum About {
    /// A session (`session_node`).
    Session(String),
    /// One of the caller's home directories, named in the path or in the body's `home_name`
    /// (`home_node`, `body_home_node`).
    Home(Option<String>),
    /// A home directory to make, of the user the path names or of the caller (`new_home_node`).
    NewHome(Option<String>),
}

fn about(method: &axum::http::Method, path: &str) -> Option<About> {
    let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    Some(match (method.as_str(), parts.as_slice()) {
        ("DELETE", ["api", "sessions", id] | ["api", "admin", "sessions", id])
        | ("GET", ["api", "sessions", id, "screenshot"])
        | ("POST", ["api", "sessions", id, "open_url" | "send_file"]) => {
            About::Session((*id).to_owned())
        }
        (
            _,
            ["api", "files", "download", "chunk", home]
            | [
                "api",
                "files",
                "create_folder" | "delete" | "list" | "upload_to_dir",
                home,
            ],
        ) => About::Home(Some((*home).to_owned())),
        ("POST", ["api", "upload", "to_storage"]) => About::Home(None),
        ("POST", ["api", "homedirs"]) => About::NewHome(None),
        ("POST", ["api", "admin", "users" | "admins", owner, "homedirs"]) => {
            About::NewHome(Some((*owner).to_owned()))
        }
        _ => return None,
    })
}

/// The home directory a request is about: the one its path names, else its body's `home_name`.
fn home_named(named: Option<&str>, document: &Value) -> Option<String> {
    named.map(str::to_owned).or_else(|| {
        document
            .get("home_name")
            .filter(|home| users::truthy(Some(home)))
            .map(crate::yaml::python_str)
    })
}

/// Where a request about a session or home directory is answered: the node that runs the
/// session, holds the home, or placement picks for a new one; none for this node.
async fn node_for(
    app: &Shared,
    about: About,
    document: &Value,
    user: &SignedIn,
) -> Result<Option<String>, HttpError> {
    let elsewhere = |node: Option<String>| node.filter(|node| *node != app.cluster.node_id);
    Ok(match about {
        About::Session(session_id) => elsewhere(find_session(app, &session_id).await),
        About::Home(named) => {
            let home = home_named(named.as_deref(), document);
            elsewhere(home.and_then(|home| app.cluster.node_of_home(&user.username, &home)))
        }
        About::NewHome(owner) => {
            let owner = owner.unwrap_or_else(|| user.username.clone());
            let is_admin = app
                .users
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .get(&owner)
                .map_or(user.is_admin, |found| found.is_admin);
            let chosen = cluster::choose_node(
                app,
                (&owner, is_admin, &user.effective),
                None,
                None,
                None,
                None,
            )
            .map_err(|(status, detail)| {
                HttpError::new(
                    StatusCode::from_u16(status).unwrap_or(StatusCode::SERVICE_UNAVAILABLE),
                    &detail,
                )
            })?;
            elsewhere(Some(chosen))
        }
    })
}

/// A request about a session another node runs, a home directory another node holds, or a home
/// directory placement makes on another node, sent on to that node as the Python server's
/// `routing` sends it, its body written again as `json.dumps` writes it, an upload it carries
/// sent first ([`super::peers::send`]). A key-file client's request, one another node sent on,
/// and any on a lone node are answered here.
pub(in crate::api) async fn send_on(
    axum::extract::State(app): axum::extract::State<Shared>,
    request: Request,
    next: axum::middleware::Next,
) -> Response {
    use axum::response::IntoResponse as _;
    let Some(about) = about(request.method(), request.uri().path()) else {
        return next.run(request).await;
    };
    if matches!(&about, About::Home(Some(name)) if name == SHARED_FILES)
        && crate::filesync::enabled(&app)
    {
        return synced_files(app, request, next).await;
    }
    if let About::Session(session_id) = &about {
        let local = app
            .sessions
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .contains_key(session_id);
        if local {
            return next.run(request).await;
        }
    }
    if !app.cluster.is_clustered() {
        return next.run(request).await;
    }
    let (mut parts, body) = request.into_parts();
    let user = match SignedIn::from_request_parts(&mut parts, &app).await {
        Ok(user) => user,
        Err(refused) => return refused.into_response(),
    };
    // The caller's own home routes refuse an account without persistent storage before they are
    // sent anywhere; the user's shared files are answered here.
    let own_home = matches!(&about, About::Home(_) | About::NewHome(None));
    let shared_files = matches!(&about, About::Home(Some(name)) if name == SHARED_FILES);
    if shared_files {
        return next.run(Request::from_parts(parts, body)).await;
    }
    let body = match whole(body).await {
        Ok(body) => body,
        Err(refused) => return refused.into_response(),
    };
    let document: Value =
        serde_json::from_slice(if body.is_empty() { b"{}" } else { &body }).unwrap_or(Value::Null);
    // Held while the request changes it here, so that nothing is written behind a move's copy.
    let changed = match &about {
        About::Home(named) if parts.method != axum::http::Method::GET => {
            home_named(named.as_deref(), &document)
        }
        _ => None,
    };
    let hold = || {
        changed
            .as_deref()
            .map(|home| InUse::of(&user.username, home))
            .transpose()
    };
    if stays_here(&app, &user)
        || (own_home && !users::truthy(user.effective.get("persistent_storage")))
    {
        let _held = match hold() {
            Ok(held) => held,
            Err(refused) => return refused.into_response(),
        };
        return next
            .run(Request::from_parts(parts, axum::body::Body::from(body)))
            .await;
    }
    let node_id = match node_for(&app, about, &document, &user).await {
        Ok(Some(node_id)) => node_id,
        Ok(None) => {
            let _held = match hold() {
                Ok(held) => held,
                Err(refused) => return refused.into_response(),
            };
            return next
                .run(Request::from_parts(parts, axum::body::Body::from(body)))
                .await;
        }
        Err(refused) => return refused.into_response(),
    };
    let document = if matches!(parts.method.as_str(), "POST" | "PUT" | "PATCH") {
        document
    } else {
        Value::Null
    };
    let target = parts
        .extensions
        .get::<RawTarget>()
        .map_or_else(|| parts.uri.to_string(), |raw| raw.0.clone());
    let kind = header_text(&parts.headers, "content-type").map(str::to_owned);
    super::peers::send(
        &app,
        (&parts.method, &target, kind.as_deref()),
        &document,
        &node_id,
        &user,
    )
    .await
    .unwrap_or_else(|refused| refused.into_response())
}
