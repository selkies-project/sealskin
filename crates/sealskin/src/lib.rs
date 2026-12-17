// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The `sealskin` server: the API a key-file client, the web app, and the proxy reach, answered as
//! the Python server it replaces answered it, which the parity scenarios under `tests/parity`,
//! recorded from that server, hold it to.

pub mod api;
pub mod app_icons;
pub mod application_keys;
pub mod audit;
pub mod backend;
pub mod bakery;
pub mod branding;
pub mod browser_policies;
pub mod catalog;
pub mod check;
pub mod cluster;
pub mod collaboration;
pub mod collaboration_profiles;
pub mod config_store;
pub mod dashboards;
pub mod docker;
pub mod e2ee;
pub mod fetch;
pub mod filecrypt;
pub mod filesync;
pub mod form;
pub mod fsutil;
pub mod homes;
pub mod jwt;
pub mod keys;
pub mod kubernetes;
pub mod launch;
pub mod logging;
pub mod logos;
pub mod mimetypes;
pub mod persistence;
pub mod pillow;
pub mod pod_overlays;
pub mod prootapps;
pub mod provider;
pub mod quota;
pub mod registries;
pub mod running;
pub mod server;
pub mod settings;
pub mod sso;
pub mod storage_usage;
pub mod store;
pub mod users;
pub mod vpn;
pub mod webclient;
pub mod widgets;
pub mod xml;
/// YAML as the Python server reads and writes it (`sealskin-yaml`).
pub mod yaml {
    pub use sealskin_yaml::*;

    #[cfg(test)]
    mod tests;
}
