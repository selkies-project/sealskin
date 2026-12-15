// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The Bakery's recipes, files, and builds on this node, as the Python server's
//! `routers/bakery.py` answers ([`crate::bakery::builds`]). On an engine this server does not
//! drive (Kubernetes, TLS) what would reach it answers 501; with none it fails as the Python
//! server's Docker client does.

use std::collections::HashMap;

use axum::Router;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use serde_json::{Map, Value, json};

use super::{Admin, Document, HttpError, Shared, answer};
use crate::bakery::builds::{self, Refusal};
use crate::bakery::{self, RecipeError, kits, render};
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

/// An engine this server does not drive yet, as a refusal.
fn engine_unported(app: &App) -> Result<(), HttpError> {
    crate::docker::unported(&app.settings.default_provider).map_or(Ok(()), |backend| {
        Err(not_ported(&format!("ask {backend} for images")))
    })
}

/// A refusal of the Bakery's as the route answers it: `status` for what the recipe or its image
/// lacks, Python's unhandled 500 for the engine.
fn refused(refusal: Refusal, status: StatusCode) -> Response {
    match refusal {
        Refusal::Recipe(why) => HttpError::new(status, &why).into_response(),
        Refusal::Engine(why) => super::apps::unhandled(&why),
    }
}

/// What a recipe of an application builds on, the image pulled where this node has none.
async fn base_of(app: &App, installed: &Map<String, Value>) -> Result<Value, Response> {
    engine_unported(app)?;
    builds::base_of(app, installed, true)
        .await
        .map_err(|refusal| refused(refusal, StatusCode::BAD_GATEWAY))
}

/// Start a build of a recipe on this node, 400 for one that does not render.
async fn start(
    app: &Shared,
    recipe: &Map<String, Value>,
    published: bool,
    fresh: bool,
    username: &str,
) -> Result<std::sync::Arc<builds::Build>, Response> {
    engine_unported(app)?;
    builds::start(app, recipe, published, fresh, username, true)
        .await
        .map_err(|refusal| refused(refusal, StatusCode::BAD_REQUEST))
}

fn status_view(
    app: &App,
    recipe: &Map<String, Value>,
    installed: Option<&Map<String, Value>>,
) -> Value {
    let app_id = recipe["app_id"].as_str().unwrap_or_default();
    let mut view = bakery::view(recipe, installed, &app.bakery.status_of(app_id));
    if let Some(build) = app.bakes.current(app_id).filter(|build| !build.finished()) {
        view["status"]["state"] = json!("building");
        view["status"]["build"] = json!(build.id);
    }
    view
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
) -> Result<Response, Response> {
    available(&app)?;
    let installed = app_of(&app, &app_id).await?;
    let base = base_of(&app, &installed).await?;
    Ok(answer(StatusCode::OK, &base))
}

/// `POST /api/admin/bakery/preview/{app_id}`: a draft of a recipe rendered, not kept.
pub(super) async fn preview(
    State(app): State<Shared>,
    Path(app_id): Path<String>,
    Admin(_): Admin,
    Document(body): Document,
) -> Result<Response, Response> {
    available(&app)?;
    let recipe = recipe_of(&app, &app_id, &body).await?;
    let installed = app_of(&app, &app_id).await?;
    let base = base_of(&app, &installed).await?;
    let field = |name: &str| base[name].as_str().unwrap_or_default();
    let home = &app.settings.container_config_path;
    let rendered = render::render(
        &recipe,
        field("image"),
        field("family"),
        false,
        field("distro"),
        home,
    );
    let family = match recipe["family"].as_str().unwrap_or_default() {
        "" => field("family"),
        chosen => chosen,
    };
    let mut preview = json!({
        "dockerfile": rendered["dockerfile"],
        "blocks": rendered["blocks"],
        "problems": rendered["problems"],
        "base": base,
        "offers": kits::offers(family, field("distro")),
    });
    if recipe["mode"] == "guided" {
        preview["portable"] = render::render(
            &recipe,
            field("image"),
            field("family"),
            true,
            field("distro"),
            home,
        )["dockerfile"]
            .clone();
    }
    Ok(answer(StatusCode::OK, &preview))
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
) -> Result<Response, Response> {
    let refresh = query_bool(&query, "refresh")?;
    available(&app)?;
    let installed = app_of(&app, &app_id).await?;
    engine_unported(&app)?;
    let asked: String = query
        .get("q")
        .map(String::as_str)
        .unwrap_or_default()
        .chars()
        .take(80)
        .collect();
    let family = query.get("family").map(String::as_str).unwrap_or_default();
    match crate::bakery::packages::packages(&app, &installed, &asked, family, refresh).await {
        Ok(found) => Ok(answer(StatusCode::OK, &found)),
        Err(why) => Err(super::apps::unhandled(&why)),
    }
}

/// `POST /api/admin/bakery/apps`: a baked application, a meta-app of an installed one with its
/// recipe.
pub(super) async fn bake_app(
    State(app): State<Shared>,
    Admin(user): Admin,
    Document(body): Document,
) -> Result<Response, Response> {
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
        return Err(bad("A baked application has a name.").into_response());
    }
    if crate::users::truthy(base.get("is_meta_app")) {
        return Err(bad(
            "A baked application is built on an installed application, not on a baked or laboratory one.",
        )
        .into_response());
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
        )
        .into_response());
    }
    // Checked against the base first, so a recipe that cannot be kept leaves no application behind.
    let draft = recipe_of(&app, base["id"].as_str().unwrap_or_default(), &body).await?;
    engine_unported(&app)?;
    let plan = builds::plan_for(&app, &draft, true)
        .await
        .map_err(|refusal| refused(refusal, StatusCode::BAD_REQUEST))?;
    let errors = plan.errors();
    if !errors.is_empty() {
        return Err(bad(&errors.join(" ")).into_response());
    }
    let request = json!({
        "name": name, "base_app_id": base["id"], "logo": text_of(body.get("logo")),
        "users": ["all"], "groups": ["all"],
    });
    let made = super::apps::create_meta_app(
        State(app.clone()),
        Admin(user.clone()),
        Document(request.as_object().cloned().unwrap_or_default()),
    )
    .await?;
    let made: Value = axum::body::to_bytes(made.into_body(), 1 << 20)
        .await
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    let made_id = made["id"].as_str().unwrap_or_default().to_owned();
    let mut recipe = draft;
    recipe.insert("app_id".into(), json!(made_id));
    recipe.insert("revision".into(), json!(1));
    app.bakery
        .write()
        .insert(made_id.clone(), Value::Object(recipe.clone()));
    let started = match start(&app, &recipe, true, false, "").await {
        Ok(_) => {
            let kept = app.bakery.write();
            app.bakery
                .save(&kept)
                .map_err(|error| super::accounts::internal(&error.to_string()).into_response())
        }
        Err(refusal) => Err(refusal),
    };
    if let Err(refusal) = started {
        app.bakery.write().shift_remove(&made_id);
        let _ = super::apps::delete_app(State(app.clone()), Path(made_id), Admin(user)).await;
        return Err(refusal);
    }
    let installed = installed(&app, &made_id).await;
    Ok(answer(
        StatusCode::CREATED,
        &status_view(&app, &recipe, installed.as_ref()),
    ))
}

/// Python's `str(value or "")` of a body's field.
fn text_of(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        Some(value) if crate::users::truthy(Some(value)) => crate::config_store::python_str(value),
        _ => String::new(),
    }
}

/// `PUT /api/admin/bakery/recipes/{app_id}`: a baked application's recipe replaced, and baked
/// on this node where it is on.
pub(super) async fn save_recipe(
    State(app): State<Shared>,
    Path(app_id): Path<String>,
    Admin(_): Admin,
    Document(body): Document,
) -> Result<Response, Response> {
    available(&app)?;
    let existing = app
        .bakery
        .get(&app_id)
        .ok_or_else(|| HttpError::new(StatusCode::NOT_FOUND, "No such baked application."))?;
    let mut recipe = recipe_of(&app, &app_id, &body).await?;
    let revision = existing["revision"].as_i64().unwrap_or_default() + 1;
    recipe.insert("revision".into(), json!(revision));
    if recipe["enabled"] == json!(true) {
        start(&app, &recipe, true, false, "").await?;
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
) -> Result<Response, Response> {
    let fresh = query_bool(&query, "fresh")?;
    available(&app)?;
    let recipe = app.bakery.get(&app_id).ok_or_else(no_recipe)?;
    let build = start(&app, &recipe, true, fresh, "").await?;
    Ok(answer(StatusCode::OK, &build.view(0)))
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
    Admin(user): Admin,
    Document(body): Document,
) -> Result<Response, Response> {
    available(&app)?;
    let recipe = recipe_of(&app, &app_id, &body).await?;
    let build = start(&app, &recipe, false, false, &user.username).await?;
    Ok(answer(StatusCode::CREATED, &build.view(0)))
}

/// `GET /api/admin/bakery/builds/{build_id}`: a build's state and the lines of its output past
/// `after`.
pub(super) async fn follow_build(
    State(app): State<Shared>,
    Path(build_id): Path<String>,
    Admin(_): Admin,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Response, HttpError> {
    let after = match query.get("after") {
        None => 0,
        Some(after) => after.trim().parse::<i64>().map_err(|_| {
            super::apps::query_refusal(
                "int_parsing",
                "after",
                "Input should be a valid integer, unable to parse string as an integer",
            )
        })?,
    };
    let build = app.bakes.get(&build_id).ok_or_else(no_build)?;
    Ok(answer(StatusCode::OK, &build.view(after)))
}

/// `POST /api/admin/bakery/try`: a session of a build's application on the image the build made,
/// with a home directory of its own.
pub(super) async fn launch_trial(
    State(app): State<Shared>,
    Admin(user): Admin,
    Document(body): Document,
) -> Result<Response, HttpError> {
    let followed = app.running.begin(body.get("launch_id"), &user.username);
    let launched = async {
        let taken = form::validate(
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
        .map_err(|why| {
            HttpError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                &format!("Invalid request body: {why}"),
            )
        })?;
        let build = app
            .bakes
            .get(taken["build_id"].as_str().unwrap_or_default())
            .ok_or_else(no_build)?;
        if build.state() != "ready" {
            return Err(HttpError::new(
                StatusCode::CONFLICT,
                "The build has no image to try.",
            ));
        }
        let optional = |name: &str| taken.get(name).and_then(Value::as_str).map(str::to_owned);
        let request = super::sessions::launch::LaunchRequest {
            application_id: build.app_id.clone(),
            home_name: Some("cleanroom".into()),
            language: optional("language"),
            selected_gpu: optional("selected_gpu"),
            wayland: taken["wayland_mode"] != json!(false),
            timezone: optional("timezone"),
            baked_image: Some(build.tag.clone()),
            ..super::sessions::launch::LaunchRequest::default()
        };
        super::sessions::launch::launch_application(&app, request, &user, followed.as_deref())
            .await
            .map(|result| answer(StatusCode::OK, &result))
    }
    .await;
    if let Err(refused) = &launched {
        let detail = refused
            .detail
            .as_str()
            .map_or_else(|| refused.detail.to_string(), str::to_owned);
        app.running.finish(followed.as_deref(), Map::new(), &detail);
    }
    launched
}
