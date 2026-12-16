// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The brand as the pages read it and as an administrator sets it, as the Python server's
//! `routers/branding.py` answers: the pictures are public, a signed-in user reads the brand their
//! request wears, and administrators read every brand and write the record and the pictures.

use std::collections::HashMap;

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::Value;

use super::{Admin, Document, HttpError, Shared, SignedIn, answer, header_text};
use crate::branding::Refused;
use crate::form::{self, Field, Kind};

fn refused(refused: Refused) -> HttpError {
    let status = StatusCode::from_u16(refused.0).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    if status.is_server_error() {
        return super::accounts::internal(&refused.1);
    }
    HttpError::new(status, &refused.1)
}

fn views(app: &Shared) -> Response {
    let brand = app
        .brand
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    answer(StatusCode::OK, &brand.views())
}

fn brand_query(query: &HashMap<String, String>, name: &str) -> String {
    query.get(name).cloned().unwrap_or_default()
}

/// `GET /api/branding`: the brand the caller's request wears.
pub(super) async fn get_branding(
    State(app): State<Shared>,
    headers: HeaderMap,
    user: SignedIn,
) -> Response {
    let brand = app
        .brand
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let chosen = brand.choose(
        header_text(&headers, "host").unwrap_or_default(),
        &user.groups,
    );
    answer(StatusCode::OK, &brand.view(&chosen))
}

fn picture(
    app: &Shared,
    kind: &str,
    query: &HashMap<String, String>,
) -> Result<Response, HttpError> {
    let brand = app
        .brand
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (data, media_type) = brand
        .image_bytes(kind, &brand_query(query, "b"))
        .ok_or_else(|| HttpError::new(StatusCode::NOT_FOUND, "No such picture."))?;
    Ok((
        [
            (header::CONTENT_TYPE, HeaderValue::from_static(media_type)),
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
        .into_response())
}

/// The brand's own logo, as `/api/branding/logo` serves it; none where none was uploaded.
pub(super) fn brand_logo(app: &Shared) -> Option<Response> {
    picture(app, "logo", &HashMap::new()).ok()
}

/// `GET /api/branding/logo`: the variant's logo `b` names where it has one, else the brand's.
pub(super) async fn logo(
    State(app): State<Shared>,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Response, HttpError> {
    picture(&app, "logo", &query)
}

/// `GET /api/branding/wallpaper`: as [`logo`], for the wallpaper.
pub(super) async fn wallpaper(
    State(app): State<Shared>,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Response, HttpError> {
    picture(&app, "wallpaper", &query)
}

/// `GET /api/admin/branding`: the brand itself and then every variant.
pub(super) async fn read_brands(State(app): State<Shared>, _admin: Admin) -> Response {
    views(&app)
}

/// What the Python server answers with a 500 (its model raising inside the route), refused.
fn unprocessable(why: &str) -> HttpError {
    HttpError::new(StatusCode::UNPROCESSABLE_ENTITY, why)
}

/// `PUT /api/admin/branding`: the record replaced, variants included.
pub(super) async fn write_branding(
    State(app): State<Shared>,
    _admin: Admin,
    Document(body): Document,
) -> Result<Response, HttpError> {
    let record = crate::branding::validate(&body).map_err(|why| unprocessable(&why))?;
    app.brand
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .save(record)
        .map_err(|error| super::accounts::internal(&error.to_string()))?;
    Ok(views(&app))
}

/// `DELETE /api/admin/branding`: the record and the pictures removed.
pub(super) async fn reset_branding(
    State(app): State<Shared>,
    _admin: Admin,
) -> Result<Response, HttpError> {
    app.brand
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .reset()
        .map_err(|error| super::accounts::internal(&error.to_string()))?;
    Ok(views(&app))
}

/// `POST /api/admin/branding/{kind}`: a logo or wallpaper kept, for the variant `brand` names or
/// the brand itself.
pub(super) async fn upload_picture(
    State(app): State<Shared>,
    Path(kind): Path<String>,
    Query(query): Query<HashMap<String, String>>,
    _admin: Admin,
    Document(body): Document,
) -> Result<Response, HttpError> {
    let upload = form::validate(
        "BrandImageUpload",
        &[Field::required("data", Kind::Text).length(0, 12_000_000)],
        &body,
    )
    .map_err(|why| unprocessable(&why))?;
    let data = upload
        .get("data")
        .and_then(Value::as_str)
        .unwrap_or_default();
    app.brand
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .save_image(&kind, data, &brand_query(&query, "brand"))
        .map_err(refused)?;
    Ok(views(&app))
}

/// `DELETE /api/admin/branding/{kind}`: a logo or wallpaper removed.
pub(super) async fn delete_picture(
    State(app): State<Shared>,
    Path(kind): Path<String>,
    Query(query): Query<HashMap<String, String>>,
    _admin: Admin,
) -> Result<Response, HttpError> {
    app.brand
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove_image(&kind, &brand_query(&query, "brand"))
        .map_err(refused)?;
    Ok(views(&app))
}
