// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The Bakery's recipes and their versions, the applications baked from them, files, and builds
//! on this node, as the Python server's `routers/bakery.py` answers ([`crate::bakery::builds`]). On Kubernetes, which builds no
//! images, the routes that would build answer 409; with no engine they fail as the Python server's
//! Docker client does.

use std::collections::HashMap;

use axum::Router;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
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
    ("/api/admin/bakery/recipes", "POST"),
    ("/api/admin/bakery/recipes/{}", "GET"),
    ("/api/admin/bakery/recipes/{}/revert", "POST"),
    ("/api/admin/bakery/recipes/{}/bake", "POST"),
    ("/api/admin/bakery/apps/{}", "DELETE"),
    ("/api/admin/bakery/apps/{}/build", "POST"),
    ("/api/admin/bakery/apps/{}/log", "GET"),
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
        .route("/api/admin/bakery/recipes", post(create_recipe))
        .route(
            "/api/admin/bakery/recipes/{recipe_id}",
            get(kept_recipe).put(save_recipe).delete(delete_recipe),
        )
        .route(
            "/api/admin/bakery/recipes/{recipe_id}/revert",
            post(revert_recipe),
        )
        .route(
            "/api/admin/bakery/recipes/{recipe_id}/bake",
            post(bake_recipe),
        )
        .route("/api/admin/bakery/apps/{app_id}", delete(unbake))
        .route("/api/admin/bakery/apps/{app_id}/build", post(rebuild))
        .route("/api/admin/bakery/apps/{app_id}/log", get(bake_log))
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

fn not_baked() -> HttpError {
    HttpError::new(StatusCode::NOT_FOUND, "No such baked application.")
}

fn unwritten(error: &std::io::Error) -> HttpError {
    super::accounts::internal(&error.to_string())
}

/// A request's body as a model takes it, 422 as the Python server words it where not.
fn request_of(
    model: &str,
    fields: &[Field],
    body: &Map<String, Value>,
) -> Result<Map<String, Value>, HttpError> {
    form::validate(model, fields, body).map_err(|why| {
        HttpError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            &format!("Invalid request body: {why}"),
        )
    })
}

/// The name a request gives a recipe, or empty; 400 past 80 characters.
fn name_of(body: &Map<String, Value>) -> Result<String, HttpError> {
    let name = text_of(body.get("name")).trim().to_owned();
    if name.chars().count() > 80 {
        return Err(bad("A recipe's name is at most 80 characters."));
    }
    Ok(name)
}

fn no_build() -> HttpError {
    HttpError::new(StatusCode::NOT_FOUND, "This node remembers no such build.")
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
        .filter(|(key, _)| bakery::CONTENT.contains(&key.as_str()))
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

fn records(map: &Map<String, Value>) -> Vec<Map<String, Value>> {
    map.values().filter_map(Value::as_object).cloned().collect()
}

/// How long the page waits for what other nodes tell of their images.
const OTHERS_WAIT: std::time::Duration = std::time::Duration::from_secs(3);

/// Another node's answer as `others` lists it: its name and the state of each image there by
/// application; a node of 0.5.3 lists them under `recipes`.
fn elsewhere(answer: &Value) -> Value {
    let images = answer.get("apps").or_else(|| answer.get("recipes"));
    let status: Map<String, Value> = images
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| Some((item["app_id"].as_str()?.to_owned(), item["status"].clone())))
        .collect();
    json!({ "node": answer["node"], "status": status })
}

/// `GET /api/admin/bakery`: the recipes by name and the applications baked from them by theirs,
/// with this node's state of each image and that of every other node that answers within
/// [`OTHERS_WAIT`], and the families a step renders for.
pub(super) async fn list_recipes(
    State(app): State<Shared>,
    Admin(admin): Admin,
    method: axum::http::Method,
    axum::Extension(target): axum::Extension<super::RawTarget>,
) -> Response {
    let (recipes, bakes) = {
        let kept = app.bakery.read();
        (records(&kept.recipes), records(&kept.bakes))
    };
    let catalog = app.catalog.read().await;
    let mut recipes: Vec<Value> = recipes
        .iter()
        .map(|recipe| {
            let base = catalog.app(recipe["base_app_id"].as_str().unwrap_or_default());
            bakery::recipe_view(recipe, base)
        })
        .collect();
    let mut apps: Vec<Value> = bakes
        .iter()
        .map(|bake| {
            let installed = catalog.app(bake["app_id"].as_str().unwrap_or_default());
            status_view(&app, bake, installed)
        })
        .collect();
    drop(catalog);
    let mut others: Vec<Value> =
        super::cluster::gather_within(&app, &method, &target.0, &admin, Some(OTHERS_WAIT))
            .await
            .iter()
            .map(elsewhere)
            .collect();
    others.sort_by_key(|other| other["node"].as_str().unwrap_or_default().to_lowercase());
    recipes.sort_by_key(|view| view["name"].as_str().unwrap_or_default().to_lowercase());
    apps.sort_by_key(|view| view["app_name"].as_str().unwrap_or_default().to_lowercase());
    if admin.forwarded {
        // A node of 0.5.3 reads each image's state from `recipes`, by an `app_id` that a recipe
        // of the library has none of, and shows no list at all where one is missing.
        recipes.clone_from(&apps);
    }
    answer(
        StatusCode::OK,
        &json!({
            "node": app.node_name,
            "available": available(&app).is_ok(),
            "recipes": recipes,
            "apps": apps,
            "families": bakery::families(),
            "others": others,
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
    let read = super::sessions::take_reassembled(path, Some(bakery::MAX_FILE_BYTES))
        .await
        .map_err(|error| super::accounts::internal(&error.to_string()))?
        .ok_or_else(|| {
            HttpError::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                &format!(
                    "A recipe file is at most {} MiB.",
                    bakery::MAX_FILE_BYTES / (1024 * 1024)
                ),
            )
        })?;
    let kept = app
        .bakery
        .save_file(taken["filename"].as_str().unwrap_or_default(), &read)
        .map_err(|RecipeError(why)| bad(&why))?;
    Ok(answer(StatusCode::CREATED, &kept))
}

fn query_bool(query: &HashMap<String, String>, name: &str) -> Result<bool, HttpError> {
    super::apps::query_flag(query, name)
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

async fn recipe_answer(app: &App, recipe: &Map<String, Value>, status: StatusCode) -> Response {
    let base = installed(app, recipe["base_app_id"].as_str().unwrap_or_default()).await;
    answer(status, &bakery::recipe_view(recipe, base.as_ref()))
}

/// `POST /api/admin/bakery/recipes`: a new recipe kept as version 1, nothing baked.
pub(super) async fn create_recipe(
    State(app): State<Shared>,
    Admin(_): Admin,
    Document(body): Document,
) -> Result<Response, HttpError> {
    let name = name_of(&body)?;
    let base = app_of(&app, &text_of(body.get("base_app_id"))).await?;
    if name.is_empty() {
        return Err(bad("A recipe has a name."));
    }
    if crate::users::truthy(base.get("is_meta_app")) {
        return Err(bad(
            "A recipe builds on an installed application, not on a baked or laboratory one.",
        ));
    }
    let base_id = base["id"].as_str().unwrap_or_default();
    let content = recipe_of(&app, base_id, &body).await?;
    let mut version = bakery::content_of(&content);
    version.insert("version".into(), json!(1));
    version.insert("saved_at".into(), json!(crate::running::now()));
    let id = crate::catalog::random_uuid();
    let recipe = json!({ "id": id, "name": name, "base_app_id": base_id, "versions": [version] });
    let recipe = recipe.as_object().cloned().unwrap_or_default();
    {
        let mut kept = app.bakery.write();
        kept.recipes.insert(id, Value::Object(recipe.clone()));
        app.bakery.save(&kept).map_err(|error| unwritten(&error))?;
    }
    Ok(recipe_answer(&app, &recipe, StatusCode::CREATED).await)
}

/// `GET /api/admin/bakery/recipes/{recipe_id}`: a recipe with what each version kept of it builds,
/// which the list leaves out.
pub(super) async fn kept_recipe(
    State(app): State<Shared>,
    Path(recipe_id): Path<String>,
    Admin(_): Admin,
) -> Result<Response, HttpError> {
    let recipe = app.bakery.recipe(&recipe_id).ok_or_else(no_recipe)?;
    Ok(answer(StatusCode::OK, &Value::Object(recipe)))
}

/// `PUT /api/admin/bakery/recipes/{recipe_id}`: a recipe saved as a new version where it changed,
/// and renamed; nothing baked.
pub(super) async fn save_recipe(
    State(app): State<Shared>,
    Path(recipe_id): Path<String>,
    Admin(_): Admin,
    Document(body): Document,
) -> Result<Response, HttpError> {
    let recipe = app.bakery.recipe(&recipe_id).ok_or_else(no_recipe)?;
    let name = name_of(&body)?;
    let content = recipe_of(
        &app,
        recipe["base_app_id"].as_str().unwrap_or_default(),
        &body,
    )
    .await?;
    let keep = app.settings.bakery_recipe_versions;
    let saved = {
        let mut kept = app.bakery.write();
        let Some(Value::Object(recipe)) = kept.recipes.get_mut(&recipe_id) else {
            return Err(no_recipe());
        };
        if !name.is_empty() {
            recipe.insert("name".into(), json!(name));
        }
        bakery::add_version(recipe, &content, keep);
        let saved = recipe.clone();
        app.bakery.save(&kept).map_err(|error| unwritten(&error))?;
        saved
    };
    Ok(recipe_answer(&app, &saved, StatusCode::OK).await)
}

/// `DELETE /api/admin/bakery/recipes/{recipe_id}`: a recipe deleted with its versions, 409 while
/// an application is baked from it.
pub(super) async fn delete_recipe(
    State(app): State<Shared>,
    Path(recipe_id): Path<String>,
    Admin(_): Admin,
) -> Result<Response, HttpError> {
    if app.bakery.recipe(&recipe_id).is_none() {
        return Err(no_recipe());
    }
    let baked: Vec<String> = app
        .bakery
        .read()
        .bakes
        .values()
        .filter(|bake| bake["recipe_id"] == recipe_id.as_str())
        .filter_map(|bake| bake["app_id"].as_str().map(str::to_owned))
        .collect();
    if !baked.is_empty() {
        let catalog = app.catalog.read().await;
        let mut names: Vec<String> = baked
            .iter()
            .map(|app_id| {
                catalog
                    .app(app_id)
                    .and_then(|installed| installed["name"].as_str())
                    .unwrap_or(app_id)
                    .to_owned()
            })
            .collect();
        names.sort();
        return Err(HttpError::new(
            StatusCode::CONFLICT,
            &format!(
                "Applications are baked from this recipe: {}. Delete them first.",
                names.join(", ")
            ),
        ));
    }
    let mut kept = app.bakery.write();
    kept.recipes.shift_remove(&recipe_id);
    app.bakery.save(&kept).map_err(|error| unwritten(&error))?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// The kept version of a recipe numbered `number`.
fn version_of(recipe: &Map<String, Value>, number: i64) -> Result<Map<String, Value>, HttpError> {
    recipe["versions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_object)
        .find(|version| version["version"].as_i64() == Some(number))
        .cloned()
        .ok_or_else(|| {
            HttpError::new(
                StatusCode::NOT_FOUND,
                &format!("The recipe keeps no version {number}."),
            )
        })
}

/// `POST /api/admin/bakery/recipes/{recipe_id}/revert`: a kept version saved again as the newest.
pub(super) async fn revert_recipe(
    State(app): State<Shared>,
    Path(recipe_id): Path<String>,
    Admin(_): Admin,
    Document(body): Document,
) -> Result<Response, HttpError> {
    let recipe = app.bakery.recipe(&recipe_id).ok_or_else(no_recipe)?;
    let taken = request_of(
        "RevertRequest",
        &[Field::required("version", Kind::Int)],
        &body,
    )?;
    let found = version_of(&recipe, taken["version"].as_i64().unwrap_or_default())?;
    let keep = app.settings.bakery_recipe_versions;
    let saved = {
        let mut kept = app.bakery.write();
        let Some(Value::Object(recipe)) = kept.recipes.get_mut(&recipe_id) else {
            return Err(no_recipe());
        };
        bakery::add_version(recipe, &found, keep);
        let saved = recipe.clone();
        app.bakery.save(&kept).map_err(|error| unwritten(&error))?;
        saved
    };
    Ok(recipe_answer(&app, &saved, StatusCode::OK).await)
}

/// `POST /api/admin/bakery/recipes/{recipe_id}/bake`: a version of a recipe baked into the
/// application `app_id` baked from it before, or into a new baked application, a meta-app of the
/// recipe's base open to `users` and `groups`.
pub(super) async fn bake_recipe(
    State(app): State<Shared>,
    Path(recipe_id): Path<String>,
    Admin(user): Admin,
    Document(body): Document,
) -> Result<Response, Response> {
    available(&app)?;
    let recipe = app.bakery.recipe(&recipe_id).ok_or_else(no_recipe)?;
    let taken = request_of(
        "BakeRequest",
        &[
            Field::optional("version", Kind::Int),
            Field::with_default("app_id", Kind::Text, json!("")),
            Field::with_default("name", Kind::Text, json!("")),
            Field::with_default("logo", Kind::Text, json!("")),
            Field::with_default("users", Kind::Texts, json!(["all"])),
            Field::with_default("groups", Kind::Texts, json!(["all"])),
            Field::optional("enabled", Kind::Bool),
        ],
        &body,
    )?;
    let head = recipe["versions"]
        .as_array()
        .and_then(|versions| versions.last())
        .and_then(|version| version["version"].as_i64())
        .unwrap_or_default();
    let number = taken["version"].as_i64().unwrap_or(head);
    let content = bakery::content_of(&version_of(&recipe, number)?);
    let target = taken["app_id"].as_str().unwrap_or_default();
    let linked = |bake: &mut Map<String, Value>, enabled: bool| {
        bake.insert("recipe_id".into(), json!(recipe_id));
        bake.insert("version".into(), json!(number));
        bake.insert("enabled".into(), json!(enabled));
    };
    if !target.is_empty() {
        let existing = app
            .bakery
            .get(target)
            .filter(|bake| bake["recipe_id"] == recipe_id.as_str())
            .ok_or_else(|| bad("The application is not baked from this recipe."))?;
        let mut bake = recipe_of(&app, target, &content).await?;
        let enabled = taken["enabled"]
            .as_bool()
            .unwrap_or(existing["enabled"] != json!(false));
        linked(&mut bake, enabled);
        if enabled {
            start(&app, &bake, true, false, "").await?;
        }
        {
            let mut kept = app.bakery.write();
            kept.bakes
                .insert(target.to_owned(), Value::Object(bake.clone()));
            app.bakery
                .save(&kept)
                .map_err(|error| unwritten(&error).into_response())?;
        }
        let installed = installed(&app, target).await;
        return Ok(answer(
            StatusCode::OK,
            &status_view(&app, &bake, installed.as_ref()),
        ));
    }
    let name = taken["name"].as_str().unwrap_or_default().trim().to_owned();
    let base = app_of(&app, recipe["base_app_id"].as_str().unwrap_or_default()).await?;
    if name.is_empty() {
        return Err(bad("A baked application has a name.").into_response());
    }
    if crate::users::truthy(base.get("is_meta_app")) {
        return Err(bad(
            "A baked application is built on an installed application, not on a baked or laboratory one.",
        )
        .into_response());
    }
    let taken_name = app.catalog.read().await.apps().any(|other| {
        other["name"]
            .as_str()
            .unwrap_or_default()
            .trim()
            .to_lowercase()
            == name.to_lowercase()
    });
    if taken_name {
        return Err(HttpError::new(
            StatusCode::CONFLICT,
            &format!("An application named '{name}' exists already."),
        )
        .into_response());
    }
    // Checked against the base first, so a recipe that cannot be baked leaves no application behind.
    let draft = recipe_of(&app, base["id"].as_str().unwrap_or_default(), &content).await?;
    let plan = builds::plan_for(&app, &draft, true)
        .await
        .map_err(|refusal| refused(refusal, StatusCode::BAD_REQUEST))?;
    let errors = plan.errors();
    if !errors.is_empty() {
        return Err(bad(&errors.join(" ")).into_response());
    }
    let request = json!({
        "name": name, "base_app_id": base["id"], "logo": taken["logo"],
        "users": taken["users"], "groups": taken["groups"],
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
    let mut bake = draft;
    bake.insert("app_id".into(), json!(made_id));
    let enabled = taken["enabled"] != json!(false);
    linked(&mut bake, enabled);
    app.bakery
        .write()
        .bakes
        .insert(made_id.clone(), Value::Object(bake.clone()));
    let started = if enabled {
        start(&app, &bake, true, false, "").await.map(|_| ())
    } else {
        Ok(())
    };
    let saved = started.and_then(|()| {
        let kept = app.bakery.write();
        app.bakery
            .save(&kept)
            .map_err(|error| unwritten(&error).into_response())
    });
    if let Err(refusal) = saved {
        app.bakery.write().bakes.shift_remove(&made_id);
        let _ = super::apps::delete_app(State(app.clone()), Path(made_id), Admin(user)).await;
        return Err(refusal);
    }
    let installed = installed(&app, &made_id).await;
    Ok(answer(
        StatusCode::CREATED,
        &status_view(&app, &bake, installed.as_ref()),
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

/// `DELETE /api/admin/bakery/apps/{app_id}`: a baked application deleted; one baked in place
/// runs its own image again. Its recipe stays.
pub(super) async fn unbake(
    State(app): State<Shared>,
    Path(app_id): Path<String>,
    admin: Admin,
) -> Result<Response, HttpError> {
    if app.bakery.get(&app_id).is_none() {
        return Err(not_baked());
    }
    let meta = installed(&app, &app_id)
        .await
        .is_some_and(|installed| crate::users::truthy(installed.get("is_meta_app")));
    if meta {
        return super::apps::delete_app(State(app), Path(app_id), admin).await;
    }
    app.bakery
        .forget(&app_id)
        .map_err(|error| unwritten(&error))?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// `POST /api/admin/bakery/apps/{app_id}/build`: a baked application baked on this node again
/// now.
pub(super) async fn rebuild(
    State(app): State<Shared>,
    Path(app_id): Path<String>,
    Admin(_): Admin,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Response, Response> {
    let fresh = query_bool(&query, "fresh")?;
    available(&app)?;
    let bake = app.bakery.get(&app_id).ok_or_else(not_baked)?;
    let build = start(&app, &bake, true, fresh, "").await?;
    Ok(answer(StatusCode::OK, &build.view(0)))
}

/// `GET /api/admin/bakery/apps/{app_id}/log`: the output of the last build of a baked
/// application on this node.
pub(super) async fn bake_log(
    State(app): State<Shared>,
    Path(app_id): Path<String>,
    Admin(_): Admin,
) -> Result<Response, HttpError> {
    if app.bakery.get(&app_id).is_none() {
        return Err(not_baked());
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
    let after = super::apps::query_number(query.get("after").map(String::as_str), "after", 0)?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::SignedIn;
    use crate::docker::stand_in::{self, Engine};

    const IMAGE: &str = "lscr.io/linuxserver/firefox:latest";

    fn user(name: &str, group: &str, is_admin: bool) -> SignedIn {
        SignedIn {
            username: name.into(),
            is_admin,
            held: false,
            effective: Map::new(),
            groups: vec![group.into()],
            provider_groups: Vec::new(),
            via: "key".into(),
            expires: None,
            sid: None,
            key_id: None,
            forwarded: false,
        }
    }

    fn document(body: Value) -> Document {
        Document(body.as_object().cloned().unwrap_or_default())
    }

    async fn body_of(response: Response) -> Value {
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("a body");
        serde_json::from_slice(&bytes).expect("JSON")
    }

    async fn listed(app: &Shared, user: SignedIn) -> Vec<String> {
        let answer = super::super::applications::list_applications(State(app.clone()), user).await;
        body_of(answer)
            .await
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|shown| shown["name"].as_str().map(str::to_owned))
            .collect()
    }

    /// A server on a stand-in engine with Firefox open to nobody, and a recipe `tools` of two
    /// versions built on it.
    async fn hidden_parent(state: &std::path::Path) -> (Shared, stand_in::Running) {
        let app = crate::api::tests::start_with(state, &[]);
        let record = json!({
            "id": "firefox", "source": "test", "source_app_id": "firefox", "app_template": "Default",
            "browser_policy": null,
            "users": [], "groups": [], "auto_update": false, "home_directories": false,
            "is_meta_app": false,
            "overrides": { "name": "Firefox", "logo": "", "url": "", "provider": "docker", "provider_config": {
                "image": IMAGE, "port": 3000, "type": "browser", "extensions": [], "nvidia_support": false,
                "dri3_support": false, "url_support": false, "open_support": false,
            } },
        });
        app.catalog
            .write()
            .await
            .set_record(record.as_object().cloned().unwrap_or_default())
            .expect("resolved");
        let version = |number: i64, script: &str| {
            let body = json!({ "family": "debian", "steps": [{ "id": "s", "kind": "run", "script": script }] });
            let mut content = bakery::content(body.as_object().expect("an object")).expect("one");
            content.insert("version".into(), json!(number));
            content.insert("saved_at".into(), json!(0.0));
            content
        };
        app.bakery.write().recipes.insert(
            "tools".into(),
            json!({ "id": "tools", "name": "Tools", "base_app_id": "firefox",
                    "versions": [version(1, "echo one"), version(2, "echo two")] }),
        );
        let engine = Engine {
            images: [(IMAGE.to_owned(), "sha256:base1".to_owned())].into(),
            ..Engine::default()
        };
        (app, stand_in::start(engine).await)
    }

    #[tokio::test]
    async fn variants_of_a_hidden_application_are_each_open_to_a_group() {
        let state = tempfile::tempdir().expect("a directory");
        let (app, _engine) = hidden_parent(state.path()).await;
        for (name, group) in [("Variant A", "x"), ("Variant B", "y")] {
            let baked = bake_recipe(
                State(app.clone()),
                Path("tools".into()),
                Admin(user("root", "default", true)),
                document(json!({ "name": name, "users": [], "groups": [group] })),
            )
            .await
            .expect("baked");
            assert_eq!(baked.status(), StatusCode::CREATED);
        }
        assert_eq!(listed(&app, user("ann", "x", false)).await, ["Variant A"]);
        assert_eq!(listed(&app, user("ben", "y", false)).await, ["Variant B"]);
        assert!(listed(&app, user("cat", "default", false)).await.is_empty());

        // Baked again, an application stays open to whom it was.
        let variant = app.bakery.ids().into_iter().next().expect("baked");
        let again = bake_recipe(
            State(app.clone()),
            Path("tools".into()),
            Admin(user("root", "default", true)),
            document(json!({ "app_id": variant, "version": 1 })),
        )
        .await
        .expect("baked");
        assert_eq!(again.status(), StatusCode::OK);
        assert_eq!(listed(&app, user("ann", "x", false)).await, ["Variant A"]);
        assert!(listed(&app, user("cat", "default", false)).await.is_empty());
    }

    #[tokio::test]
    async fn a_recipe_is_read_with_what_each_version_builds() {
        let state = tempfile::tempdir().expect("a directory");
        let (app, _engine) = hidden_parent(state.path()).await;
        let read = kept_recipe(
            State(app),
            Path("tools".into()),
            Admin(user("root", "default", true)),
        )
        .await
        .expect("kept");
        let recipe = body_of(read).await;
        let scripts: Vec<&Value> = recipe["versions"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|version| &version["steps"][0]["script"])
            .collect();
        assert_eq!(scripts, ["echo one", "echo two"]);
    }
}
