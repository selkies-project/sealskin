// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Where the routes of the dashboards, browser policies, collaboration profiles, and PRoot Apps
//! catalogs are registered: the administrators' under `announce_changes`, a user's sealed, the
//! uploaded icons public; and their paths, for Starlette's `allow`.

use axum::Router;
use axum::routing::{get, post, put};

use super::{Shared, dashboards, policies, profiles, proot};

/// The paths of these routes, with the methods of the first registered on each.
pub(super) fn routes() -> impl Iterator<Item = &'static (&'static str, &'static str)> {
    profiles::ROUTES
        .iter()
        .chain(policies::ROUTES)
        .chain(proot::ROUTES)
        .chain(dashboards::ROUTES)
}

/// The administrators' routes of the dashboards, browser policies, collaboration profiles, and
/// PRoot Apps catalogs.
pub(super) fn admin_routes() -> Router<Shared> {
    Router::new()
        .route(
            "/api/admin/collaboration-profiles",
            get(profiles::list_profiles).post(profiles::create_profile),
        )
        .route(
            "/api/admin/collaboration-profiles/{profile_id}",
            put(profiles::update_profile).delete(profiles::delete_profile),
        )
        .route(
            "/api/admin/browser-policies",
            get(policies::list_policies).post(policies::create_policy),
        )
        .route(
            "/api/admin/browser-policies/catalog/{engine}",
            get(policies::get_catalog),
        )
        .route(
            "/api/admin/browser-policies/{policy_id}",
            put(policies::update_policy).delete(policies::delete_policy),
        )
        .route(
            "/api/admin/proot/catalogs",
            get(proot::list_catalogs).post(proot::create_catalog),
        )
        .route("/api/admin/proot/remote", get(proot::list_remote))
        .route(
            "/api/admin/proot/catalogs/{catalog_id}",
            put(proot::update_catalog).delete(proot::delete_catalog),
        )
        .route(
            "/api/admin/proot/catalogs/{catalog_id}/update",
            post(proot::refresh_catalog),
        )
        .route("/api/admin/dashboards/icons", post(dashboards::upload_icon))
        .route("/api/admin/dashboards", get(dashboards::read_dashboards))
        .route(
            "/api/admin/dashboards/boards",
            put(dashboards::write_boards),
        )
        .route(
            "/api/admin/dashboards/widgets",
            put(dashboards::write_library),
        )
        .route(
            "/api/admin/dashboards/widgets/test",
            post(dashboards::test_widget),
        )
        .route(
            "/api/admin/dashboards/widgets/homepage",
            post(dashboards::import_homepage),
        )
}

/// The dashboards' routes a signed-in user calls.
pub(super) fn user_routes() -> Router<Shared> {
    Router::new()
        .route("/api/dashboard", get(dashboards::get_dashboard))
        .route("/api/dashboard/data", post(dashboards::widget_data))
        .route("/api/dashboard/places", post(dashboards::find_places))
        .route("/api/dashboard/icons", post(dashboards::pack_icons))
        .route("/api/dashboard/site-icon", post(dashboards::site_icon))
}

/// The routes anyone may call: an uploaded icon, public by its hash as an `img` tag carries no
/// sign-in.
pub(super) fn public_routes() -> Router<Shared> {
    Router::new().route("/api/dashboard/icons/{name}", get(dashboards::icon))
}
