// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Launches and their progress.

use axum::Router;
use axum::extract::{Path as Param, State};
use axum::http::StatusCode;
use axum::response::Response;
use axum::routing::get;

use super::super::{HttpError, Shared, SignedIn, answer};

pub(super) fn routes() -> Router<Shared> {
    Router::new().route("/api/launch/progress/{launch_id}", get(progress))
}

/// `GET /api/launch/progress/{launch_id}`: where a launch the caller named is.
async fn progress(
    State(app): State<Shared>,
    user: SignedIn,
    Param(launch_id): Param<String>,
) -> Result<Response, HttpError> {
    app.running
        .progress(&launch_id, &user.username)
        .map(|view| answer(StatusCode::OK, &view))
        .ok_or_else(|| HttpError::new(StatusCode::NOT_FOUND, "No such launch."))
}
