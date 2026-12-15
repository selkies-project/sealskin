// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The application templates as an administrator or a template editor keeps them, as the Python
//! server's `routers/admin.py` answers under `/api/admin/apps/templates`.

use axum::extract::{FromRequestParts, Path, State};
use axum::http::StatusCode;
use axum::http::request::Parts;
use axum::response::{IntoResponse, Response};
use serde_json::Value;

use super::{Document, HttpError, Shared, SignedIn, answer};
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
