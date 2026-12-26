// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The app stores, the installed applications, meta-apps, and the application templates, as the
//! Python server's `routers/admin.py` answers under `/api/admin/apps`.
//!
//! The image operations go through the backend: the container engine, which fails as the Python
//! server's does where none answers, or Kubernetes.

use std::collections::HashMap;

use axum::extract::{FromRequestParts, Path, Query, State};
use axum::http::StatusCode;
use axum::http::request::Parts;
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value, json};

use super::{Admin, Document, HttpError, Shared, SignedIn, answer};
use crate::catalog::{self, Catalog, StoreError};
use crate::config_store::{self, Refused, TEMPLATE_LIMITS};
use crate::form;
use crate::users::truthy;

fn refused(refused: Refused) -> HttpError {
    let status = StatusCode::from_u16(refused.0).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    HttpError::new(status, &refused.1)
}

/// An administrator, or a user allowed to edit app templates.
pub(super) struct TemplateEditor(SignedIn);

impl FromRequestParts<Shared> for TemplateEditor {
    type Rejection = HttpError;

    async fn from_request_parts(parts: &mut Parts, app: &Shared) -> Result<Self, Self::Rejection> {
        let user = SignedIn::from_request_parts(parts, app).await?;
        if user.is_admin || truthy(user.effective.get("edit_templates")) {
            return Ok(Self(user));
        }
        Err(HttpError::new(
            StatusCode::FORBIDDEN,
            "Editing app templates is not allowed for this account.",
        ))
    }
}

/// `GET /api/admin/apps/templates`: the templates, by name.
pub(super) async fn list_templates(State(app): State<Shared>, _editor: TemplateEditor) -> Response {
    let templates = app
        .templates
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    answer(StatusCode::OK, &templates.listed())
}

/// `POST /api/admin/apps/templates`: a template made or replaced; an editor who is not an
/// administrator keeps what only an administrator sets.
pub(super) async fn save_template(
    State(app): State<Shared>,
    TemplateEditor(user): TemplateEditor,
    Document(body): Document,
) -> Result<Response, HttpError> {
    let template = form::validate("AppTemplate", &config_store::template_fields(), &body)
        .map_err(|why| HttpError::new(StatusCode::UNPROCESSABLE_ENTITY, &why))?;
    let given: Vec<String> = TEMPLATE_LIMITS
        .iter()
        .filter(|limit| body.contains_key(**limit))
        .map(|limit| (*limit).to_owned())
        .collect();
    let mut templates = app
        .templates
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let template = config_store::checked_template(&templates, template, &given, user.is_admin)
        .map_err(refused)?;
    templates.save(&template).map_err(refused)?;
    Ok(answer(StatusCode::CREATED, &Value::Object(template)))
}

/// `DELETE /api/admin/apps/templates/{template_name}`: a user template removed; one with what only
/// an administrator sets, by an administrator alone.
pub(super) async fn delete_template(
    State(app): State<Shared>,
    Path(name): Path<String>,
    TemplateEditor(user): TemplateEditor,
) -> Result<Response, HttpError> {
    if !config_store::is_safe_name(&name) {
        return Err(HttpError::new(
            StatusCode::BAD_REQUEST,
            "Invalid template name.",
        ));
    }
    let mut templates = app
        .templates
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if !user.is_admin && config_store::administrators_only(&templates.get(&name)) {
        return Err(HttpError::new(
            StatusCode::FORBIDDEN,
            "Only an administrator can delete a template with settings only an administrator sets.",
        ));
    }
    templates.delete(&name).map_err(refused)?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// What Starlette answers for an exception no handler takes: a plain 500.
pub(super) fn unhandled(what: &str) -> Response {
    log::error!("{what}");
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        [(
            axum::http::header::CONTENT_TYPE,
            axum::http::HeaderValue::from_static("text/plain; charset=utf-8"),
        )],
        "Internal Server Error",
    )
        .into_response()
}

fn validation(why: String) -> HttpError {
    HttpError::new(StatusCode::UNPROCESSABLE_ENTITY, &why)
}

fn safe_store_name(name: &str) -> Result<(), HttpError> {
    if config_store::is_safe_name(name) {
        Ok(())
    } else {
        Err(HttpError::new(
            StatusCode::BAD_REQUEST,
            "Invalid app store name.",
        ))
    }
}

fn store_not_found() -> HttpError {
    HttpError::new(StatusCode::NOT_FOUND, "App store not found.")
}

/// `GET /api/admin/apps/stores`: the stores, in the order they were added.
pub(super) async fn list_stores(State(app): State<Shared>, _admin: Admin) -> Response {
    answer(StatusCode::OK, &app.catalog.read().await.stores())
}

/// `POST /api/admin/apps/stores`: a store added, unchecked.
pub(super) async fn add_store(
    State(app): State<Shared>,
    _admin: Admin,
    Document(body): Document,
) -> Result<Response, HttpError> {
    let store = form::validate("AppStore", &catalog::store_fields(), &body).map_err(validation)?;
    let name = store["name"].as_str().unwrap_or_default().to_owned();
    safe_store_name(&name)?;
    let mut catalog = app.catalog.write().await;
    if catalog.store(&name).is_some() {
        return Err(HttpError::new(
            StatusCode::CONFLICT,
            &format!("App store with name '{name}' already exists."),
        ));
    }
    catalog
        .add_store(store.clone())
        .map_err(|why| super::accounts::internal(&why))?;
    Ok(answer(StatusCode::CREATED, &Value::Object(store)))
}

/// `PUT /api/admin/apps/stores/{store_name}`: a store pointed at another address, its catalog
/// fetched from there first; one whose new address fails keeps the old.
pub(super) async fn update_store(
    State(app): State<Shared>,
    Path(name): Path<String>,
    _admin: Admin,
    Document(body): Document,
) -> Result<Response, HttpError> {
    safe_store_name(&name)?;
    let store = app
        .catalog
        .read()
        .await
        .store(&name)
        .ok_or_else(store_not_found)?;
    let mut given = Map::new();
    given.insert("name".into(), json!(name));
    given.insert(
        "url".into(),
        body.get("url").cloned().unwrap_or(Value::Null),
    );
    let url =
        form::validate("AppStore", &catalog::store_fields(), &given).map_err(validation)?["url"]
            .as_str()
            .unwrap_or_default()
            .trim()
            .to_owned();
    if url.is_empty() {
        return Err(HttpError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "The store needs an address.",
        ));
    }
    if Some(url.as_str()) != store.get("url").and_then(Value::as_str) {
        Catalog::repoint_store(&app.catalog, &name, &url)
            .await
            .map_err(|error| match error {
                StoreError::Request(why) | StoreError::Status(why) => HttpError::new(
                    StatusCode::BAD_REQUEST,
                    &format!("Failed to fetch app store from URL '{url}': {why}"),
                ),
                StoreError::Document(why) => HttpError::new(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    &format!("Not an app store document: {why}"),
                ),
            })?;
        app.catalog
            .read()
            .await
            .persist_stores()
            .map_err(|why| super::accounts::internal(&why))?;
    }
    let store = app.catalog.read().await.store(&name).unwrap_or(store);
    Ok(answer(StatusCode::OK, &Value::Object(store)))
}

/// `DELETE /api/admin/apps/stores/{store_name}`: a store removed, unless an installed app comes
/// from it.
pub(super) async fn delete_store(
    State(app): State<Shared>,
    Path(name): Path<String>,
    _admin: Admin,
) -> Result<Response, HttpError> {
    safe_store_name(&name)?;
    let mut catalog = app.catalog.write().await;
    if catalog.store(&name).is_none() {
        return Err(store_not_found());
    }
    let installed = catalog.installed_from(&name);
    if installed > 0 {
        return Err(HttpError::new(
            StatusCode::CONFLICT,
            &format!(
                "{installed} installed app(s) come from this store; remove them, or point the store elsewhere, first."
            ),
        ));
    }
    catalog
        .remove_store(&name)
        .map_err(|why| super::accounts::internal(&why))?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// A query FastAPI refuses: 422 with its list.
pub(super) fn query_refusal(kind: &'static str, name: &str, message: &str) -> HttpError {
    query_list(crate::form::query_detail(kind, name, message, None, None))
}

/// Two query parameters read together: FastAPI lists every one it refuses, in this order.
pub(super) fn both<A, B>(
    first: Result<A, HttpError>,
    second: Result<B, HttpError>,
) -> Result<(A, B), HttpError> {
    match (first, second) {
        (Ok(first), Ok(second)) => Ok((first, second)),
        (Err(mut first), Err(second)) => {
            if let (Value::Array(items), Value::Array(more)) = (&mut first.detail, second.detail) {
                items.extend(more);
            }
            Err(first)
        }
        (Err(refused), Ok(_)) | (Ok(_), Err(refused)) => Err(refused),
    }
}

/// 422 with the list FastAPI answers a query it refuses with.
pub(super) const fn query_list(detail: Value) -> HttpError {
    HttpError {
        status: StatusCode::UNPROCESSABLE_ENTITY,
        detail,
    }
}

/// A `bool` query parameter as FastAPI reads it, false where it is absent; 422 otherwise.
pub(super) fn query_flag(query: &HashMap<String, String>, name: &str) -> Result<bool, HttpError> {
    crate::form::query_bool(name, query.get(name).map(String::as_str))
        .map(Option::unwrap_or_default)
        .map_err(query_list)
}

/// An `int` query parameter as FastAPI reads it, `default` where it is absent; 422 otherwise.
pub(super) fn query_number(
    given: Option<&str>,
    name: &str,
    default: i64,
) -> Result<i64, HttpError> {
    crate::form::query_int(name, given)
        .map(|number| number.unwrap_or(default))
        .map_err(query_list)
}

/// `GET /api/admin/apps/available`: the apps a configured store publishes, from its cache unless
/// `refresh`; `url`, which older clients send, must be the store's own.
pub(super) async fn available_apps(
    State(app): State<Shared>,
    _admin: Admin,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Response, HttpError> {
    let name = query
        .get("store_name")
        .cloned()
        .ok_or_else(|| query_refusal("missing", "store_name", "Field required"))?;
    let refresh = query_flag(&query, "refresh")?;
    safe_store_name(&name)?;
    let store = app
        .catalog
        .read()
        .await
        .store(&name)
        .ok_or_else(store_not_found)?;
    let url = store
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    if query.get("url").is_some_and(|given| *given != url) {
        return Err(HttpError::new(
            StatusCode::BAD_REQUEST,
            "URL does not match the configured app store.",
        ));
    }
    let apps = match Catalog::fetch_store_apps(&app.catalog, &store, refresh).await {
        Ok(apps) => apps,
        Err(StoreError::Request(why)) => {
            return Err(HttpError::new(
                StatusCode::BAD_REQUEST,
                &format!("Failed to fetch app store from URL '{url}': {why}"),
            ));
        }
        Err(StoreError::Status(why)) => return Ok(unhandled(&why)),
        Err(StoreError::Document(why)) => {
            return Err(HttpError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                &format!("Failed to parse app store YAML: {why}"),
            ));
        }
    };
    let mut shown = Vec::new();
    for entry in apps {
        match form::validate("AvailableApp", &catalog::available_fields(), &entry) {
            Ok(entry) => shown.push(Value::Object(entry)),
            Err(why) => return Ok(unhandled(&why)),
        }
    }
    Ok(answer(StatusCode::OK, &shown))
}

/// The browser policy an application is to name, `None` for none; 400 for one that does not
/// exist.
fn known_browser_policy(app: &Shared, policy: Option<&Value>) -> Result<Value, HttpError> {
    let Some(policy) = policy.filter(|policy| truthy(Some(policy))) else {
        return Ok(Value::Null);
    };
    let id = config_store::python_str(policy);
    if !app.browser_policies.contains(&id) {
        return Err(HttpError::new(
            StatusCode::BAD_REQUEST,
            "The browser policy named for this application does not exist.",
        ));
    }
    Ok(json!(id))
}

/// The ids of the applications a Bakery recipe builds on.
fn bake_recipes(app: &Shared) -> Vec<String> {
    app.bakery.ids()
}

/// The names of the applications that keep one from being deleted: the baked applications built
/// on it, and the meta-apps that run a baked application's image.
fn held_by(catalog: &Catalog, recipes: &[String], app_id: &str) -> Vec<String> {
    let baked = recipes.iter().any(|recipe| recipe == app_id);
    let mut names: Vec<String> = catalog
        .apps()
        .filter(|other| {
            other.get("base_app_id").and_then(Value::as_str) == Some(app_id)
                && (baked
                    || recipes
                        .iter()
                        .any(|recipe| Some(recipe.as_str()) == other["id"].as_str()))
        })
        .map(|other| other["name"].as_str().unwrap_or_default().to_owned())
        .collect();
    names.sort();
    names
}

fn save_logo(app: &Shared, app_id: &str, logo: &str) -> Result<String, HttpError> {
    crate::app_icons::save(
        std::path::Path::new(&app.settings.app_icons_path),
        app_id,
        logo,
    )
    .map_err(|why| HttpError::new(StatusCode::BAD_REQUEST, &why))
}

fn not_installed() -> HttpError {
    HttpError::new(StatusCode::NOT_FOUND, "Installed app not found.")
}

fn unresolved() -> HttpError {
    HttpError::new(
        StatusCode::UNPROCESSABLE_ENTITY,
        "Application could not be resolved against its store.",
    )
}

/// The pull an installed application's image gets in the background.
fn pull_in_background(app: &Shared, image: &str) {
    let (app, image) = (app.clone(), image.to_owned());
    tokio::spawn(async move { pull_and_cache(&app, &image).await });
}

/// Pull an image, its record refreshed after, its web client exported, and the recipes built on it
/// baked (`docker_utils.pull_and_cache_image`); none while a pull of it runs, nor on a node that
/// runs no sessions.
pub(crate) async fn pull_and_cache(app: &Shared, image: &str) {
    if !crate::cluster::runs_sessions(&app.settings) {
        return;
    }
    let newly = app
        .running
        .pulling
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(image.to_owned());
    if !newly {
        crate::log_as!(
            "app.docker_utils",
            info,
            "Pull for image '{image}' is already in progress."
        );
        return;
    }
    crate::log_as!(
        "app.docker_utils",
        info,
        "Starting background pull for image '{image}'..."
    );
    match pull_and_record(app, image).await {
        Ok(_) => {
            if let Some(entry) = app
                .running
                .images
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get_mut(image)
            {
                entry.insert("last_checked_at".into(), json!(crate::running::now()));
            }
            crate::log_as!(
                "app.docker_utils",
                info,
                "Background pull for '{image}' completed successfully."
            );
            crate::webclient::export_quietly(app, image).await;
            crate::bakery::builds::base_pulled(app, image).await;
        }
        Err(error) => crate::log_as!(
            "app.docker_utils",
            error,
            "Background pull for image '{image}' failed: {error}"
        ),
    }
    app.running
        .pulling
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove(image);
}

/// Fetch the stores' catalogs and autostart scripts again, and resolve what is installed by them.
pub(super) async fn refresh_stores(app: &Shared) {
    catalog::refresh_store_caches(&app.catalog).await;
    catalog::refresh_autostart_caches(&app.catalog).await;
    app.catalog.write().await.resolve_all();
}

/// Every `auto_update_interval_seconds` where `auto_update_apps` is on, as the Python server's
/// `background_update_job`: idle crypto sessions dropped, the stores and autostart scripts fetched
/// again, the images of applications that ask for it pulled, dangling images and unused web
/// clients removed, and the PRoot Apps catalogs that ask for it synced.
pub(super) fn start_update_job(app: &Shared) {
    if !app.settings.auto_update_apps {
        return;
    }
    let app = app.clone();
    tokio::spawn(async move {
        let seconds = u64::try_from(app.settings.auto_update_interval_seconds).unwrap_or(3600);
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(seconds.max(1))).await;
            let ttl = u64::try_from(app.settings.crypto_session_ttl_seconds).unwrap_or(0);
            app.crypto.prune(std::time::Duration::from_secs(ttl));
            refresh_stores(&app).await;
            crate::log_as!(
                "app.api",
                info,
                "Starting scheduled app image update check..."
            );
            let mut images: Vec<String> = app
                .catalog
                .read()
                .await
                .apps()
                .filter(|installed| truthy(installed.get("auto_update")))
                .filter_map(|installed| {
                    installed["provider_config"]["image"]
                        .as_str()
                        .map(str::to_owned)
                })
                .collect();
            images.sort();
            images.dedup();
            for image in images {
                pull_and_cache(&app, &image).await;
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            }
            if crate::cluster::runs_sessions(&app.settings) {
                crate::log_as!("app.api", info, "Cleaning up dangling images...");
                crate::backend::prune_images(&app).await;
                crate::webclient::prune_unused(&app).await;
            }
            crate::prootapps::sync::auto_update(&app).await;
        }
    });
}

/// Pull an image through its mirror and record what its local copy is now.
async fn pull_and_record(app: &Shared, image: &str) -> Result<Option<Value>, String> {
    crate::backend::pull(app, image).await?;
    let info = crate::backend::local_image_info(app, image).await?;
    app.running.record_image(image, info.as_ref());
    Ok(info)
}

/// `GET /api/admin/apps/installed`: the installed applications by name, with their image status.
pub(super) async fn list_installed(
    State(app): State<Shared>,
    _admin: Admin,
) -> Result<Response, HttpError> {
    let recipes = bake_recipes(&app);
    let catalog = app.catalog.read().await;
    let images = app
        .running
        .images
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let pulling = app
        .running
        .pulling
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let mut listed: Vec<Map<String, Value>> = catalog
        .apps()
        .map(|installed| {
            let mut shown = installed.clone();
            let id = installed["id"].as_str().unwrap_or_default();
            let image = installed["provider_config"]["image"]
                .as_str()
                .unwrap_or_default();
            let metadata = images.get(image);
            let field = |name: &str| {
                metadata
                    .and_then(|metadata| metadata.get(name))
                    .cloned()
                    .unwrap_or(Value::Null)
            };
            shown.insert("image_sha".into(), field("sha"));
            shown.insert("last_checked_at".into(), field("last_checked_at"));
            shown.insert(
                "baked".into(),
                json!(recipes.iter().any(|recipe| recipe == id)),
            );
            shown.insert("held_by".into(), json!(held_by(&catalog, &recipes, id)));
            shown.insert(
                "pull_status".into(),
                if pulling.contains(image) {
                    json!("pulling")
                } else {
                    Value::Null
                },
            );
            shown
        })
        .collect();
    listed.sort_by_key(|shown| shown["name"].as_str().unwrap_or_default().to_lowercase());
    Ok(answer(StatusCode::OK, &listed))
}

fn blank_scripts(config: &mut Map<String, Value>) {
    for key in [
        "custom_autostart_script_b64",
        "custom_autostart_wayland_script_b64",
    ] {
        if config.get(key) == Some(&json!("")) {
            config.insert(key.into(), Value::Null);
        }
    }
}

/// `POST /api/admin/apps/installed`: an application installed from a store entry.
pub(super) async fn install_app(
    State(app): State<Shared>,
    _admin: Admin,
    Document(body): Document,
) -> Result<Response, HttpError> {
    let mut installed = catalog::installed(body).map_err(validation)?;
    let id = installed["id"].as_str().unwrap_or_default().to_owned();
    let mut catalog = app.catalog.write().await;
    if catalog.record(&id).is_some() {
        return Err(HttpError::new(
            StatusCode::CONFLICT,
            "App with this ID already exists.",
        ));
    }
    let policy = known_browser_policy(&app, installed.get("browser_policy"))?;
    installed.insert("browser_policy".into(), policy);
    let logo = save_logo(&app, &id, installed["logo"].as_str().unwrap_or_default())?;
    installed.insert("logo".into(), json!(logo));
    let record = catalog
        .record_from_app(&installed)
        .map_err(|why| super::accounts::internal(&why))?;
    let resolved = catalog.set_record(record);
    catalog
        .save_installed()
        .map_err(|why| super::accounts::internal(&why))?;
    let resolved = resolved.ok_or_else(unresolved)?;
    pull_in_background(
        &app,
        resolved["provider_config"]["image"]
            .as_str()
            .unwrap_or_default(),
    );
    Ok(answer(StatusCode::CREATED, &Value::Object(resolved)))
}

/// `PUT /api/admin/apps/installed/{app_id}`: an installed application replaced by a whole
/// definition.
pub(super) async fn replace_app(
    State(app): State<Shared>,
    Path(app_id): Path<String>,
    _admin: Admin,
    Document(body): Document,
) -> Result<Response, HttpError> {
    let mut installed = catalog::installed(body).map_err(validation)?;
    let mut catalog = app.catalog.write().await;
    if catalog.record(&app_id).is_none() {
        return Err(not_installed());
    }
    if installed["id"].as_str() != Some(app_id.as_str()) {
        return Err(HttpError::new(
            StatusCode::BAD_REQUEST,
            "App ID in path does not match body.",
        ));
    }
    let policy = known_browser_policy(&app, installed.get("browser_policy"))?;
    installed.insert("browser_policy".into(), policy);
    let logo = save_logo(
        &app,
        &app_id,
        installed["logo"].as_str().unwrap_or_default(),
    )?;
    installed.insert("logo".into(), json!(logo));
    if let Some(Value::Object(config)) = installed.get_mut("provider_config") {
        blank_scripts(config);
    }
    let old_image = catalog
        .app(&app_id)
        .map(|old| old["provider_config"]["image"].clone());
    let record = catalog
        .record_from_app(&installed)
        .map_err(|why| super::accounts::internal(&why))?;
    let resolved = catalog.set_record(record);
    catalog
        .save_installed()
        .map_err(|why| super::accounts::internal(&why))?;
    let resolved = resolved.ok_or_else(unresolved)?;
    crate::app_icons::forget(
        std::path::Path::new(&app.settings.app_icons_path),
        &app_id,
        resolved["logo"].as_str(),
    );
    if old_image.as_ref() != Some(&resolved["provider_config"]["image"]) {
        pull_in_background(
            &app,
            resolved["provider_config"]["image"]
                .as_str()
                .unwrap_or_default(),
        );
    }
    Ok(answer(StatusCode::OK, &Value::Object(resolved)))
}

/// `PATCH /api/admin/apps/installed/{app_id}`: parts of an installed application changed: its
/// record's fields set, anything else merged into its overrides.
pub(super) async fn patch_app(
    State(app): State<Shared>,
    Path(app_id): Path<String>,
    _admin: Admin,
    Document(body): Document,
) -> Result<Response, HttpError> {
    let mut catalog = app.catalog.write().await;
    let held = catalog.record(&app_id).cloned().ok_or_else(not_installed)?;
    if body.is_empty() {
        return Err(HttpError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Request body must be a non-empty object.",
        ));
    }
    let mut patch = body;
    if let Some(logo) = patch.get("logo").cloned() {
        let saved = match &logo {
            Value::Null => Value::Null,
            Value::String(logo) => json!(save_logo(&app, &app_id, logo)?),
            // A logo that is no text reaches `app_icons.save` in the Python server, which fails on it.
            _ => return Ok(unhandled("A logo that is no text.")),
        };
        patch.insert("logo".into(), saved);
    }
    if let Some(Value::Object(config)) = patch.get_mut("provider_config") {
        blank_scripts(config);
    }
    if patch.contains_key("browser_policy") {
        let policy = known_browser_policy(&app, patch.get("browser_policy"))?;
        patch.insert("browser_policy".into(), policy);
    }
    let old_image = catalog
        .app(&app_id)
        .map(|old| old["provider_config"]["image"].clone());
    let updated = match catalog.apply_partial_update(&held, &patch) {
        Ok(updated) => updated,
        Err(why) => return Ok(unhandled(&why)),
    };
    let resolved = catalog.set_record(updated);
    catalog
        .save_installed()
        .map_err(|why| super::accounts::internal(&why))?;
    let resolved = resolved.ok_or_else(unresolved)?;
    crate::app_icons::forget(
        std::path::Path::new(&app.settings.app_icons_path),
        &app_id,
        resolved["logo"].as_str(),
    );
    if old_image.as_ref() != Some(&resolved["provider_config"]["image"]) {
        pull_in_background(
            &app,
            resolved["provider_config"]["image"]
                .as_str()
                .unwrap_or_default(),
        );
    }
    Ok(answer(StatusCode::OK, &Value::Object(resolved)))
}

/// `DELETE /api/admin/apps/installed/{app_id}`: an application uninstalled with its uploaded icon
/// (and a meta-app's home template), unless an application is built on it.
pub(super) async fn delete_app(
    State(app): State<Shared>,
    Path(app_id): Path<String>,
    _admin: Admin,
) -> Result<Response, HttpError> {
    let recipes = bake_recipes(&app);
    let mut catalog = app.catalog.write().await;
    let held = catalog.record(&app_id).cloned().ok_or_else(not_installed)?;
    let holders = held_by(&catalog, &recipes, &app_id);
    if !holders.is_empty() {
        return Err(HttpError::new(
            StatusCode::CONFLICT,
            &format!(
                "{} are built on this application. Delete them first.",
                holders.join(", ")
            ),
        ));
    }
    if truthy(held.get("is_meta_app"))
        && let Some(template) = held
            .get("home_template_name")
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty())
    {
        let root = crate::fsutil::realpath(std::path::Path::new(&app.settings.home_templates_path));
        let name = std::path::Path::new(template)
            .file_name()
            .map(std::ffi::OsStr::to_os_string)
            .unwrap_or_default();
        let directory = crate::fsutil::realpath(&root.join(name));
        if directory == root || !directory.starts_with(&root) {
            return Err(HttpError::new(
                StatusCode::BAD_REQUEST,
                "Invalid home template.",
            ));
        }
        if directory.is_dir() {
            match crate::fsutil::remove_tree(directory.clone()).await {
                Ok(()) => log::info!("Purged home template directory for meta-app {app_id}"),
                Err(error) => {
                    log::error!("Failed to purge home template for meta-app {app_id}: {error}")
                }
            }
        }
    }
    catalog.remove_record(&app_id);
    catalog
        .save_installed()
        .map_err(|why| super::accounts::internal(&why))?;
    if let Err(error) = app.bakery.forget(&app_id) {
        return Err(super::accounts::internal(&error.to_string()));
    }
    crate::app_icons::forget(
        std::path::Path::new(&app.settings.app_icons_path),
        &app_id,
        None,
    );
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// `POST /api/admin/apps/installed/{app_id}/check_update`: the local image against its registry.
pub(super) async fn check_update(
    State(app): State<Shared>,
    Path(app_id): Path<String>,
    _admin: Admin,
) -> Result<Response, HttpError> {
    let installed = app
        .catalog
        .read()
        .await
        .app(&app_id)
        .cloned()
        .ok_or_else(not_installed)?;
    let image = installed["provider_config"]["image"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let local = match crate::backend::local_image_info(&app, &image).await {
        Ok(local) => local,
        Err(error) => return Ok(unhandled(&error)),
    };
    let remote = match crate::backend::remote_image_digest(&app, &image).await {
        Ok(remote) => remote,
        Err(error) => return Ok(unhandled(&error)),
    };
    let Some(remote) = remote else {
        return Err(HttpError::new(
            StatusCode::BAD_GATEWAY,
            &format!("Could not retrieve update information for {image} from its registry."),
        ));
    };
    let digests: Vec<String> = local
        .as_ref()
        .and_then(|local| local["digests"].as_array().cloned())
        .unwrap_or_default()
        .into_iter()
        .filter_map(|digest| digest.as_str().map(str::to_owned))
        .collect();
    Ok(answer(
        StatusCode::OK,
        &json!({
            "current_sha": local.as_ref().map_or(Value::Null, |local| local["short_id"].clone()),
            "update_available": !digests.iter().any(|digest| digest.contains(&remote)),
        }),
    ))
}

/// `POST /api/admin/apps/installed/{app_id}/pull_latest`: the latest image pulled, its autostart
/// scripts fetched again.
pub(super) async fn pull_latest(
    State(app): State<Shared>,
    Path(app_id): Path<String>,
    _admin: Admin,
) -> Result<Response, HttpError> {
    let installed = app
        .catalog
        .read()
        .await
        .app(&app_id)
        .cloned()
        .ok_or_else(not_installed)?;
    let image = installed["provider_config"]["image"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let pulled = async {
        crate::backend::pull(&app, &image).await?;
        catalog::refresh_autostart_for_app(&app.catalog, &installed).await;
        let info = crate::backend::local_image_info(&app, &image).await?;
        app.running.record_image(&image, info.as_ref());
        crate::webclient::export_quietly(&app, &image).await;
        crate::bakery::builds::base_pulled(&app, &image).await;
        Ok::<_, String>(info)
    }
    .await;
    match pulled {
        Ok(info) => Ok(answer(
            StatusCode::OK,
            &json!({ "status": "success", "new_sha": info.map_or(Value::Null, |info| info["short_id"].clone()) }),
        )),
        Err(error) => {
            log::error!("Error pulling image for app {app_id}: {error}");
            Err(HttpError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                &format!("Failed to pull image: {error}"),
            ))
        }
    }
}

/// `POST /api/admin/apps/meta`: a meta-app, a copy of an installed application with a home
/// template of its own.
pub(super) async fn create_meta_app(
    State(app): State<Shared>,
    _admin: Admin,
    Document(body): Document,
) -> Result<Response, HttpError> {
    let request = form::validate(
        "CreateMetaAppRequest",
        &catalog::meta_request_fields(),
        &body,
    )
    .map_err(validation)?;
    let base_id = request["base_app_id"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let recipes = bake_recipes(&app);
    let mut catalog = app.catalog.write().await;
    let (Some(base_record), Some(base_app)) = (
        catalog.record(&base_id).cloned(),
        catalog.app(&base_id).cloned(),
    ) else {
        return Err(HttpError::new(
            StatusCode::NOT_FOUND,
            &format!("Base application with ID '{base_id}' not found."),
        ));
    };
    if truthy(base_record.get("is_meta_app")) && !recipes.contains(&base_id) {
        return Err(HttpError::new(
            StatusCode::BAD_REQUEST,
            "A meta-app is made from an installed application or a baked one, not from another meta-app.",
        ));
    }
    let new_id = catalog::random_uuid();
    let template_name = format!("meta_{new_id}");
    let failed = |why: String| {
        log::error!("Error creating meta app: {why}");
        HttpError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal server error while creating meta app.",
        )
    };
    let template_dir = std::path::Path::new(&app.settings.home_templates_path).join(&template_name);
    let made = template_dir.clone();
    crate::fsutil::joined(tokio::task::spawn_blocking(move || {
        use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o755)
            .create(made.join("Desktop/files"))?;
        std::fs::set_permissions(&made, std::fs::Permissions::from_mode(0o700))
    }))
    .await
    .map_err(|error| failed(error.to_string()))?;
    let requested = request["logo"].as_str().unwrap_or_default();
    let logo = if requested.is_empty() {
        base_app["logo"].as_str().unwrap_or_default()
    } else {
        requested
    };
    let logo = save_logo(&app, &new_id, logo)?;
    let held = base_record
        .get("overrides")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let Value::Object(changes) = json!({
        "name": request["name"],
        "logo": logo,
        "provider_config": {
            "custom_autostart_script_b64": request["custom_autostart_script_b64"],
            "custom_autostart_wayland_script_b64": request["custom_autostart_wayland_script_b64"],
        },
    }) else {
        unreachable!("an object literal")
    };
    let Value::Object(record) = json!({
        "id": new_id,
        "source": base_record["source"],
        "source_app_id": base_record["source_app_id"],
        "app_template": base_record["app_template"],
        "browser_policy": base_record["browser_policy"],
        "users": request["users"],
        "groups": request["groups"],
        "auto_update": false,
        "home_directories": base_record["home_directories"],
        "is_meta_app": true,
        "base_app_id": base_id,
        "home_template_name": template_name,
        "overrides": catalog::deep_merge(&held, &changes),
    }) else {
        unreachable!("an object literal")
    };
    let resolved = catalog.set_record(record);
    catalog
        .save_installed()
        .map_err(|why| super::accounts::internal(&why))?;
    let resolved = resolved.ok_or_else(|| {
        HttpError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Meta app could not be resolved.",
        )
    })?;
    Ok(answer(StatusCode::CREATED, &Value::Object(resolved)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `id` installed as `name`, a meta-app of `base` where given.
    fn installed(id: &str, name: &str, base: Option<&str>) -> Map<String, Value> {
        let mut record = json!({
            "id": id, "source": "test", "source_app_id": "firefox", "users": ["all"], "groups": ["all"],
            "app_template": "Default", "auto_update": false, "home_directories": false, "is_meta_app": false,
            "overrides": { "name": name, "logo": "", "url": "", "provider": "docker", "provider_config": {
                "image": "lscr.io/linuxserver/firefox:latest", "port": 3000, "type": "browser", "extensions": [],
                "nvidia_support": false, "dri3_support": false, "url_support": false, "open_support": false,
            } },
        });
        if let Some(base) = base {
            record["is_meta_app"] = json!(true);
            record["base_app_id"] = json!(base);
            record["home_template_name"] = json!(format!("meta_{id}"));
        }
        record.as_object().cloned().unwrap_or_default()
    }

    #[tokio::test]
    async fn an_application_is_held_by_what_is_built_on_it() {
        let state = tempfile::tempdir().expect("a directory");
        let app = crate::api::tests::start_with(state.path(), &[]);
        let mut catalog = app.catalog.write().await;
        for (id, name, base) in [
            ("firefox", "Firefox", None),
            ("variant", "Variant", Some("firefox")),
            ("labbed", "Labbed", Some("variant")),
            ("plain", "Plain", Some("firefox")),
        ] {
            assert!(
                catalog.set_record(installed(id, name, base)).is_some(),
                "{id}"
            );
        }
        // A baked application holds its base, a meta-app of a baked one holds that; a laboratory's
        // own holds nothing.
        let recipes = ["variant".to_owned()];
        assert_eq!(held_by(&catalog, &recipes, "firefox"), ["Variant"]);
        assert_eq!(held_by(&catalog, &recipes, "variant"), ["Labbed"]);
        assert!(held_by(&catalog, &recipes, "labbed").is_empty());
    }
}
