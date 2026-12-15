// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Users, administrators, groups, and home directories: the management data, the routes an
//! administrator keeps them with, and a user's own home directories, as the Python server's
//! `routers/admin.py` and `routers/homedirs.py` answer them.
//!
//! A body is taken as the Python server's models take it ([`crate::form`]) and refused 422 where
//! they refuse it; what the user manager refuses ([`Refused::Invalid`]) is passed on as it words
//! it. A request about a home directory a record places on another node is sent on to that node.

use std::path::{Path, PathBuf};

use axum::extract::{Path as Param, Request, State};
use axum::http::{Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value, json};

use super::{Admin, Caller, Document, HttpError, Shared, SignedIn, answer};
use crate::form::{self, Field, Kind};
use crate::users::{self, Directory, Refused, User};
use crate::{audit, homes};

/// A failure no refusal words: the Python server's unhandled exception; a shared record another
/// node changed first 409, and a store that did not answer 503, as its exception handlers answer.
pub(super) fn internal(what: &str) -> HttpError {
    if what == crate::store::CONFLICT {
        return HttpError::new(StatusCode::CONFLICT, what);
    }
    if crate::store::is_unavailable(what) {
        return HttpError::new(StatusCode::SERVICE_UNAVAILABLE, what);
    }
    log::error!("{what}");
    HttpError::new(StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error")
}

/// What the user manager refused, with the status the route gives it, or its failure.
fn refusal(status: StatusCode) -> impl Fn(Refused) -> HttpError {
    move |refused| match refused {
        Refused::Invalid(why) => HttpError::new(status, &why),
        Refused::Failed(error) => internal(&error.to_string()),
    }
}

/// A body as a model takes it, its nested model at `nested` where it has one; 422 otherwise.
fn take(
    model: &str,
    fields: &[Field],
    nested: Option<(&str, &str, Vec<Field>)>,
    body: &Map<String, Value>,
) -> Result<Map<String, Value>, HttpError> {
    let mut errors = Vec::new();
    let mut taken = form::validate(model, fields, body).map_err(|why| errors.push(why));
    if let Some((name, inner, fields)) = nested {
        let value = match body.get(name) {
            Some(Value::Object(object)) => form::validate(inner, &fields, object)
                .map(Value::Object)
                .map_err(|why| format!("{name}: {why}")),
            Some(_) => Err(format!("{name}\n  Input should be a valid dictionary")),
            None => Err(format!("{name}\n  Field required")),
        };
        match (value, &mut taken) {
            (Ok(value), Ok(taken)) => {
                taken.insert(name.to_owned(), value);
            }
            (Err(why), _) => errors.push(why),
            (Ok(_), Err(())) => {}
        }
    }
    match taken {
        Ok(taken) if errors.is_empty() => Ok(taken),
        _ => Err(HttpError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            &format!("Invalid request body: {}", errors.join("\n")),
        )),
    }
}

/// A user's settings in the form every answer gives them, the Python server's `UserSettings`.
pub(super) fn settings_view(
    settings: &Map<String, Value>,
) -> Result<Map<String, Value>, HttpError> {
    form::validate("UserSettings", &users::user_settings_fields(), settings)
        .map_err(|why| internal(&format!("The settings do not fit their form: {why}")))
}

/// A user or administrator as the Python server's `User` model answers one.
fn user_view(user: &User, held: bool, admin: bool) -> Result<Value, HttpError> {
    let settings = user
        .settings
        .as_ref()
        .map(settings_view)
        .transpose()?
        .map_or(Value::Null, Value::Object);
    Ok(json!({
        "username": user.username,
        "public_key": user.public_key,
        "is_admin": user.is_admin,
        "settings": settings,
        "held": held,
        "admin": admin,
    }))
}

/// A group as the Python server's `Group` model answers one.
fn group_view(name: &str, settings: &Value, builtin: bool) -> Result<Value, HttpError> {
    let empty = Map::new();
    let settings = form::validate(
        "GroupSettings",
        &users::group_settings_fields(),
        settings.as_object().unwrap_or(&empty),
    )
    .map_err(|why| internal(&format!("The group {name} does not fit its form: {why}")))?;
    Ok(json!({ "name": name, "settings": settings, "builtin": builtin }))
}

/// [`users::DEFAULT_GROUP`] as the dashboard lists it: the default settings a group can set.
fn default_group() -> Result<Value, HttpError> {
    let mut settings = users::default_user_settings();
    settings.retain(|key, _| !matches!(key.as_str(), "group" | "groups"));
    group_view(users::DEFAULT_GROUP, &Value::Object(settings), true)
}

/// Refuse settings that name a collaboration profile no longer kept.
fn require_collaboration_profile(
    app: &Shared,
    settings: &Map<String, Value>,
) -> Result<(), HttpError> {
    let Some(profile) = settings
        .get("collaboration_profile")
        .and_then(Value::as_str)
        .filter(|profile| !profile.is_empty())
    else {
        return Ok(());
    };
    if app.collaboration_profiles.contains(profile) {
        Ok(())
    } else {
        Err(HttpError::new(
            StatusCode::BAD_REQUEST,
            "The collaboration profile named does not exist.",
        ))
    }
}

fn directory(app: &Shared) -> std::sync::RwLockReadGuard<'_, Directory> {
    app.users
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn directory_mut(app: &Shared) -> std::sync::RwLockWriteGuard<'_, Directory> {
    app.users
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn storage(app: &Shared) -> &Path {
    Path::new(&app.settings.storage_path)
}

fn cluster(app: &Shared) -> &Path {
    Path::new(&app.settings.cluster_path)
}

/// After an administrator's change, its record in the audit log, unless another node sent the
/// request on, and a word to the other nodes to read the shared records now, as the Python
/// server's `routing.announce_changes` does.
pub(super) async fn announce_changes(
    State(app): State<Shared>,
    mut request: Request,
    next: Next,
) -> Response {
    let method = request.method().clone();
    let path = request.uri().path().to_owned();
    let caller = Caller::default();
    request.extensions_mut().insert(caller.clone());
    let response = next.run(request).await;
    let quiet =
        method == Method::GET || path.ends_with("/admin/data") || path.ends_with("/admin/status");
    let username = caller
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take();
    if quiet || !response.status().is_success() {
        return response;
    }
    if let Some(username) = username {
        audit::record(
            &app.settings.node_state_path,
            "admin",
            &username,
            &[("method", json!(method.as_str())), ("path", json!(path))],
        );
    }
    if app.cluster.is_clustered() {
        crate::cluster::peer::announce(&app).await;
    }
    response
}

/// `POST /api/admin/data`: users, groups, and server details for the dashboard.
pub(super) async fn management_data(
    State(app): State<Shared>,
    Admin(_): Admin,
) -> Result<Response, HttpError> {
    let held_users = {
        let directory = directory(&app);
        let admins = directory
            .admins()
            .map(|user| user_view(user, false, false))
            .collect::<Result<Vec<_>, _>>()?;
        let users = directory
            .plain_users()
            .map(|user| {
                user_view(
                    user,
                    directory.held(&user.username, None),
                    directory.administers(&user.username),
                )
            })
            .collect::<Result<Vec<_>, _>>()?;
        let mut groups = vec![default_group()?];
        for (name, settings) in directory.groups() {
            groups.push(group_view(name, settings, false)?);
        }
        (admins, users, groups)
    };
    let (admins, users, groups) = held_users;
    Ok(answer(
        StatusCode::OK,
        &json!({
            "admins": admins,
            "users": users,
            "groups": groups,
            "server_public_key": app.key.public_pem(),
            "api_port": app.settings.api_port,
            "session_port": app.settings.session_port,
            "gpus": crate::kubernetes::gpus::listed(&app).await,
            "proot_catalogs": app.proot.names(),
            "proot_remote": app.settings.proot_apps_remote,
            "browser_policies": app.browser_policies.names(),
            "collaboration_profiles": app.collaboration_profiles.names(),
        }),
    ))
}

fn created(user: &User, private_key: Option<String>) -> Result<Response, HttpError> {
    Ok(answer(
        StatusCode::CREATED,
        &json!({ "user": user_view(user, false, false)?, "private_key": private_key }),
    ))
}

/// `POST /api/admin/users`: a user, with key files off a sign-in-only one.
pub(super) async fn create_user(
    State(app): State<Shared>,
    Admin(_): Admin,
    Document(body): Document,
) -> Result<Response, HttpError> {
    let request = take(
        "CreateUserRequest",
        &[
            Field::required("username", Kind::Text),
            Field::optional("public_key", Kind::Text),
        ],
        Some(("settings", "UserSettings", users::user_settings_fields())),
        &body,
    )?;
    let settings = request["settings"].as_object().cloned().unwrap_or_default();
    require_collaboration_profile(&app, &settings)?;
    let username = request["username"].as_str().unwrap_or_default();
    let public_key = if app.settings.legacy_auth {
        request["public_key"].as_str()
    } else {
        Some("")
    };
    let mut directory = directory_mut(&app);
    let private_key = directory
        .create_user(username, public_key, &settings)
        .map_err(refusal(StatusCode::CONFLICT))?;
    let user = directory
        .get(username)
        .ok_or_else(|| internal("The user made is gone."))?;
    created(&user, private_key)
}

/// `PUT /api/admin/users/{username}`: replace a user's settings.
pub(super) async fn update_user(
    State(app): State<Shared>,
    Admin(_): Admin,
    Param(username): Param<String>,
    Document(body): Document,
) -> Result<Response, HttpError> {
    let request = take(
        "UpdateUserRequest",
        &[],
        Some(("settings", "UserSettings", users::user_settings_fields())),
        &body,
    )?;
    let settings = request["settings"].as_object().cloned().unwrap_or_default();
    require_collaboration_profile(&app, &settings)?;
    let mut directory = directory_mut(&app);
    directory
        .update_user_settings(&username, &settings)
        .map_err(refusal(StatusCode::NOT_FOUND))?;
    let user = directory
        .get(&username)
        .ok_or_else(|| internal("The user changed is gone."))?;
    Ok(answer(StatusCode::OK, &user_view(&user, false, false)?))
}

/// `POST /api/admin/users/{username}/approve`: let a held user in, placed in the groups named.
pub(super) async fn approve_user(
    State(app): State<Shared>,
    Admin(_): Admin,
    Param(username): Param<String>,
    Document(body): Document,
) -> Result<Response, HttpError> {
    let request = take(
        "ApproveUserRequest",
        &[Field::with_default("groups", Kind::Texts, json!([]))],
        None,
        &body,
    )?;
    let groups: Vec<String> = request["groups"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|group| group.as_str().map(str::to_owned))
        .collect();
    let user = directory_mut(&app)
        .approve(&username, &groups)
        .map_err(refusal(StatusCode::NOT_FOUND))?;
    Ok(answer(StatusCode::OK, &user_view(&user, false, false)?))
}

/// What a deleted user leaves that this server cannot remove yet: files synced through the
/// cluster's store.
fn unported_remains(app: &Shared, username: &str) -> Option<HttpError> {
    let synced = Path::new(&app.settings.node_state_path)
        .join("files")
        .join(format!("{username}.yml"))
        .exists();
    synced.then(|| {
        HttpError::new(
            StatusCode::NOT_IMPLEMENTED,
            "This server does not remove a user's synced files yet.",
        )
    })
}

/// `DELETE /api/admin/users/{username}`: a user and everything that is theirs.
pub(super) async fn delete_user(
    State(app): State<Shared>,
    Admin(_): Admin,
    Param(username): Param<String>,
) -> Result<Response, HttpError> {
    if let Some(refused) = unported_remains(&app, &username) {
        return Err(refused);
    }
    directory_mut(&app)
        .delete_user(&username, storage(&app))
        .map_err(refusal(StatusCode::NOT_FOUND))?;
    app.storage_usage.changed(&storage(&app).join(&username));
    crate::cluster::peer::drop_elsewhere(&app, &username).await;
    forget_user(&app, &username);
    app.sign_ins
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .end_sign_ins_of(&username);
    let running: Vec<String> = app
        .sessions
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .filter(|(_, session)| session.get("username").and_then(Value::as_str) == Some(&username))
        .map(|(session_id, _)| session_id.clone())
        .collect();
    for session_id in running {
        super::sessions::stop_session(&app, &session_id).await;
    }
    if users::is_plain_name(&username) {
        let uploads = PathBuf::from(&app.settings.upload_dir).join(&username);
        if let Err(error) = std::fs::remove_dir_all(&uploads)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            log::warn!("Could not remove the uploads of '{username}': {error}");
        }
    }
    super::sessions::forget_owner(&app, &username);
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// What goes with a user or administrator: where their homes are, and their application keys.
fn forget_user(app: &Shared, username: &str) {
    homes::forget_user(cluster(app), username);
    revoke_all(app, username);
}

/// Take back every key of a user, as when the account goes.
pub(super) fn revoke_all(app: &Shared, username: &str) {
    let revoked = app
        .keys
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .revoke_all(username);
    match revoked {
        Ok(0) => {}
        Ok(count) => audit::record(
            &app.settings.node_state_path,
            "app_key_revoked",
            username,
            &[("count", json!(count))],
        ),
        Err(error) => log::error!("Could not revoke the keys of '{username}': {error}"),
    }
}

/// `POST /api/admin/admins`: a key-file administrator; none while key files are off.
pub(super) async fn create_admin(
    State(app): State<Shared>,
    Admin(_): Admin,
    Document(body): Document,
) -> Result<Response, HttpError> {
    if !app.settings.legacy_auth {
        return Err(HttpError::new(
            StatusCode::BAD_REQUEST,
            "Key-file clients are off: administrators come from the identity provider's group or a group's Administrator switch.",
        ));
    }
    let request = take(
        "CreateAdminRequest",
        &[
            Field::required("username", Kind::Text),
            Field::optional("public_key", Kind::Text),
        ],
        None,
        &body,
    )?;
    let username = request["username"].as_str().unwrap_or_default();
    let mut directory = directory_mut(&app);
    let private_key = directory
        .create_admin(username, request["public_key"].as_str())
        .map_err(refusal(StatusCode::CONFLICT))?;
    let user = directory
        .get(username)
        .ok_or_else(|| internal("The administrator made is gone."))?;
    created(&user, private_key)
}

/// `DELETE /api/admin/admins/{username}`: an administrator; the built-in one is refused 403.
pub(super) async fn delete_admin(
    State(app): State<Shared>,
    Admin(_): Admin,
    Param(username): Param<String>,
) -> Result<Response, HttpError> {
    directory_mut(&app)
        .delete_admin(&username, storage(&app))
        .map_err(|refused| match refused {
            Refused::Invalid(why) if why.to_lowercase().contains("cannot be deleted") => {
                HttpError::new(StatusCode::FORBIDDEN, &why)
            }
            other => refusal(StatusCode::NOT_FOUND)(other),
        })?;
    app.storage_usage.changed(&storage(&app).join(&username));
    crate::cluster::peer::drop_elsewhere(&app, &username).await;
    forget_user(&app, &username);
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// The fields of the Python server's `GroupSettings` as a request carries them.
fn group_request(
    model: &str,
    name: bool,
    body: &Map<String, Value>,
) -> Result<Map<String, Value>, HttpError> {
    let fields: &[Field] = if name {
        &[Field::required("name", Kind::Text).matching("^[a-zA-Z0-9_-]+$")]
    } else {
        &[]
    };
    take(
        model,
        fields,
        Some(("settings", "GroupSettings", users::group_settings_fields())),
        body,
    )
}

fn group_answer(app: &Shared, status: StatusCode, name: &str) -> Result<Response, HttpError> {
    let settings = directory(app).groups().get(name).cloned();
    let view = match settings {
        Some(settings) => group_view(name, &settings, false)?,
        None => Value::Null,
    };
    Ok(answer(status, &view))
}

/// `POST /api/admin/groups`: a group.
pub(super) async fn create_group(
    State(app): State<Shared>,
    Admin(_): Admin,
    Document(body): Document,
) -> Result<Response, HttpError> {
    let request = group_request("CreateGroupRequest", true, &body)?;
    let name = request["name"].as_str().unwrap_or_default();
    if directory(&app).groups().contains_key(name) {
        return Err(HttpError::new(
            StatusCode::CONFLICT,
            &format!("Group '{name}' already exists."),
        ));
    }
    let settings = request["settings"].as_object().cloned().unwrap_or_default();
    require_collaboration_profile(&app, &settings)?;
    directory_mut(&app)
        .write_group(name, &settings)
        .map_err(refusal(StatusCode::CONFLICT))?;
    group_answer(&app, StatusCode::CREATED, name)
}

/// `PUT /api/admin/groups/{group_name}`: replace a group's settings; `default` has none.
pub(super) async fn update_group(
    State(app): State<Shared>,
    Admin(_): Admin,
    Param(name): Param<String>,
    Document(body): Document,
) -> Result<Response, HttpError> {
    let request = group_request("UpdateGroupRequest", false, &body)?;
    if name == users::DEFAULT_GROUP {
        return Err(HttpError::new(
            StatusCode::CONFLICT,
            &format!("'{name}' is built in."),
        ));
    }
    if !directory(&app).groups().contains_key(&name) {
        return Err(HttpError::new(
            StatusCode::NOT_FOUND,
            &format!("Group '{name}' not found."),
        ));
    }
    let settings = request["settings"].as_object().cloned().unwrap_or_default();
    require_collaboration_profile(&app, &settings)?;
    directory_mut(&app)
        .write_group(&name, &settings)
        .map_err(refusal(StatusCode::CONFLICT))?;
    group_answer(&app, StatusCode::OK, &name)
}

/// `DELETE /api/admin/groups/{group_name}`: a group; `default` cannot be.
pub(super) async fn delete_group(
    State(app): State<Shared>,
    Admin(_): Admin,
    Param(name): Param<String>,
) -> Result<Response, HttpError> {
    if name == users::DEFAULT_GROUP {
        return Err(HttpError::new(
            StatusCode::CONFLICT,
            &format!("'{name}' is built in."),
        ));
    }
    directory_mut(&app)
        .delete_group(&name)
        .map_err(refusal(StatusCode::NOT_FOUND))?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// A request's method and its path and query as they came in, which a request sent on to
/// another node keeps.
pub(super) struct Asked(Method, String);

impl axum::extract::FromRequestParts<Shared> for Asked {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        _: &Shared,
    ) -> Result<Self, Self::Rejection> {
        let target = parts
            .extensions
            .get::<super::RawTarget>()
            .map_or_else(|| parts.uri.to_string(), |raw| raw.0.clone());
        Ok(Self(parts.method.clone(), target))
    }
}

/// Whose home directories an administrator's route is about: a user with persistent storage,
/// or an administrator.
#[derive(Clone, Copy)]
enum Owner {
    User,
    Admin,
}

fn require_owner(app: &Shared, owner: Owner, username: &str) -> Result<(), HttpError> {
    let directory = directory(app);
    let user = directory.get(username);
    match owner {
        Owner::User if user.is_none() => Err(HttpError::new(
            StatusCode::NOT_FOUND,
            &format!("User '{username}' not found."),
        )),
        Owner::User
            if !users::truthy(
                directory
                    .effective_settings(username, None)
                    .get("persistent_storage"),
            ) =>
        {
            Err(HttpError::new(
                StatusCode::FORBIDDEN,
                "Persistent storage is disabled for this user.",
            ))
        }
        Owner::Admin if !user.is_some_and(|user| user.is_admin) => Err(HttpError::new(
            StatusCode::NOT_FOUND,
            &format!("Admin '{username}' not found."),
        )),
        _ => Ok(()),
    }
}

fn list_homes(app: &Shared, username: &str) -> Response {
    answer(
        StatusCode::OK,
        &json!({ "home_dirs": homes::homes_of(storage(app), cluster(app), username) }),
    )
}

/// Make a home directory and record it on this node.
fn make_home(app: &Shared, username: &str, body: &Map<String, Value>) -> Result<String, HttpError> {
    let request = take(
        "HomeDirectoryCreate",
        &[Field::required("home_name", Kind::Text).matching("^[a-zA-Z0-9_-]+$")],
        None,
        body,
    )?;
    let home = request["home_name"].as_str().unwrap_or_default().to_owned();
    if homes::node_of_home(cluster(app), username, &home).is_some() {
        return Err(HttpError::new(
            StatusCode::CONFLICT,
            &format!("Home directory '{home}' already exists for user '{username}'."),
        ));
    }
    users::create_home_dir(storage(app), username, &home).map_err(refusal(StatusCode::CONFLICT))?;
    homes::record_home(cluster(app), username, &home, Some(&app.node_id))
        .map_err(|error| internal(&error.to_string()))?;
    Ok(home)
}

/// The answer of the node that holds a home directory to a request about it, as
/// `routing.home_node` sends it on before the route's own checks; none where this node answers.
async fn home_elsewhere(
    app: &Shared,
    asked: &Asked,
    user: &SignedIn,
    username: &str,
    home: &str,
) -> Result<Option<Response>, HttpError> {
    let sent = super::cluster::Sent {
        method: &asked.0,
        target: &asked.1,
        content_type: None,
        body: &[],
    };
    super::cluster::home_elsewhere(app, sent, username, home, user).await
}

/// Delete a home directory this node holds.
fn remove_home(app: &Shared, username: &str, home: &str) -> Result<Response, HttpError> {
    users::delete_home_dir(storage(app), username, home).map_err(refusal(StatusCode::NOT_FOUND))?;
    app.storage_usage
        .changed(&storage(app).join(username).join(home));
    homes::record_home(cluster(app), username, home, None)
        .map_err(|error| internal(&error.to_string()))?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// `GET /api/admin/users/{username}/homedirs`.
pub(super) async fn user_homes(
    State(app): State<Shared>,
    Admin(_): Admin,
    Param(username): Param<String>,
) -> Result<Response, HttpError> {
    require_owner(&app, Owner::User, &username)?;
    Ok(list_homes(&app, &username))
}

/// `GET /api/admin/admins/{username}/homedirs`.
pub(super) async fn admin_homes(
    State(app): State<Shared>,
    Admin(_): Admin,
    Param(username): Param<String>,
) -> Result<Response, HttpError> {
    require_owner(&app, Owner::Admin, &username)?;
    Ok(list_homes(&app, &username))
}

/// `POST /api/admin/users/{username}/homedirs`.
pub(super) async fn create_user_home(
    State(app): State<Shared>,
    Admin(_): Admin,
    Param(username): Param<String>,
    Document(body): Document,
) -> Result<Response, HttpError> {
    require_owner(&app, Owner::User, &username)?;
    make_home(&app, &username, &body)?;
    Ok(answer(StatusCode::CREATED, &json!({ "status": "success" })))
}

/// `POST /api/admin/admins/{username}/homedirs`.
pub(super) async fn create_admin_home(
    State(app): State<Shared>,
    Admin(_): Admin,
    Param(username): Param<String>,
    Document(body): Document,
) -> Result<Response, HttpError> {
    require_owner(&app, Owner::Admin, &username)?;
    make_home(&app, &username, &body)?;
    Ok(answer(StatusCode::CREATED, &json!({ "status": "success" })))
}

/// `DELETE /api/admin/users/{username}/homedirs/{home_name}`.
pub(super) async fn delete_user_home(
    State(app): State<Shared>,
    asked: Asked,
    Admin(admin): Admin,
    Param((username, home)): Param<(String, String)>,
) -> Result<Response, HttpError> {
    if let Some(forwarded) = home_elsewhere(&app, &asked, &admin, &username, &home).await? {
        return Ok(forwarded);
    }
    require_owner(&app, Owner::User, &username)?;
    remove_home(&app, &username, &home)
}

/// `DELETE /api/admin/admins/{username}/homedirs/{home_name}`.
pub(super) async fn delete_admin_home(
    State(app): State<Shared>,
    asked: Asked,
    Admin(admin): Admin,
    Param((username, home)): Param<(String, String)>,
) -> Result<Response, HttpError> {
    if let Some(forwarded) = home_elsewhere(&app, &asked, &admin, &username, &home).await? {
        return Ok(forwarded);
    }
    require_owner(&app, Owner::Admin, &username)?;
    remove_home(&app, &username, &home)
}

/// A user with persistent storage, as `security.verify_persistent_storage_enabled` requires.
pub(super) struct WithStorage(pub(super) SignedIn);

impl axum::extract::FromRequestParts<Shared> for WithStorage {
    type Rejection = HttpError;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        app: &Shared,
    ) -> Result<Self, Self::Rejection> {
        let user = SignedIn::from_request_parts(parts, app).await?;
        if !users::truthy(user.effective.get("persistent_storage")) {
            return Err(HttpError::new(
                StatusCode::FORBIDDEN,
                "Persistent storage is disabled for this account.",
            ));
        }
        Ok(Self(user))
    }
}

/// `GET /api/homedirs`: the caller's home directories.
pub(super) async fn my_homes(
    State(app): State<Shared>,
    WithStorage(user): WithStorage,
) -> Response {
    list_homes(&app, &user.username)
}

/// `POST /api/homedirs`: a home directory for the caller.
pub(super) async fn create_my_home(
    State(app): State<Shared>,
    WithStorage(user): WithStorage,
    Document(body): Document,
) -> Result<Response, HttpError> {
    let home = make_home(&app, &user.username, &body)?;
    Ok(answer(
        StatusCode::CREATED,
        &json!({ "status": "success", "home_name": home }),
    ))
}

/// `DELETE /api/homedirs/{home_name}`: one of the caller's home directories.
pub(super) async fn delete_my_home(
    State(app): State<Shared>,
    asked: Asked,
    WithStorage(user): WithStorage,
    Param(home): Param<String>,
) -> Result<Response, HttpError> {
    if let Some(forwarded) = home_elsewhere(&app, &asked, &user, &user.username, &home).await? {
        return Ok(forwarded);
    }
    remove_home(&app, &user.username, &home)
}
