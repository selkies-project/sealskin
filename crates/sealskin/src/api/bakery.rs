// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The Bakery's recipes and files, as the Python server's `routers/bakery.py` answers. Builds and
//! what reads an image's distribution are not ported: where a route would reach a container
//! engine that answers, it answers 501; with none it fails as the Python server's Docker client
//! does.

use std::collections::HashMap;

use axum::Router;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use serde_json::{Map, Value, json};

use super::{Admin, Document, HttpError, Shared, answer};
use crate::bakery::{self, RecipeError};
use crate::form::{self, Field, Kind};
use crate::server::App;

/// The paths of these routes, with the methods of the first registered on each.
pub(super) const ROUTES: &[(&str, &str)] = &[
    ("/api/admin/bakery", "GET"),
    ("/api/admin/bakery/base/{}", "GET"),
    ("/api/admin/bakery/preview/{}", "POST"),
    ("/api/admin/bakery/files", "POST"),
    ("/api/admin/bakery/packages/{}", "GET"),
    ("/api/admin/bakery/apps", "POST"),
    ("/api/admin/bakery/recipes/{}", "PUT"),
    ("/api/admin/bakery/recipes/{}/build", "POST"),
    ("/api/admin/bakery/recipes/{}/log", "GET"),
    ("/api/admin/bakery/builds/{}", "POST"),
    ("/api/admin/bakery/try", "POST"),
];

/// The administrators' routes of the Bakery.
pub(super) fn admin_routes() -> Router<Shared> {
    Router::new()
        .route("/api/admin/bakery", get(list_recipes))
        .route("/api/admin/bakery/base/{app_id}", get(base_image))
        .route("/api/admin/bakery/preview/{app_id}", post(preview))
        .route("/api/admin/bakery/files", post(upload_file))
        .route("/api/admin/bakery/packages/{app_id}", get(search_packages))
        .route("/api/admin/bakery/apps", post(bake_app))
        .route(
            "/api/admin/bakery/recipes/{app_id}",
            put(save_recipe).delete(delete_recipe),
        )
        .route("/api/admin/bakery/recipes/{app_id}/build", post(rebuild))
        .route("/api/admin/bakery/recipes/{app_id}/log", get(recipe_log))
        .route(
            "/api/admin/bakery/builds/{id}",
            post(try_build).get(follow_build),
        )
        .route("/api/admin/bakery/try", post(launch_trial))
}

fn bad(why: &str) -> HttpError {
    HttpError::new(StatusCode::BAD_REQUEST, why)
}

fn no_recipe() -> HttpError {
    HttpError::new(StatusCode::NOT_FOUND, "No such recipe.")
}

fn no_build() -> HttpError {
    HttpError::new(StatusCode::NOT_FOUND, "This node remembers no such build.")
}

fn not_ported(what: &str) -> HttpError {
    HttpError::new(
        StatusCode::NOT_IMPLEMENTED,
        &format!("This server does not {what} yet."),
    )
}

/// The Bakery builds on this node's backend: Docker's.
fn available(app: &App) -> Result<(), HttpError> {
    if crate::docker::is_docker_provider(&app.settings.default_provider) {
        Ok(())
    } else {
        Err(HttpError::new(
            StatusCode::CONFLICT,
            "This server's backend builds no images: the Bakery needs Docker.",
        ))
    }
}

async fn installed(app: &App, app_id: &str) -> Option<Map<String, Value>> {
    app.catalog.read().await.app(app_id).cloned()
}

async fn app_of(app: &App, app_id: &str) -> Result<Map<String, Value>, HttpError> {
    installed(app, app_id)
        .await
        .ok_or_else(|| HttpError::new(StatusCode::NOT_FOUND, "Installed app not found."))
}

/// A recipe for an application read from a request: 422 for a body that is no recipe, 400 for
/// one that names what is not there.
async fn recipe_of(
    app: &App,
    app_id: &str,
    body: &Map<String, Value>,
) -> Result<Map<String, Value>, HttpError> {
    let mut content: Map<String, Value> = body
        .iter()
        .filter(|(key, _)| {
            ["mode", "family", "steps", "dockerfile", "files", "enabled"].contains(&key.as_str())
        })
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    content.insert("app_id".into(), json!(app_id));
    let recipe = bakery::recipe(&content)
        .map_err(|why| HttpError::new(StatusCode::UNPROCESSABLE_ENTITY, &why))?;
    let known = installed(app, app_id).await.is_some();
    app.bakery
        .validate(&recipe, known)
        .map_err(|RecipeError(why)| bad(&why))?;
    Ok(recipe)
}

/// Where a recipe would be rendered against its application's image on this node: the
/// application gone is refused as Python refuses it; an engine that answers is not driven yet;
/// none fails as docker-py's client does.
async fn plan_for(app: &App, recipe: &Map<String, Value>) -> Result<Response, HttpError> {
    let app_id = recipe["app_id"].as_str().unwrap_or_default();
    let Some(installed) = installed(app, app_id).await else {
        return Err(bad("The recipe's application is not installed."));
    };
    base_of(app, &installed).await
}

/// What a recipe of an application builds on, as far as this server reads it.
async fn base_of(app: &App, installed: &Map<String, Value>) -> Result<Response, HttpError> {
    if let Some(backend) = crate::docker::unported(&app.settings.default_provider) {
        return Err(not_ported(&format!("ask {backend} for images")));
    }
    let image = installed["provider_config"]["image"]
        .as_str()
        .unwrap_or_default();
    match crate::provider::local_image_info(image, &app.settings.image_mirrors).await {
        Err(error) => Ok(super::apps::unhandled(&error.to_string())),
        Ok(_) => Err(not_ported("read an image's distribution or build images")),
    }
}

fn status_view(
    app: &App,
    recipe: &Map<String, Value>,
    installed: Option<&Map<String, Value>>,
) -> Value {
    let app_id = recipe["app_id"].as_str().unwrap_or_default();
    bakery::view(recipe, installed, &app.bakery.status_of(app_id))
}

/// `GET /api/admin/bakery`: the recipes by their application's name, with this node's state of
/// each image, and the families a step renders for.
pub(super) async fn list_recipes(State(app): State<Shared>, Admin(_): Admin) -> Response {
    let recipes: Vec<Map<String, Value>> = app
        .bakery
        .read()
        .values()
        .filter_map(|recipe| recipe.as_object().cloned())
        .collect();
    let catalog = app.catalog.read().await;
    let mut views: Vec<Value> = recipes
        .iter()
        .map(|recipe| {
            let installed = catalog.app(recipe["app_id"].as_str().unwrap_or_default());
            status_view(&app, recipe, installed)
        })
        .collect();
    drop(catalog);
    views.sort_by_key(|view| view["app_name"].as_str().unwrap_or_default().to_lowercase());
    answer(
        StatusCode::OK,
        &json!({
            "node": app.node_name,
            "available": available(&app).is_ok(),
            "recipes": views,
            "families": bakery::families(),
            "others": [],
        }),
    )
}

/// `GET /api/admin/bakery/base/{app_id}`: what a recipe of an application builds on.
pub(super) async fn base_image(
    State(app): State<Shared>,
    Path(app_id): Path<String>,
    Admin(_): Admin,
) -> Result<Response, HttpError> {
    available(&app)?;
    let installed = app_of(&app, &app_id).await?;
    base_of(&app, &installed).await
}

/// `POST /api/admin/bakery/preview/{app_id}`: a draft of a recipe rendered, not kept.
pub(super) async fn preview(
    State(app): State<Shared>,
    Path(app_id): Path<String>,
    Admin(_): Admin,
    Document(body): Document,
) -> Result<Response, HttpError> {
    available(&app)?;
    recipe_of(&app, &app_id, &body).await?;
    let installed = app_of(&app, &app_id).await?;
    base_of(&app, &installed).await
}

/// `POST /api/admin/bakery/files`: a chunked upload kept as a file recipes copy into their
/// images.
pub(super) async fn upload_file(
    State(app): State<Shared>,
    Admin(user): Admin,
    Document(body): Document,
) -> Result<Response, HttpError> {
    let taken = form::validate(
        "FileUpload",
        &[
            Field::required("upload_id", Kind::Text),
            Field::required("total_chunks", Kind::Int),
            Field::required("filename", Kind::Text),
        ],
        &body,
    )
    .map_err(|why| {
        HttpError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            &format!("Invalid request body: {why}"),
        )
    })?;
    let path = super::sessions::reassemble(
        &app,
        &user.username,
        taken["upload_id"].as_str().unwrap_or_default(),
        taken["total_chunks"].as_i64().unwrap_or_default(),
    )
    .await?;
    let read = (|| {
        if std::fs::metadata(&path).map_or(0, |metadata| metadata.len()) > bakery::MAX_FILE_BYTES {
            return Err(HttpError::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                &format!(
                    "A recipe file is at most {} MiB.",
                    bakery::MAX_FILE_BYTES / (1024 * 1024)
                ),
            ));
        }
        std::fs::read(&path).map_err(|error| super::accounts::internal(&error.to_string()))
    })();
    let _ = std::fs::remove_file(&path);
    let kept = app
        .bakery
        .save_file(taken["filename"].as_str().unwrap_or_default(), &read?)
        .map_err(|RecipeError(why)| bad(&why))?;
    Ok(answer(StatusCode::CREATED, &kept))
}

fn query_bool(query: &HashMap<String, String>, name: &str) -> Result<bool, HttpError> {
    match query.get(name).map(|flag| flag.to_lowercase()) {
        None => Ok(false),
        Some(flag) if ["1", "on", "t", "true", "y", "yes"].contains(&flag.as_str()) => Ok(true),
        Some(flag) if ["0", "off", "f", "false", "n", "no"].contains(&flag.as_str()) => Ok(false),
        Some(_) => Err(super::apps::query_refusal(
            "bool_parsing",
            name,
            "Input should be a valid boolean, unable to interpret input",
        )),
    }
}

/// `GET /api/admin/bakery/packages/{app_id}`: the packages an application's image can install.
pub(super) async fn search_packages(
    State(app): State<Shared>,
    Path(app_id): Path<String>,
    Admin(_): Admin,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Response, HttpError> {
    query_bool(&query, "refresh")?;
    available(&app)?;
    let installed = app_of(&app, &app_id).await?;
    base_of(&app, &installed).await
}

/// `POST /api/admin/bakery/apps`: a baked application, a meta-app of an installed one with its
/// recipe.
pub(super) async fn bake_app(
    State(app): State<Shared>,
    Admin(_): Admin,
    Document(body): Document,
) -> Result<Response, HttpError> {
    available(&app)?;
    let name = match body.get("name") {
        Some(Value::String(text)) => text.clone(),
        Some(value) if crate::users::truthy(Some(value)) => crate::config_store::python_str(value),
        _ => String::new(),
    };
    let name = name.trim();
    let base_id = match body.get("base_app_id") {
        Some(Value::String(text)) => text.clone(),
        Some(value) if crate::users::truthy(Some(value)) => crate::config_store::python_str(value),
        _ => String::new(),
    };
    let base = app_of(&app, &base_id).await?;
    if name.is_empty() {
        return Err(bad("A baked application has a name."));
    }
    if crate::users::truthy(base.get("is_meta_app")) {
        return Err(bad(
            "A baked application is built on an installed application, not on a baked or laboratory one.",
        ));
    }
    let taken = app.catalog.read().await.apps().any(|other| {
        other["name"]
            .as_str()
            .unwrap_or_default()
            .trim()
            .to_lowercase()
            == name.to_lowercase()
    });
    if taken {
        return Err(HttpError::new(
            StatusCode::CONFLICT,
            &format!("An application named '{name}' exists already."),
        ));
    }
    let draft = recipe_of(&app, base["id"].as_str().unwrap_or_default(), &body).await?;
    plan_for(&app, &draft).await
}

/// `PUT /api/admin/bakery/recipes/{app_id}`: a baked application's recipe replaced, and baked
/// on this node where it is on.
pub(super) async fn save_recipe(
    State(app): State<Shared>,
    Path(app_id): Path<String>,
    Admin(_): Admin,
    Document(body): Document,
) -> Result<Response, HttpError> {
    available(&app)?;
    let existing = app
        .bakery
        .get(&app_id)
        .ok_or_else(|| HttpError::new(StatusCode::NOT_FOUND, "No such baked application."))?;
    let mut recipe = recipe_of(&app, &app_id, &body).await?;
    let revision = existing["revision"].as_i64().unwrap_or_default() + 1;
    recipe.insert("revision".into(), json!(revision));
    if recipe["enabled"] == json!(true) {
        return plan_for(&app, &recipe).await;
    }
    {
        let mut kept = app.bakery.write();
        kept.insert(app_id.clone(), Value::Object(recipe.clone()));
        app.bakery
            .save(&kept)
            .map_err(|error| super::accounts::internal(&error.to_string()))?;
    }
    let installed = installed(&app, &app_id).await;
    Ok(answer(
        StatusCode::OK,
        &status_view(&app, &recipe, installed.as_ref()),
    ))
}

/// `DELETE /api/admin/bakery/recipes/{app_id}`: a baked application deleted, recipe and all; a
/// recipe kept on an installed application goes alone.
pub(super) async fn delete_recipe(
    State(app): State<Shared>,
    Path(app_id): Path<String>,
    admin: Admin,
) -> Result<Response, HttpError> {
    if app.bakery.get(&app_id).is_none() {
        return Err(HttpError::new(
            StatusCode::NOT_FOUND,
            "No such baked application.",
        ));
    }
    let meta = installed(&app, &app_id)
        .await
        .is_some_and(|installed| crate::users::truthy(installed.get("is_meta_app")));
    if meta {
        return super::apps::delete_app(State(app), Path(app_id), admin).await;
    }
    app.bakery
        .forget(&app_id)
        .map_err(|error| super::accounts::internal(&error.to_string()))?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// `POST /api/admin/bakery/recipes/{app_id}/build`: a saved recipe baked on this node now.
pub(super) async fn rebuild(
    State(app): State<Shared>,
    Path(app_id): Path<String>,
    Admin(_): Admin,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Response, HttpError> {
    query_bool(&query, "fresh")?;
    available(&app)?;
    let recipe = app.bakery.get(&app_id).ok_or_else(no_recipe)?;
    plan_for(&app, &recipe).await
}

/// `GET /api/admin/bakery/recipes/{app_id}/log`: the output of the last build of a saved recipe
/// on this node.
pub(super) async fn recipe_log(
    State(app): State<Shared>,
    Path(app_id): Path<String>,
    Admin(_): Admin,
) -> Result<Response, HttpError> {
    if app.bakery.get(&app_id).is_none() {
        return Err(no_recipe());
    }
    Ok(answer(
        StatusCode::OK,
        &json!({ "lines": app.bakery.last_log(&app_id) }),
    ))
}

/// `POST /api/admin/bakery/builds/{app_id}`: a draft of a recipe built on this node, not kept.
pub(super) async fn try_build(
    State(app): State<Shared>,
    Path(app_id): Path<String>,
    Admin(_): Admin,
    Document(body): Document,
) -> Result<Response, HttpError> {
    available(&app)?;
    let recipe = recipe_of(&app, &app_id, &body).await?;
    plan_for(&app, &recipe).await
}

/// `GET /api/admin/bakery/builds/{build_id}`: a build's state and output; this server builds
/// none, so it remembers none.
pub(super) async fn follow_build(
    Path(_build_id): Path<String>,
    Admin(_): Admin,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Response, HttpError> {
    if let Some(after) = query.get("after")
        && after.trim().parse::<i64>().is_err()
    {
        return Err(super::apps::query_refusal(
            "int_parsing",
            "after",
            "Input should be a valid integer, unable to parse string as an integer",
        ));
    }
    Err(no_build())
}

/// `POST /api/admin/bakery/try`: a session of a build's application on the image the build made;
/// this server remembers no build.
pub(super) async fn launch_trial(
    State(app): State<Shared>,
    Admin(user): Admin,
    Document(body): Document,
) -> Result<Response, HttpError> {
    let followed = app.running.begin(body.get("launch_id"), &user.username);
    let refused = form::validate(
        "TrialRequest",
        &[
            Field::required("build_id", Kind::Text),
            Field::optional("language", Kind::Text),
            Field::optional("timezone", Kind::Text),
            Field::optional("selected_gpu", Kind::Text),
            Field::with_default("wayland_mode", Kind::Bool, json!(true)),
        ],
        &body,
    )
    .map_or_else(
        |why| {
            HttpError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                &format!("Invalid request body: {why}"),
            )
        },
        |_| no_build(),
    );
    let detail = refused
        .detail
        .as_str()
        .map_or_else(|| refused.detail.to_string(), str::to_owned);
    app.running.finish(followed.as_deref(), Map::new(), &detail);
    Err(refused)
}
