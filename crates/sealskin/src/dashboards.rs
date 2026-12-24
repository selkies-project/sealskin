// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Dashboards: the home pages an administrator lays out for users, and the widget library they
//! draw on, as the Python server's `dashboards` keeps them.
//!
//! A dashboard is a named page with one grid, [`COLUMNS`] cells wide, every tile at a column and
//! a row, so many cells wide and high: an application, a link, a bundle of links opened
//! together, a widget, a heading, or the page's own catalog of applications (`apps`). Each
//! dashboard names the users and groups it is for; a user gets every one that names them, in the
//! administrator's order, and where none does, [`Dashboards::default_board`]: the brand's links
//! and the applications.
//!
//! The dashboards are `dashboards/boards.yml`, the widget library `dashboards/widgets.yml`, and
//! the pictures an administrator uploads `dashboards/icons/<hash>.png`, read at start and after
//! every change of this server's. A link is `http`, `https`, or a scheme
//! `dashboard_link_schemes` lists, never one of [`SCHEMES_NEVER`]; `{username}` in it is the
//! signed-in user's name, percent-encoded whole. A tile's icon is Font Awesome classes, a name
//! from one of the icon packs, an uploaded picture (`icon:<hash>`), or an `https` address, every
//! picture served by this node (`logos`). What the server enforces is what reaches it: a
//! widget's data is read only for a user the widget names, a link's status only for a user its
//! dashboard names, and a user's own widget only where the settings allow one.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, RwLock};

use base64::Engine as _;
use regex::Regex;
use serde_json::{Map, Value, json};

use crate::check::{self, Checked, Fault};
use crate::config_store::python_str;
use crate::persistence;
use crate::widgets::{self, Cache, Sources};

const BOARDS_NAME: &str = "boards.yml";
const WIDGETS_NAME: &str = "widgets.yml";
/// Schemes no link may have: the browser runs or reads them inside the page.
pub const SCHEMES_NEVER: [&str; 15] = [
    "javascript",
    "data",
    "vbscript",
    "blob",
    "file",
    "about",
    "view-source",
    "filesystem",
    "chrome",
    "chrome-extension",
    "moz-extension",
    "resource",
    "jar",
    "ws",
    "wss",
];
const WEB_SCHEMES: [&str; 2] = ["http", "https"];
const ID: &str = r"^[A-Za-z0-9_-]{1,48}$";
/// Icon packs by prefix: where this node fetches the icon a name stands for.
const ICON_PACKS: [(&str, &str); 4] = [
    (
        "di",
        "https://cdn.jsdelivr.net/gh/homarr-labs/dashboard-icons/png/{name}.png",
    ),
    (
        "sh",
        "https://cdn.jsdelivr.net/gh/selfhst/icons/png/{name}.png",
    ),
    ("si", "https://cdn.simpleicons.org/{name}/white"),
    (
        "mdi",
        "https://cdn.jsdelivr.net/npm/@mdi/svg/svg/{name}.svg",
    ),
];
const ICONS_DIR: &str = "icons";
/// Where an uploaded icon is served.
pub const ICON_ROUTE: &str = "/api/dashboard/icons/";
/// Bytes an uploaded icon may be at most.
pub const ICON_BYTES: usize = 1_000_000;
/// Pixels of an icon's longer edge once kept.
pub const ICON_EDGE: u32 = 192;
/// Cells a dashboard's grid is wide.
pub const COLUMNS: i64 = 12;
const MAX_ROWS: i64 = 8;
const MAX_TILES: usize = 300;
const USERNAME_TOKEN: &str = "{username}";
const MAX_BOARDS: usize = 50;
const MAX_WIDGETS: usize = 200;

static SCHEME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^([A-Za-z][A-Za-z0-9+.-]*):").expect("a pattern"));
static ICON: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:(?:fa[sbrl]? )?fa-[a-z0-9-]+)$").expect("a pattern"));
static PACK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:(di|sh|si|mdi)-([a-z0-9][a-z0-9-]{0,60}))$").expect("a pattern")
});
static UPLOADED: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^icon:([0-9a-f]{16})$").expect("a pattern"));
static HOSTED: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^https?://[^/?#]+.*$").expect("a pattern"));
static IDENTIFIER: LazyLock<Regex> = LazyLock::new(|| Regex::new(ID).expect("a pattern"));

/// The schemes a link may have: the web's, and those `dashboard_link_schemes` lists.
#[must_use]
pub fn link_schemes(setting: &str) -> Vec<String> {
    let named = Regex::new(r"^[a-z][a-z0-9+.-]*$").expect("a pattern");
    let mut schemes: Vec<String> = WEB_SCHEMES
        .iter()
        .map(|scheme| (*scheme).to_owned())
        .collect();
    for name in setting.split(',') {
        let name = name.trim().to_lowercase();
        let name = name.trim_end_matches(':');
        if named.is_match(name)
            && !SCHEMES_NEVER.contains(&name)
            && !schemes.iter().any(|known| known == name)
        {
            schemes.push(name.to_owned());
        }
    }
    schemes
}

/// A link trimmed, or why a tile may not carry it; `web_only` takes `http` and `https` alone, as
/// a link opened in a session or in the page's own tab must be.
///
/// # Errors
///
/// No address, a scheme not allowed, or a web address naming no host.
pub fn check_link(url: &str, web_only: bool, schemes: &[String]) -> Result<String, String> {
    let url = url.trim();
    if url.is_empty()
        || url.chars().count() > 2000
        || url.chars().any(|ch| ch <= ' ' || ch == '\u{7f}')
    {
        return Err("A link is an address without spaces, at most 2000 characters.".into());
    }
    let scheme = SCHEME
        .captures(url)
        .map(|found| found[1].to_lowercase())
        .unwrap_or_default();
    let allowed: Vec<String> = if web_only {
        WEB_SCHEMES
            .iter()
            .map(|scheme| (*scheme).to_owned())
            .collect()
    } else {
        schemes.to_vec()
    };
    if !allowed.contains(&scheme) {
        let named: Vec<String> = allowed.iter().map(|name| format!("{name}:")).collect();
        return Err(format!("A link starts with one of: {}.", named.join(", ")));
    }
    if WEB_SCHEMES.contains(&scheme.as_str()) && !HOSTED.is_match(url) {
        return Err("A web link names a host.".into());
    }
    Ok(url.to_owned())
}

fn icon_shape(value: &str) -> Result<String, String> {
    let value = value.split_whitespace().collect::<Vec<_>>().join(" ");
    let https = value.starts_with("https://")
        && value.len() > "https://".len()
        && !value.contains(char::is_whitespace);
    if !value.is_empty()
        && !(ICON.is_match(&value) || PACK.is_match(&value) || UPLOADED.is_match(&value) || https)
    {
        return Err("An icon is a Font Awesome class, a name such as di-plex or si-github, an uploaded picture, or an https address.".into());
    }
    Ok(value)
}

/// Where a page loads an icon's picture from, on this server; empty for Font Awesome classes.
#[must_use]
pub fn icon_image(icon: &str) -> String {
    if let Some(pack) = PACK.captures(icon) {
        let template = ICON_PACKS
            .iter()
            .find(|(prefix, _)| *prefix == &pack[1])
            .map_or("", |(_, template)| template);
        return crate::logos::local(&template.replace("{name}", &pack[2]), false);
    }
    if let Some(uploaded) = UPLOADED.captures(icon) {
        return format!("{ICON_ROUTE}{}", &uploaded[1]);
    }
    if icon.starts_with("https://") {
        crate::logos::local(icon, false)
    } else {
        String::new()
    }
}

fn pattern_text(
    body: &Map<String, Value>,
    name: &str,
    default: &str,
    pattern: &str,
) -> Checked<String> {
    check::text(body, name, Some(default), 0, usize::MAX, Some(pattern))
}

/// A tile of a dashboard's grid, held to its kind and to the grid.
fn tile(value: &Value, schemes: &[String]) -> Checked<Map<String, Value>> {
    let body = check::as_model(value, "Tile")?;
    let id = check::text(body, "id", None, 0, usize::MAX, Some(ID))?;
    let kind = check::text(
        body,
        "kind",
        None,
        0,
        usize::MAX,
        Some("^(app|link|bundle|widget|heading|apps)$"),
    )?;
    let mut x = check::integer(body, "x", Some(0), 0, COLUMNS - 1)?;
    let y = check::integer(body, "y", Some(0), 0, 2000)?;
    let mut w = check::integer(body, "w", Some(1), 1, COLUMNS)?;
    let mut h = check::integer(body, "h", Some(1), 1, MAX_ROWS)?;
    let name = check::text(body, "name", Some(""), 0, 80, None)?;
    let app = check::text(body, "app", Some(""), 0, 200, None)?;
    let mut url = check::text(body, "url", Some(""), 0, 2000, None)?;
    let mut urls = check::list(body, "urls", Some(Vec::new()), 0, 20, check::as_text)?;
    let open = pattern_text(body, "open", "tab", "^(tab|same|isolated)$")?;
    let icon = check::text(body, "icon", Some(""), 0, 300, None)?;
    let icon = icon_shape(&icon).map_err(|why| Fault::value(&why).under("icon"))?;
    let description = check::text(body, "description", Some(""), 0, 200, None)?;
    let widget = check::text(body, "widget", Some(""), 0, 48, None)?;
    let scale = pattern_text(body, "scale", "m", "^(s|m|l)$")?;
    let mut status = check::switch(body, "status", false)?;
    let mut vpn = pattern_text(body, "vpn", "", "^[A-Za-z0-9_-]{0,64}$")?;
    let mut vpn_endpoint = pattern_text(body, "vpn_endpoint", "", "^[A-Za-z0-9_-]{0,64}$")?;
    let refused = |why: &str| Fault::value(why);
    if kind == "apps" {
        (x, w, h) = (0, COLUMNS, 1);
    }
    w = w.min(COLUMNS - x);
    if kind == "app" && app.is_empty() {
        return Err(refused("An application tile names its application."));
    }
    if kind == "link" {
        url = check_link(&url, open != "tab", schemes).map_err(|why| refused(&why))?;
        let lowered = url.to_lowercase();
        status = status && (lowered.starts_with("http://") || lowered.starts_with("https://"));
    } else {
        status = false;
    }
    if kind != "link" || open != "isolated" {
        vpn.clear();
        vpn_endpoint.clear();
    }
    if kind == "bundle" {
        urls = urls
            .iter()
            .map(|url| check_link(url, true, schemes))
            .collect::<Result<_, _>>()
            .map_err(|why| refused(&why))?;
        if urls.is_empty() {
            return Err(refused("A bundle holds at least one link."));
        }
    }
    if matches!(kind.as_str(), "link" | "bundle" | "heading") && name.trim().is_empty() {
        return Err(refused("The tile needs a name."));
    }
    if kind == "widget" && !IDENTIFIER.is_match(&widget) {
        return Err(refused("A widget tile names a widget of the library."));
    }
    Ok(object(json!({
        "id": id, "kind": kind, "x": x, "y": y, "w": w, "h": h, "name": name, "app": app,
        "url": url, "urls": urls, "open": open, "icon": icon, "description": description,
        "widget": widget, "scale": scale, "status": status, "vpn": vpn,
        "vpn_endpoint": vpn_endpoint,
    })))
}

fn look(value: &Value) -> Checked<Map<String, Value>> {
    let body = check::as_model(value, "Look")?;
    Ok(object(json!({
        "style": pattern_text(body, "style", "solid", "^(solid|glass|flat)$")?,
        "labels": check::switch(body, "labels", true)?,
        "density": pattern_text(body, "density", "normal", "^(compact|normal|roomy)$")?,
        "width": pattern_text(body, "width", "normal", "^(normal|wide)$")?,
    })))
}

/// Python's `int()` of a value a hand-written record holds.
fn python_int(value: &Value) -> Result<i64, String> {
    match value {
        Value::Bool(flag) => Ok(i64::from(*flag)),
        Value::Number(number) => number
            .as_i64()
            .or_else(|| {
                #[expect(clippy::cast_possible_truncation, reason = "Python's int() of a float")]
                let whole = number.as_f64().map(|float| float.trunc() as i64);
                whole
            })
            .ok_or_else(|| "cannot convert float to integer".to_owned()),
        Value::String(text) => text.trim().parse::<i64>().map_err(|_| {
            format!(
                "invalid literal for int() with base 10: {}",
                crate::users::python_repr(text)
            )
        }),
        other => Err(format!(
            "int() argument must be a string, a bytes-like object or a real number, not '{}'",
            match other {
                Value::Array(_) => "list",
                Value::Object(_) => "dict",
                _ => "NoneType",
            }
        )),
    }
}

/// The tiles of a dashboard kept as sections of ordered tiles, each given a place in reading
/// order.
fn from_sections(sections: &Value) -> Result<Vec<Value>, String> {
    let mut tiles = Vec::new();
    let mut row = 0;
    for section in sections.as_array().into_iter().flatten() {
        let Some(section) = section.as_object() else {
            continue;
        };
        let id = section.get("id").cloned().unwrap_or(Value::Null);
        match section.get("kind").and_then(Value::as_str) {
            Some("sessions") => continue,
            Some("apps") => {
                tiles.push(json!({ "id": id, "kind": "apps", "y": row }));
                row += 1;
                continue;
            }
            _ => {}
        }
        if crate::users::truthy(section.get("name")) {
            tiles.push(json!({
                "id": id, "kind": "heading", "name": section["name"], "x": 0, "y": row, "w": COLUMNS,
            }));
            row += 1;
        }
        let (mut column, mut height) = (0, 0);
        let listed = section
            .get("tiles")
            .filter(|tiles| crate::users::truthy(Some(tiles)))
            .and_then(Value::as_array);
        for tile in listed.into_iter().flatten() {
            let Some(tile) = tile.as_object() else {
                continue;
            };
            let size = |key: &str| {
                let given = tile
                    .get(key)
                    .filter(|value| crate::users::truthy(Some(value)));
                given.map_or(Ok(1), python_int)
            };
            let (wide, high) = (size("w")?.min(COLUMNS), size("h")?.min(MAX_ROWS));
            if column + wide > COLUMNS {
                (row, column, height) = (row + height, 0, 0);
            }
            let mut placed = tile.clone();
            for (key, value) in [("x", column), ("y", row), ("w", wide), ("h", high)] {
                placed.insert(key.into(), json!(value));
            }
            tiles.push(Value::Object(placed));
            column += wide;
            height = height.max(high);
        }
        row += height;
    }
    Ok(tiles)
}

/// A dashboard, held to its model: its sections read as tiles, the page's own sessions tile
/// left out, its tiles' ids each its own, one `apps` tile at most.
fn dashboard(value: &Value, schemes: &[String]) -> Checked<Map<String, Value>> {
    let mut given = check::as_model(value, "Dashboard")?.clone();
    if !given.contains_key("tiles")
        && let Some(sections) = given.get("sections")
    {
        let tiles = from_sections(sections).map_err(|why| Fault::value(&why))?;
        given.insert("tiles".into(), Value::Array(tiles));
    }
    if let Some(Value::Array(tiles)) = given.get_mut("tiles") {
        tiles.retain(|tile| {
            tile.get("kind").and_then(Value::as_str) != Some("sessions") || !tile.is_object()
        });
    }
    let body = &given;
    let id = check::text(body, "id", None, 0, usize::MAX, Some(ID))?;
    let name = check::text(body, "name", None, 1, 60, None)?;
    let icon = check::text(body, "icon", Some(""), 0, 60, None)?;
    let icon = icon.split_whitespace().collect::<Vec<_>>().join(" ");
    if !icon.is_empty() && !ICON.is_match(&icon) {
        return Err(Fault::value("A dashboard's icon is a Font Awesome class.").under("icon"));
    }
    let groups = check::list(
        body,
        "groups",
        Some(vec!["all".to_owned()]),
        0,
        200,
        check::as_text,
    )?;
    let users = check::list(body, "users", Some(Vec::new()), 0, 500, check::as_text)?;
    let locked = check::switch(body, "locked", false)?;
    let shown = match body.get("look") {
        None => look(&json!({}))?,
        Some(value) => look(value).map_err(|fault| fault.under("look"))?,
    };
    let kiosk = check::switch(body, "kiosk", false)?;
    let isolated_app = check::text(body, "isolated_app", Some(""), 0, 200, None)?;
    let tiles = check::list(
        body,
        "tiles",
        Some(Vec::new()),
        0,
        MAX_TILES,
        |tile_value| tile(tile_value, schemes),
    )?;
    let mut ids: Vec<&Value> = tiles.iter().map(|tile| &tile["id"]).collect();
    let count = ids.len();
    ids.sort_by_key(|id| id.as_str().unwrap_or_default());
    ids.dedup();
    if ids.len() != count {
        return Err(Fault::value("Every tile of a dashboard has its own id."));
    }
    if tiles.iter().filter(|tile| tile["kind"] == "apps").count() > 1 {
        return Err(Fault::value("A dashboard has one apps tile at most."));
    }
    Ok(object(json!({
        "id": id, "name": name, "icon": icon, "groups": groups, "users": users,
        "locked": locked, "look": shown, "kiosk": kiosk, "isolated_app": isolated_app,
        "tiles": tiles,
    })))
}

/// A widget of the library, its configuration held to its type.
fn library_widget(value: &Value) -> Checked<Map<String, Value>> {
    let body = check::as_model(value, "LibraryWidget")?;
    let id = check::text(body, "id", None, 0, usize::MAX, Some(ID))?;
    let name = check::text(body, "name", None, 1, 80, None)?;
    let kind = check::text(body, "type", None, 0, usize::MAX, None)?;
    let config = match body.get("config") {
        None => Map::new(),
        Some(config) => check::as_object(config).map_err(|fault| fault.under("config"))?,
    };
    let groups = check::list(
        body,
        "groups",
        Some(vec!["all".to_owned()]),
        0,
        200,
        check::as_text,
    )?;
    let users = check::list(body, "users", Some(Vec::new()), 0, 500, check::as_text)?;
    let refresh = check::integer(body, "refresh", Some(0), 0, 86_400)?;
    let w = check::integer(body, "w", Some(3), 1, COLUMNS)?;
    let h = check::integer(body, "h", Some(2), 1, MAX_ROWS)?;
    let config =
        widgets::validate(&kind, &Value::Object(config)).map_err(|why| Fault::value(&why))?;
    Ok(object(json!({
        "id": id, "name": name, "type": kind, "config": config, "groups": groups,
        "users": users, "refresh": refresh, "w": w, "h": h,
    })))
}

/// Every dashboard of a request, in order.
///
/// # Errors
///
/// The first fault, as `"<loc>: <msg>"`.
pub fn boards_body(
    body: &Map<String, Value>,
    schemes: &[String],
) -> Result<Vec<Map<String, Value>>, String> {
    check::list(body, "boards", None, 0, usize::MAX, |board| {
        dashboard(board, schemes)
    })
    .map_err(|fault| fault.words())
}

/// Every widget of the library a request gives.
///
/// # Errors
///
/// The first fault, as `"<loc>: <msg>"`.
pub fn library_body(body: &Map<String, Value>) -> Result<Vec<Map<String, Value>>, String> {
    check::list(body, "widgets", None, 0, usize::MAX, library_widget).map_err(|fault| fault.words())
}

fn object(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

fn distinct(items: &[Map<String, Value>], limit: usize, what: &str) -> Result<(), String> {
    if items.len() > limit {
        return Err(format!("At most {limit} {what}."));
    }
    let mut ids: Vec<&str> = items
        .iter()
        .map(|item| item["id"].as_str().unwrap_or_default())
        .collect();
    ids.sort_unstable();
    ids.dedup();
    if ids.len() != items.len() {
        return Err(format!("Every one of the {what} has its own id."));
    }
    Ok(())
}

/// Why a change of the dashboards was refused.
#[derive(Debug)]
pub enum Refused {
    /// What the request holds may not be kept.
    Invalid(String),
    /// The record could not be written.
    Failed(std::io::Error),
}

/// Who asks: what the dashboards need of a signed-in user.
#[derive(Clone, Copy, Debug)]
pub struct Viewer<'a> {
    /// The name.
    pub username: &'a str,
    /// An administrator, who lays every dashboard and widget out.
    pub is_admin: bool,
    /// The groups.
    pub groups: &'a [String],
    /// The effective settings.
    pub effective: &'a Map<String, Value>,
}

/// Whether an access list names a user: by `all`, by name, or by one of their groups.
fn named(users: &Value, groups: &Value, viewer: &Viewer<'_>) -> bool {
    let has = |list: &Value, name: &str| {
        list.as_array()
            .is_some_and(|list| list.iter().any(|item| item == name))
    };
    has(users, "all")
        || has(users, viewer.username)
        || has(groups, "all")
        || viewer.groups.iter().any(|group| has(groups, group))
}

fn may_see(widget: &Value, viewer: &Viewer<'_>) -> bool {
    viewer.is_admin || named(&widget["users"], &widget["groups"], viewer)
}

/// The dashboards, the library, and the uploaded icons, as last read.
#[derive(Debug)]
pub struct Dashboards {
    folder: PathBuf,
    schemes: Vec<String>,
    boards: RwLock<Vec<Map<String, Value>>>,
    library: RwLock<Map<String, Value>>,
    icons: RwLock<HashMap<String, Vec<u8>>>,
    /// The widgets' answers.
    pub cache: Cache,
}

impl Dashboards {
    /// The records under `folder`, read as [`Dashboards::load`] reads them; `link_schemes` is
    /// the `dashboard_link_schemes` setting.
    #[must_use]
    pub fn new(folder: &Path, link_schemes_setting: &str) -> Self {
        let dashboards = Self {
            folder: folder.to_path_buf(),
            schemes: link_schemes(link_schemes_setting),
            boards: RwLock::default(),
            library: RwLock::default(),
            icons: RwLock::default(),
            cache: Cache::default(),
        };
        dashboards.load();
        dashboards
    }

    /// The schemes a link may have.
    #[must_use]
    pub fn schemes(&self) -> &[String] {
        &self.schemes
    }

    fn read(
        &self,
        name: &str,
        key: &str,
        limit: usize,
        model: impl Fn(&Value) -> Checked<Map<String, Value>>,
    ) -> Vec<Map<String, Value>> {
        let path = self.folder.join(name);
        let record = match persistence::read_yaml(&path) {
            Ok(record) => record,
            Err(error) => {
                log::warn!("Could not read {}: {error}", path.display());
                return Vec::new();
            }
        };
        let mut found: Vec<Map<String, Value>> = Vec::new();
        for entry in record
            .get(key)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            match model(entry) {
                Ok(item) => {
                    if !found.iter().any(|kept| kept["id"] == item["id"]) && found.len() < limit {
                        found.push(item);
                    }
                }
                Err(fault) => {
                    log::warn!("Ignoring an entry of {}: {}", path.display(), fault.msg);
                    persistence::note_unread(&path);
                }
            }
        }
        found
    }

    /// Read the dashboards, the widget library, and the uploaded icons, and note the pictures
    /// the tiles name.
    pub fn load(&self) {
        let boards = self.read(BOARDS_NAME, "boards", MAX_BOARDS, |board| {
            dashboard(board, &self.schemes)
        });
        let library: Map<String, Value> = self
            .read(WIDGETS_NAME, "widgets", MAX_WIDGETS, library_widget)
            .into_iter()
            .map(|widget| {
                (
                    widget["id"].as_str().unwrap_or_default().to_owned(),
                    Value::Object(widget),
                )
            })
            .collect();
        self.cache.reset();
        for board in &boards {
            for tile in board["tiles"].as_array().into_iter().flatten() {
                let _ = icon_image(tile["icon"].as_str().unwrap_or_default());
            }
        }
        *self
            .boards
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = boards;
        *self
            .library
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = library;
        let folder = self.folder.join(ICONS_DIR);
        let hashed = Regex::new(r"^[0-9a-f]{16}$").expect("a pattern");
        let mut icons = self
            .icons
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        icons.clear();
        for name in persistence::list_names(&folder) {
            let stem = name.split('.').next().unwrap_or_default();
            if !hashed.is_match(stem) {
                continue;
            }
            match persistence::read_bytes(&folder.join(&name)) {
                Ok(Some(data)) if !data.is_empty() => {
                    icons.insert(stem.to_owned(), data);
                }
                Ok(_) => {}
                Err(error) => log::warn!("Could not read the dashboards' icons: {error}"),
            }
        }
    }

    /// Every dashboard, in the administrator's order.
    #[must_use]
    pub fn boards(&self) -> Vec<Map<String, Value>> {
        self.boards
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Every widget of the library.
    #[must_use]
    pub fn library(&self) -> Vec<Map<String, Value>> {
        self.library
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .filter_map(|widget| widget.as_object().cloned())
            .collect()
    }

    fn write(&self, name: &str, key: &str, items: &[Map<String, Value>]) -> Result<(), Refused> {
        let document = json!({ key: items });
        persistence::write_yaml(&self.folder.join(name), &document).map_err(Refused::Failed)?;
        self.load();
        Ok(())
    }

    /// Write the dashboards, in the order given, and take them up.
    ///
    /// # Errors
    ///
    /// More than 50 or two of one id, or the record could not be written.
    pub fn save_boards(&self, boards: &[Map<String, Value>]) -> Result<(), Refused> {
        distinct(boards, MAX_BOARDS, "dashboards").map_err(Refused::Invalid)?;
        self.write(BOARDS_NAME, "boards", boards)
    }

    /// Write the widget library and take it up.
    ///
    /// # Errors
    ///
    /// More than 200 or two of one id, or the record could not be written.
    pub fn save_library(&self, library: &[Map<String, Value>]) -> Result<(), Refused> {
        distinct(library, MAX_WIDGETS, "widgets").map_err(Refused::Invalid)?;
        self.write(WIDGETS_NAME, "widgets", library)
    }

    /// Keep an uploaded picture as an icon, and return the `icon:<hash>` a tile names it by.
    ///
    /// # Errors
    ///
    /// Data that is not base64, not a picture, or larger than [`ICON_BYTES`]; or the picture
    /// could not be written.
    pub fn save_icon(&self, encoded: &str) -> Result<String, Refused> {
        let data = encoded.split_once(',').map_or(encoded, |(_, data)| data);
        let data = crate::api::STRICT
            .decode(data)
            .map_err(|_| Refused::Invalid("The icon is not base64 encoded.".into()))?;
        if data.is_empty() || data.len() > ICON_BYTES {
            return Err(Refused::Invalid("An icon is at most 1 MB.".into()));
        }
        let picture = crate::logos::to_png(&data, ICON_EDGE).map_err(Refused::Invalid)?;
        let hash = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, &picture);
        let name: String = hash
            .as_ref()
            .iter()
            .take(8)
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let mut icons = self
            .icons
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !icons.contains_key(&name) {
            persistence::write_bytes(
                &self.folder.join(ICONS_DIR).join(format!("{name}.png")),
                &picture,
            )
            .map_err(Refused::Failed)?;
            icons.insert(name.clone(), picture);
        }
        Ok(format!("icon:{name}"))
    }

    /// An uploaded icon by its hash.
    #[must_use]
    pub fn icon(&self, name: &str) -> Option<Vec<u8>> {
        self.icons
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(name)
            .cloned()
    }

    /// What a user may do with their page, and the schemes a link of theirs may have.
    #[must_use]
    pub fn policy(&self, viewer: &Viewer<'_>) -> Value {
        let setting = |name: &str| {
            viewer
                .effective
                .get(name)
                .is_none_or(|value| crate::users::truthy(Some(value)))
        };
        let customize = setting("dashboard_customize");
        json!({
            "customize": customize,
            "links": customize && setting("dashboard_links"),
            "feeds": customize && setting("dashboard_feeds"),
            "schemes": self.schemes,
        })
    }

    /// The page of a user no dashboard names: the brand's links, and the applications.
    #[must_use]
    pub fn default_board(&self, links: &[Map<String, Value>]) -> Map<String, Value> {
        let mut tiles = Vec::new();
        let count = i64::try_from(links.len()).unwrap_or(i64::MAX);
        for (index, link) in (0..count).zip(links) {
            let given = json!({
                "id": format!("brand-link-{index}"), "kind": "link", "name": link.get("name"),
                "url": link.get("url"), "icon": link.get("icon"), "open": link.get("open"),
                "x": index % COLUMNS, "y": index / COLUMNS,
            });
            match tile(&given, &self.schemes) {
                Ok(placed) => tiles.push(json!(placed)),
                Err(fault) => log::warn!("A brand link is no tile: {}", fault.words()),
            }
        }
        let row = (count + COLUMNS - 1) / COLUMNS;
        tiles.push(json!({ "id": "apps", "kind": "apps", "y": row }));
        let board = json!({ "id": "default", "name": "Home", "tiles": tiles });
        dashboard(&board, &self.schemes).unwrap_or_default()
    }

    fn tile_view(&self, tile: &Value, viewer: &Viewer<'_>) -> Option<Value> {
        let mut shown = tile.as_object()?.clone();
        let name = percent_encoding::utf8_percent_encode(viewer.username, QUOTE_ALL).to_string();
        let url = tile["url"]
            .as_str()
            .unwrap_or_default()
            .replace(USERNAME_TOKEN, &name);
        let urls: Vec<String> = tile["urls"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|url| {
                url.as_str()
                    .unwrap_or_default()
                    .replace(USERNAME_TOKEN, &name)
            })
            .collect();
        shown.insert("url".into(), json!(url));
        shown.insert("urls".into(), json!(urls));
        shown.insert(
            "image".into(),
            json!(icon_image(tile["icon"].as_str().unwrap_or_default())),
        );
        if tile["kind"] == "widget" {
            let library = self
                .library
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let widget = library.get(tile["widget"].as_str().unwrap_or_default())?;
            if !may_see(widget, viewer) {
                return None;
            }
        }
        Some(Value::Object(shown))
    }

    /// A user's dashboards, the widgets they may place (by id, name, type, and size alone), and
    /// what they may change.
    #[must_use]
    pub fn view(&self, viewer: &Viewer<'_>, links: &[Map<String, Value>]) -> Value {
        let mut mine: Vec<Map<String, Value>> = self
            .boards()
            .into_iter()
            .filter(|board| named(&board["users"], &board["groups"], viewer))
            .collect();
        if mine.is_empty() {
            mine.push(self.default_board(links));
        }
        let shown: Vec<Value> = mine
            .into_iter()
            .map(|mut board| {
                let tiles: Vec<Value> = board["tiles"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|tile| self.tile_view(tile, viewer))
                    .collect();
                for key in ["tiles", "groups", "users"] {
                    board.shift_remove(key);
                }
                board.insert("tiles".into(), json!(tiles));
                Value::Object(board)
            })
            .collect();
        let widgets: Vec<Value> = self
            .library()
            .iter()
            .filter(|widget| may_see(&json!(widget), viewer))
            .map(|widget| {
                json!({ "id": widget["id"], "name": widget["name"], "type": widget["type"], "w": widget["w"], "h": widget["h"] })
            })
            .collect();
        json!({
            "boards": shown,
            "widgets": widgets,
            "policy": self.policy(viewer),
            "user_types": widgets::USER_TYPES,
            "columns": COLUMNS,
        })
    }

    /// What one widget shows a user: `{widget: <id>}` for a library widget, `{type, config}` for
    /// one of the user's own, `{board, link}` for a link's status; `fresh` is honored for an
    /// administrator.
    pub async fn data_for(
        &self,
        sources: &Sources,
        viewer: &Viewer<'_>,
        item: &Map<String, Value>,
        fresh: bool,
    ) -> Value {
        if crate::users::truthy(item.get("link")) {
            // Whether an administrator's link answers: for a user its dashboard names, and only
            // a link that asks for it.
            let board = self
                .boards()
                .into_iter()
                .find(|board| Some(&board["id"]) == item.get("board"));
            let tile = board.as_ref().and_then(|board| {
                board["tiles"].as_array().and_then(|tiles| {
                    tiles
                        .iter()
                        .find(|tile| Some(&tile["id"]) == item.get("link"))
                        .cloned()
                })
            });
            let (Some(board), Some(tile)) = (board, tile) else {
                return json!({ "ok": false, "error": "No such link." });
            };
            if tile["status"] != true
                || !(viewer.is_admin || named(&board["users"], &board["groups"], viewer))
            {
                return json!({ "ok": false, "error": "No such link." });
            }
            let name =
                percent_encoding::utf8_percent_encode(viewer.username, QUOTE_ALL).to_string();
            let url = tile["url"]
                .as_str()
                .unwrap_or_default()
                .replace(USERNAME_TOKEN, &name);
            let config = object(json!({ "url": url }));
            return self
                .cache
                .data(sources, "reach", &config, 0, false, false)
                .await;
        }
        if crate::users::truthy(item.get("widget")) {
            let id = python_str(&item["widget"]);
            let widget = self
                .library
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(&id)
                .cloned();
            let Some(widget) = widget.filter(|widget| may_see(widget, viewer)) else {
                return json!({ "ok": false, "error": "No such widget." });
            };
            let config = widget["config"].as_object().cloned().unwrap_or_default();
            let kind = widget["type"].as_str().unwrap_or_default();
            let refresh = widget["refresh"].as_i64().unwrap_or(0);
            return self
                .cache
                .data(
                    sources,
                    kind,
                    &config,
                    refresh,
                    false,
                    fresh && viewer.is_admin,
                )
                .await;
        }
        let kind = item
            .get("type")
            .filter(|kind| crate::users::truthy(Some(kind)))
            .map(python_str)
            .unwrap_or_default();
        let allowed = self.policy(viewer);
        if !widgets::USER_TYPES.contains(&kind.as_str()) || allowed["customize"] != true {
            return json!({ "ok": false, "error": "No such widget." });
        }
        if widgets::USER_FETCH_TYPES.contains(&kind.as_str()) && allowed["feeds"] != true {
            return json!({ "ok": false, "error": "Your administrator has turned off feeds of your own." });
        }
        let config = match widgets::validate(&kind, item.get("config").unwrap_or(&Value::Null)) {
            Ok(config) => config,
            Err(why) => return json!({ "ok": false, "error": why }),
        };
        let public_only = widgets::USER_FETCH_TYPES.contains(&kind.as_str());
        self.cache
            .data(sources, &kind, &config, 0, public_only, false)
            .await
    }
}

/// Where a page loads each icon pack name from, on this server; a name of no pack left out.
#[must_use]
pub fn pack_images(names: &[String]) -> Value {
    let mut images = Map::new();
    for name in names.iter().take(200) {
        if PACK.is_match(name) && !images.contains_key(name) {
            images.insert(name.clone(), json!(icon_image(name)));
        }
    }
    Value::Object(images)
}

/// What `quote(text, safe="")` leaves alone: letters, digits, and `_.-~`.
const QUOTE_ALL: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
    .remove(b'_')
    .remove(b'.')
    .remove(b'-')
    .remove(b'~');

static LINK_TAG: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?is)<link\b([^>]*)>").expect("a pattern"));
static ATTRIBUTE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"([^\s=/>"']+)(?:\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+)))?"#).expect("a pattern")
});
static COMMENT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)<!--.*?-->").expect("a pattern"));

/// HTML's character references in an attribute: the named ones a link carries, and numbers.
fn unescape(text: &str) -> String {
    let reference =
        Regex::new(r"&(#[0-9]+|#[xX][0-9a-fA-F]+|amp|lt|gt|quot|apos);").expect("a pattern");
    reference
        .replace_all(text, |found: &regex::Captures<'_>| {
            let name = &found[1];
            let code =
                if let Some(hex) = name.strip_prefix("#x").or_else(|| name.strip_prefix("#X")) {
                    u32::from_str_radix(hex, 16).ok()
                } else if let Some(decimal) = name.strip_prefix('#') {
                    decimal.parse().ok()
                } else {
                    Some(match name {
                        "amp" => 0x26,
                        "lt" => 0x3c,
                        "gt" => 0x3e,
                        "quot" => 0x22,
                        _ => 0x27,
                    })
                };
            code.and_then(char::from_u32)
                .map(String::from)
                .unwrap_or_default()
        })
        .into_owned()
}

/// The icons a page names (`<link rel="... icon ..." href>`), in its order, joined to `base`.
#[must_use]
pub fn page_icons(page: &str, base: &url::Url) -> Vec<String> {
    let page = COMMENT.replace_all(page, "");
    let mut found = Vec::new();
    for tag in LINK_TAG.captures_iter(&page) {
        let mut attributes: HashMap<String, String> = HashMap::new();
        for attribute in ATTRIBUTE.captures_iter(&tag[1]) {
            let value = attribute
                .get(2)
                .or_else(|| attribute.get(3))
                .or_else(|| attribute.get(4));
            attributes
                .entry(attribute[1].to_lowercase())
                .or_insert_with(|| unescape(value.map_or("", |value| value.as_str())));
        }
        let (Some(rel), Some(href)) = (attributes.get("rel"), attributes.get("href")) else {
            continue;
        };
        if rel.to_lowercase().contains("icon")
            && let Ok(joined) = base.join(href.trim())
        {
            found.push(joined.to_string());
        }
    }
    found
}

/// A site's own icon as a PNG data URL: the one its page names, or its `/favicon.ico`.
///
/// # Errors
///
/// The site has no icon this server can read.
pub async fn site_icon(url: &str, public_only: bool) -> Result<String, String> {
    use crate::fetch::{Typed, typed};
    let no_icon = || "The site has no icon this server can read.".to_owned();
    let timeout = std::time::Duration::from_secs(8);
    let base = url::Url::parse(url).ok();
    let mut candidates = Vec::new();
    if let Ok(page) = typed(url, Typed::get(public_only, 1_000_000, timeout)).await
        && page.status < 400
        && !page.body.trim_ascii().is_empty()
        && let Some(base) = &base
    {
        candidates.extend(page_icons(&String::from_utf8_lossy(&page.body), base));
    }
    if let Some(favicon) = base
        .as_ref()
        .and_then(|base| base.join("/favicon.ico").ok())
    {
        candidates.push(favicon.to_string());
    }
    for candidate in candidates.iter().take(6) {
        if !candidate.starts_with("http://") && !candidate.starts_with("https://") {
            continue;
        }
        let Ok(fetched) = typed(candidate, Typed::get(public_only, ICON_BYTES, timeout)).await
        else {
            continue;
        };
        if fetched.status < 400
            && let Ok(picture) = crate::logos::to_png(&fetched.body, ICON_EDGE)
        {
            return Ok(format!(
                "data:image/png;base64,{}",
                base64::engine::general_purpose::STANDARD.encode(picture)
            ));
        }
    }
    Err(no_icon())
}

#[cfg(test)]
mod tests;
