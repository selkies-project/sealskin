// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The dashboards as a user's home page reads them and as an administrator lays them out, as
//! the Python server's `routers/dashboards.py` answers.
//!
//! A signed-in user reads their dashboards and asks for the data of the widgets on the page in
//! one request, on every lane; the body of a user's request is read before its credential, as
//! FastAPI resolves the route's dependencies. An administrator reads and replaces the
//! dashboards and the widget library, uploads icons, and tries a widget before saving it. An
//! uploaded icon is public by its hash, as an `img` tag carries no sign-in.

use axum::extract::{FromRequest, FromRequestParts, Path, Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value, json};

use super::{Admin, Document, HttpError, Shared, SignedIn, answer};
use crate::check::{self, Fault};
use crate::dashboards::{self, Refused, Viewer};
use crate::widgets::{self, Failure, Sources};

/// The paths of these routes, with the methods of the first registered on each.
pub(super) const ROUTES: &[(&str, &str)] = &[
    ("/api/dashboard/icons/{}", "GET"),
    ("/api/dashboard", "GET"),
    ("/api/dashboard/data", "POST"),
    ("/api/dashboard/places", "POST"),
    ("/api/dashboard/icons", "POST"),
    ("/api/dashboard/site-icon", "POST"),
    ("/api/admin/dashboards/icons", "POST"),
    ("/api/admin/dashboards", "GET"),
    ("/api/admin/dashboards/boards", "PUT"),
    ("/api/admin/dashboards/widgets", "PUT"),
    ("/api/admin/dashboards/widgets/test", "POST"),
    ("/api/admin/dashboards/widgets/homepage", "POST"),
];

/// Widgets one request may ask the data of.
const MAX_ITEMS: usize = 60;

pub(super) fn sources(app: &Shared) -> Sources {
    Sources {
        weather: app.settings.weather_url.clone(),
        stocks: app.settings.stocks_url.clone(),
        geocoding: app.settings.geocoding_url.clone(),
        secrets: app.settings.widget_secrets_path.clone(),
    }
}

fn viewer(user: &SignedIn) -> Viewer<'_> {
    Viewer {
        username: &user.username,
        is_admin: user.is_admin,
        groups: &user.groups,
        effective: &user.effective,
    }
}

fn brand_links(app: &Shared) -> Vec<Map<String, Value>> {
    app.brand
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .links()
}

fn unprocessable(why: &str) -> HttpError {
    HttpError::new(StatusCode::UNPROCESSABLE_ENTITY, why)
}

fn first_fault(fault: &Fault) -> HttpError {
    unprocessable(&fault.words())
}

fn refused(refused: Refused) -> HttpError {
    match refused {
        Refused::Invalid(why) => unprocessable(&why),
        Refused::Failed(error) => super::accounts::internal(&error.to_string()),
    }
}

/// A user's request: its body, then its credential, as the route's dependencies run.
async fn body_then_user(
    app: &Shared,
    request: Request,
) -> Result<(Map<String, Value>, SignedIn), HttpError> {
    let (mut parts, body) = request.into_parts();
    let Document(document) =
        Document::from_request(Request::from_parts(parts.clone(), body), app).await?;
    let user = SignedIn::from_request_parts(&mut parts, app).await?;
    Ok((document, user))
}

/// `GET /api/dashboard`: the caller's dashboards, the widgets they may place, and what they may
/// change.
pub(super) async fn get_dashboard(State(app): State<Shared>, user: SignedIn) -> Response {
    let links = brand_links(&app);
    answer(StatusCode::OK, &app.dashboards.view(&viewer(&user), &links))
}

/// `POST /api/dashboard/data`: what each widget asked for shows, by the key the page gave it.
pub(super) async fn widget_data(
    State(app): State<Shared>,
    request: Request,
) -> Result<Response, HttpError> {
    let (body, user) = body_then_user(&app, request).await?;
    let items = check::list(&body, "items", None, 0, MAX_ITEMS, check::as_object)
        .map_err(|fault| first_fault(&fault))?;
    let fresh = check::switch(&body, "fresh", false).map_err(|fault| first_fault(&fault))?;
    let items: Vec<Map<String, Value>> = items
        .into_iter()
        .filter(|item| {
            item.get("key")
                .and_then(Value::as_str)
                .is_some_and(|key| key.chars().count() <= 120)
        })
        .collect();
    let sources = sources(&app);
    let shown = viewer(&user);
    let answers = futures_util::future::join_all(
        items
            .iter()
            .map(|item| app.dashboards.data_for(&sources, &shown, item, fresh)),
    )
    .await;
    let mut results = Map::new();
    for (item, answer) in items.iter().zip(answers) {
        results.insert(item["key"].as_str().unwrap_or_default().to_owned(), answer);
    }
    Ok(answer(StatusCode::OK, &json!({ "results": results })))
}

/// `POST /api/dashboard/places`: the places a name may mean, for a weather widget's form.
pub(super) async fn find_places(
    State(app): State<Shared>,
    request: Request,
) -> Result<Response, HttpError> {
    let (body, user) = body_then_user(&app, request).await?;
    if app.dashboards.policy(&viewer(&user))["customize"] != true {
        return Err(HttpError::new(
            StatusCode::FORBIDDEN,
            "Your administrator has turned off changes to the page.",
        ));
    }
    let name =
        check::text(&body, "name", None, 0, 80, None).map_err(|fault| first_fault(&fault))?;
    match widgets::places(&sources(&app), &name).await {
        Ok(places) => Ok(answer(StatusCode::OK, &json!({ "places": places }))),
        Err(Failure::Widget(why)) => Err(HttpError::new(StatusCode::BAD_GATEWAY, &why)),
        Err(Failure::Broken(why)) => Ok(super::apps::unhandled(&why)),
    }
}

/// `GET /api/dashboard/icons/{name}`: an uploaded icon, cached for a year under its hash.
pub(super) async fn icon(State(app): State<Shared>, Path(name): Path<String>) -> Response {
    let Some(data) = app.dashboards.icon(&name) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    (
        [
            (header::CONTENT_TYPE, HeaderValue::from_static("image/png")),
            (
                header::CACHE_CONTROL,
                HeaderValue::from_static("public, max-age=31536000, immutable"),
            ),
            (
                header::X_CONTENT_TYPE_OPTIONS,
                HeaderValue::from_static("nosniff"),
            ),
        ],
        data,
    )
        .into_response()
}

/// `POST /api/dashboard/icons`: where the page loads each icon pack name from.
pub(super) async fn pack_icons(
    State(app): State<Shared>,
    request: Request,
) -> Result<Response, HttpError> {
    let (body, _user) = body_then_user(&app, request).await?;
    let names = check::list(&body, "names", None, 0, 200, check::as_text)
        .map_err(|fault| first_fault(&fault))?;
    Ok(answer(
        StatusCode::OK,
        &json!({ "images": dashboards::pack_images(&names) }),
    ))
}

/// `POST /api/dashboard/site-icon`: a site's own icon as a data URL, for a link tile; a user's
/// site is read on the public internet alone.
pub(super) async fn site_icon(
    State(app): State<Shared>,
    request: Request,
) -> Result<Response, HttpError> {
    let (body, user) = body_then_user(&app, request).await?;
    if !(user.is_admin || app.dashboards.policy(&viewer(&user))["links"] == true) {
        return Err(HttpError::new(
            StatusCode::FORBIDDEN,
            "Your administrator has turned off links of your own.",
        ));
    }
    let url =
        check::text(&body, "url", None, 0, 2000, None).map_err(|fault| first_fault(&fault))?;
    let data = dashboards::site_icon(&url, !user.is_admin)
        .await
        .map_err(|why| HttpError::new(StatusCode::NOT_FOUND, &why))?;
    Ok(answer(StatusCode::OK, &json!({ "data": data })))
}

/// `POST /api/admin/dashboards/icons`: an uploaded picture kept as an icon for the tiles.
pub(super) async fn upload_icon(
    State(app): State<Shared>,
    Admin(_): Admin,
    Document(body): Document,
) -> Result<Response, HttpError> {
    let data = check::text(&body, "data", None, 0, 1_400_000, None)
        .map_err(|fault| first_fault(&fault))?;
    let name = app.dashboards.save_icon(&data).map_err(refused)?;
    Ok(answer(
        StatusCode::OK,
        &json!({ "icon": name, "image": dashboards::icon_image(&name) }),
    ))
}

/// `GET /api/admin/dashboards`: the dashboards and the library as kept, the secrets this node
/// holds by name, the link schemes, the widget types, and the groups.
pub(super) async fn read_dashboards(State(app): State<Shared>, Admin(_): Admin) -> Response {
    let mut groups: Vec<String> = app
        .users
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .groups()
        .keys()
        .cloned()
        .collect();
    groups.push(crate::users::DEFAULT_GROUP.to_owned());
    groups.sort();
    groups.dedup();
    answer(
        StatusCode::OK,
        &json!({
            "boards": app.dashboards.boards(),
            "widgets": app.dashboards.library(),
            "secrets": widgets::secret_names(&app.settings.widget_secrets_path),
            "schemes": app.dashboards.schemes(),
            "types": widgets::TYPES,
            "groups": groups,
        }),
    )
}

/// `PUT /api/admin/dashboards/boards`: the dashboards replaced.
pub(super) async fn write_boards(
    State(app): State<Shared>,
    Admin(_): Admin,
    Document(body): Document,
) -> Result<Response, HttpError> {
    let boards = dashboards::boards_body(&body, app.dashboards.schemes())
        .map_err(|why| unprocessable(&why))?;
    app.dashboards.save_boards(&boards).map_err(refused)?;
    Ok(answer(
        StatusCode::OK,
        &json!({ "boards": app.dashboards.boards() }),
    ))
}

/// `PUT /api/admin/dashboards/widgets`: the widget library replaced.
pub(super) async fn write_library(
    State(app): State<Shared>,
    Admin(_): Admin,
    Document(body): Document,
) -> Result<Response, HttpError> {
    let library = dashboards::library_body(&body).map_err(|why| unprocessable(&why))?;
    app.dashboards.save_library(&library).map_err(refused)?;
    Ok(answer(
        StatusCode::OK,
        &json!({ "widgets": app.dashboards.library() }),
    ))
}

/// `POST /api/admin/dashboards/widgets/test`: a widget read as configured, without saving it.
pub(super) async fn test_widget(
    State(app): State<Shared>,
    Admin(_): Admin,
    Document(body): Document,
) -> Result<Response, HttpError> {
    let kind = check::text(&body, "type", None, 0, usize::MAX, None)
        .map_err(|fault| first_fault(&fault))?;
    let config = match body.get("config") {
        None => Map::new(),
        Some(config) => {
            check::as_object(config).map_err(|fault| first_fault(&fault.under("config")))?
        }
    };
    let config =
        widgets::validate(&kind, &Value::Object(config)).map_err(|why| unprocessable(&why))?;
    let shown = app
        .dashboards
        .cache
        .data(&sources(&app), &kind, &config, 0, false, true)
        .await;
    Ok(answer(StatusCode::OK, &shown))
}

/// `POST /api/admin/dashboards/widgets/homepage`: a Homepage `customapi` widget definition made
/// an `api` widget's configuration.
pub(super) async fn import_homepage(
    Admin(_): Admin,
    Document(body): Document,
) -> Result<Response, HttpError> {
    let text =
        check::text(&body, "text", None, 0, 20_000, None).map_err(|fault| first_fault(&fault))?;
    let made = widgets::from_homepage(&text).map_err(|why| unprocessable(&why))?;
    Ok(answer(StatusCode::OK, &made))
}
