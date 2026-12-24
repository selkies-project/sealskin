// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The web app's page at `/`, the built UI under `/ui/`, the web app's manifest and search
//! description, and the template schema, as the Python server's `routers/ui.py` serves them.
//!
//! `/ui/` is Starlette's `StaticFiles` mounted after every route, in HTML mode: a request under
//! `/ui/` that no route takes, or that a route there takes with another method, is the mount's. A
//! file is served with its ranges, `ETag`, and `Last-Modified`, a page wearing the brand, and each
//! with the cache and isolation headers `UiStaticFiles` gives it.

use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value, json};

use super::credentials::{cookie, same_origin};
use super::{HttpError, Shared, answer, header_text, scheme_of};
use crate::form::{self, Fault, Field, Kind};
use crate::server::App;
use crate::{mimetypes, sso, yaml};

/// The web app runs only its own scripts, is never framed, and sets its own `<base>` alone.
const WEB_APP_CSP: &str =
    "frame-ancestors 'none'; script-src 'self'; object-src 'none'; base-uri 'self'";
/// The pages the web app and the shells frame run only their own scripts too.
const PAGE_CSP: &str = "script-src 'self'; object-src 'none'; base-uri 'self'";
/// The room's page builds its workers and audio worklets from its own text.
const ROOM_CSP: &str =
    "script-src 'self' blob:; worker-src 'self' blob:; object-src 'none'; base-uri 'self'";
/// The page a dashboard's frame widget is written into: an origin of its own.
const WIDGET_FRAME_CSP: &str = "sandbox allow-scripts allow-forms allow-popups allow-popups-to-escape-sandbox; default-src * data: blob: 'unsafe-inline' 'unsafe-eval'; base-uri 'none'";
/// A content-hashed build name: `app.ABCD2345.js`, `en.0A1B2C3D.js`, `fontawesome.0A1B2C3D/`.
const CONTENT_HASHED: &str = r"\.(?:[A-Z2-7]{8}|[0-9A-F]{8})(?:\.[0-9a-z]+$|/)";
/// Ranges a request may ask for at most before it is answered whole.
const MAX_RANGES: usize = 100;

/// Marks an answer of the `/ui` mount, whose `allow` is its own.
#[derive(Clone, Copy)]
pub(super) struct Mounted;

/// The method a request came with, before `HEAD` was renamed for the routing.
#[derive(Clone)]
pub(super) struct Original(pub Method);

/// The id of the brand a page request wears: the host name's, or the groups' of the web sign-in
/// its cookie names where a variant is worn by a group.
pub(super) async fn brand_of(app: &App, headers: &HeaderMap) -> String {
    let host = header_text(headers, "host").unwrap_or_default();
    let by_group = app
        .brand
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .any_group_variant();
    let mut groups = Vec::new();
    if let Some(token) = cookie(headers, sso::SESSION_COOKIE).filter(|token| !token.is_empty())
        && by_group
    {
        super::providers::refresh(app, headers).await;
        let current = app
            .sign_ins
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .current(&sso::session_id(token), app.settings.root_sign_in);
        if let sso::Current::Signed(record) = current {
            let username = record
                .get("username")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let provider = record
                .get("groups")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let effective = app
                .users
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .effective_settings(username, Some(&provider));
            groups = effective
                .get("groups")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|group| group.as_str().map(str::to_owned))
                .collect();
        }
    }
    app.brand
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .choose(host, &groups)
}

/// `posixpath.normpath` of an absolute path.
fn normpath(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            part => parts.push(part),
        }
    }
    format!("/{}", parts.join("/"))
}

/// Point the relative `src` and `href` values of a built page at `base`; one written `./<name>`
/// names what is served beside the page and stays.
fn absolutize(html: &str, base: &str) -> String {
    let Ok(asset) = regex::Regex::new(r#"(?P<attr>\b(?:src|href))="(?P<url>[^"]+)""#) else {
        return html.to_owned();
    };
    asset
        .replace_all(html, |found: &regex::Captures<'_>| {
            let url = &found["url"];
            if [
                "/", "./", "http://", "https://", "data:", "about:", "#", "?",
            ]
            .iter()
            .any(|prefix| url.starts_with(prefix))
            {
                found[0].to_owned()
            } else {
                format!(
                    "{}=\"{}\"",
                    &found["attr"],
                    normpath(&format!("{base}{url}"))
                )
            }
        })
        .into_owned()
}

/// A page of the built UI wearing a brand, its assets pointed at `/ui/`.
fn built_page(app: &App, name: &str, brand: &str) -> Result<String, HttpError> {
    let page = std::fs::read_to_string(Path::new(&app.settings.ui_path).join(name))
        .map_err(|_| HttpError::new(StatusCode::NOT_FOUND, "The web UI is not built."))?;
    Ok(app
        .brand
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .page(&absolutize(&page, "/ui/"), brand))
}

fn html(status: StatusCode, page: String) -> Response {
    (
        status,
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/html; charset=utf-8"),
        )],
        page,
    )
        .into_response()
}

fn set(response: &mut Response, name: header::HeaderName, value: &str) {
    if let Ok(value) = HeaderValue::from_str(value) {
        response.headers_mut().insert(name, value);
    }
}

/// `GET /`: the web app's page, with the isolation its built copy carries; a root sign-in's
/// cookie is handed out again, so a browser that keeps opening the web app keeps it.
pub(super) async fn web_app(
    State(app): State<Shared>,
    headers: HeaderMap,
) -> Result<Response, HttpError> {
    let page = built_page(&app, "index.html", &brand_of(&app, &headers).await)?;
    let mut response = html(StatusCode::OK, page);
    set(&mut response, header::CACHE_CONTROL, "no-cache");
    set(&mut response, header::CONTENT_SECURITY_POLICY, WEB_APP_CSP);
    set(
        &mut response,
        header::HeaderName::from_static("cross-origin-opener-policy"),
        "same-origin-allow-popups",
    );
    renew_root_cookie(&app, &headers, &mut response);
    Ok(response)
}

fn renew_root_cookie(app: &App, headers: &HeaderMap, response: &mut Response) {
    let Some(token) = cookie(headers, sso::SESSION_COOKIE).filter(|token| !token.is_empty()) else {
        return;
    };
    if !app.via_proxy(header_text(headers, "x-sealskin-secret"))
        || !same_origin(app, &Method::GET, headers)
    {
        return;
    }
    let kid = sso::session_id(token);
    let mut sign_ins = app
        .sign_ins
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let root = matches!(
        sign_ins.current(&kid, app.settings.root_sign_in),
        sso::Current::Signed(record) if record.get("via").and_then(Value::as_str) == Some("root")
    );
    let renewed = if root {
        sign_ins.renew_root(&kid)
    } else {
        Ok(None)
    };
    match renewed {
        Ok(Some(token)) => {
            if let Ok(value) = HeaderValue::from_str(&super::auth::session_cookie(&token, "root")) {
                response.headers_mut().append(header::SET_COOKIE, value);
            }
            set(response, header::CACHE_CONTROL, "private, no-store");
        }
        Ok(None) => {}
        Err(error) => crate::log_as!(
            "app.routers.sso",
            warn,
            "Could not renew a root sign-in's cookie: {error}"
        ),
    }
}

/// The page that opens an installed application, `/app/<id>/`, with the web app's isolation; a
/// root sign-in's cookie is handed out again here too.
pub(super) async fn open_page(app: &App, headers: &HeaderMap) -> Result<Response, HttpError> {
    let page = built_page(app, "open.html", &brand_of(app, headers).await)?;
    let mut response = html(StatusCode::OK, page);
    set(&mut response, header::CACHE_CONTROL, "no-cache");
    set(&mut response, header::CONTENT_SECURITY_POLICY, WEB_APP_CSP);
    renew_root_cookie(app, headers, &mut response);
    Ok(response)
}

/// The UI's own icon, as a `FileResponse` serves it; none where the UI has none.
pub(super) fn fallback_icon(app: &App, headers: &HeaderMap) -> Option<Response> {
    let path = Path::new(&app.settings.ui_path).join("icons/icon128.png");
    let metadata = std::fs::metadata(&path)
        .ok()
        .filter(std::fs::Metadata::is_file)?;
    let mut response = plain_file(&path, &Stats::of(&metadata), StatusCode::OK, headers);
    set(
        &mut response,
        header::CACHE_CONTROL,
        "public, max-age=86400",
    );
    Some(response)
}

/// `GET /ui/` and `/ui/index.html`: the web app's old address, sent to `/` with its query.
pub(super) async fn web_app_moved(request: Request) -> Response {
    let query = request
        .uri()
        .query()
        .map(|query| format!("?{query}"))
        .unwrap_or_default();
    let mut response = StatusCode::PERMANENT_REDIRECT.into_response();
    set(&mut response, header::LOCATION, &format!("/{query}"));
    response
}

/// `GET /ui/manifest.webmanifest`: the web app as it is installed, shared to, and opens files and
/// links; the file handlers offer the extensions installed applications open, each under its
/// media type, an extension with none left out.
pub(super) async fn manifest(State(app): State<Shared>, headers: HeaderMap) -> Response {
    let mut extensions: Vec<String> = app
        .catalog
        .read()
        .await
        .extensions()
        .iter()
        .map(|extension| extension.trim_matches('.').to_lowercase())
        .filter(|extension| !extension.is_empty())
        .collect();
    extensions.sort();
    extensions.dedup();
    let mut accept: Map<String, Value> = Map::new();
    for extension in extensions {
        if let Some(media) = mimetypes::guess_type(&format!("file.{extension}")) {
            let entry = accept.entry(media).or_insert_with(|| json!([]));
            if let Some(list) = entry.as_array_mut() {
                list.push(json!(format!(".{extension}")));
            }
        }
    }
    let brand_id = brand_of(&app, &headers).await;
    let brand = app
        .brand
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let logo = brand.image("logo", &brand_id);
    let icons = if logo.is_null() {
        json!([
            {"src": "icons/icon128.png", "sizes": "192x192", "type": "image/png"},
            {"src": "icons/logo.png", "sizes": "1024x1024", "type": "image/png"},
        ])
    } else {
        json!([{
            "src": logo["url"],
            "sizes": format!("{}x{}", logo["width"], logo["height"]),
            "type": logo["type"],
        }])
    };
    let mut manifest = json!({
        "name": brand.name(&brand_id),
        "start_url": "/",
        "scope": "/",
        "display": "standalone",
        "background_color": "#0d1117",
        "theme_color": "#0d1117",
        "icons": icons,
        "share_target": {
            "action": "share",
            "method": "POST",
            "enctype": "multipart/form-data",
            "params": {"title": "title", "text": "text", "url": "url", "files": [{"name": "file", "accept": ["*/*"]}]},
        },
        "protocol_handlers": [{"protocol": "web+sealskin", "url": "/?url=%s"}],
    });
    if !accept.is_empty() {
        manifest["file_handlers"] = json!([{ "action": "/", "accept": accept }]);
    }
    let mut response = answer(StatusCode::OK, &manifest);
    set(
        &mut response,
        header::CONTENT_TYPE,
        "application/manifest+json",
    );
    set(&mut response, header::CACHE_CONTROL, "no-cache");
    response
}

/// Python's `xml.sax.saxutils.escape`.
fn xml_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('>', "&gt;")
        .replace('<', "&lt;")
}

/// `GET /ui/opensearch.xml`: a search engine that opens the terms in a session, at `public_url`
/// where it is set and at the address the browser used otherwise.
pub(super) async fn opensearch(State(app): State<Shared>, request: Request) -> Response {
    let headers = request.headers();
    let public = app.settings.public_url.trim_end_matches('/');
    let address = if public.is_empty() {
        format!(
            "{}://{}/",
            scheme_of(&request),
            header_text(headers, "host").unwrap_or_default()
        )
    } else {
        format!("{public}/")
    };
    let brand_id = brand_of(&app, headers).await;
    let brand = app
        .brand
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let name = brand.name(&brand_id);
    let logo = brand.image("logo", &brand_id);
    let picture = if logo.is_null() {
        format!(
            "<Image width=\"192\" height=\"192\" type=\"image/png\">{}ui/icons/icon128.png</Image>",
            xml_escape(&address)
        )
    } else {
        format!(
            "<Image width=\"{}\" height=\"{}\" type=\"{}\">{}</Image>",
            logo["width"],
            logo["height"],
            logo["type"].as_str().unwrap_or_default(),
            xml_escape(&format!(
                "{}{}",
                address.trim_end_matches('/'),
                logo["url"].as_str().unwrap_or_default()
            ))
        )
    };
    let body = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<OpenSearchDescription xmlns=\"http://a9.com/-/spec/opensearch/1.1/\"><ShortName>{name}</ShortName><Description>Search in an isolated {name} session</Description><InputEncoding>UTF-8</InputEncoding>{picture}<Url type=\"text/html\" method=\"get\" template={}/></OpenSearchDescription>",
        super::providers::quoteattr(&format!("{address}?q={{searchTerms}}")),
        name = xml_escape(&name),
    );
    (
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/opensearchdescription+xml"),
        )],
        body,
    )
        .into_response()
}

fn stringified_default(value: Value) -> Result<Value, Fault> {
    Ok(Value::String(match value {
        Value::Null => String::new(),
        Value::Bool(flag) => if flag { "true" } else { "false" }.to_owned(),
        Value::String(text) => text,
        Value::Number(number) => match number.as_f64() {
            Some(float) if !number.is_i64() && !number.is_u64() => yaml::python_repr(float),
            _ => number.to_string(),
        },
        other => other.to_string(),
    }))
}

fn option_fields() -> Vec<Field> {
    vec![
        Field::required("value", Kind::Text),
        Field::optional("label", Kind::Text),
        Field::optional("label_key", Kind::Text),
    ]
}

fn section_fields() -> Vec<Field> {
    vec![
        Field::required("id", Kind::Text),
        Field::with_default("icon", Kind::Text, json!("")),
    ]
}

fn setting_fields() -> Vec<Field> {
    vec![
        Field::required("name", Kind::Text),
        Field::required("category", Kind::Text),
        Field::with_default("section", Kind::Text, json!("")),
        Field::with_default("group", Kind::Text, json!("")),
        Field::required("type", Kind::Text),
        Field::with_default("default", Kind::Any, json!("")).checked(stringified_default),
        Field::with_default("docker", Kind::Bool, json!(false)),
        Field::optional(
            "options",
            Kind::Models("TemplateSchemaOption", option_fields),
        ),
    ]
}

/// The template editor's sections and settings, from the schema file.
fn template_schema(path: &str) -> Result<Value, String> {
    let data = match std::fs::read_to_string(path) {
        Ok(text) => yaml::parse(&text).map_err(|error| error.to_string())?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Value::Null,
        Err(error) => return Err(error.to_string()),
    };
    let data = match data {
        Value::Null => Map::new(),
        Value::Object(data) => data,
        _ => return Err("template_schema.yml must contain a 'settings' list.".into()),
    };
    let mut body = Map::new();
    let sections = data
        .get("sections")
        .filter(|sections| crate::users::truthy(Some(sections)));
    body.insert(
        "sections".into(),
        sections.cloned().unwrap_or_else(|| json!([])),
    );
    match data.get("settings") {
        None | Some(Value::Null) => {
            return Err("template_schema.yml must contain a 'settings' list.".into());
        }
        Some(settings) => body.insert("settings".into(), settings.clone()),
    };
    let fields = [
        Field::with_default(
            "sections",
            Kind::Models("TemplateSchemaSection", section_fields),
            json!([]),
        ),
        Field::required(
            "settings",
            Kind::Models("TemplateSchemaSetting", setting_fields),
        ),
    ];
    form::validate("TemplateSchemaResponse", &fields, &body).map(Value::Object)
}

/// `GET /api/ui/template_schema`: the variables the template editor offers.
pub(super) async fn get_template_schema(State(app): State<Shared>) -> Result<Response, HttpError> {
    template_schema(&app.settings.template_schema_path)
        .map(|schema| answer(StatusCode::OK, &schema))
        .map_err(|error| {
            log::error!("Failed to load template schema: {error}");
            HttpError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Template schema is invalid.",
            )
        })
}

/// What a lookup under the UI's directory found.
enum Found {
    File(PathBuf, std::fs::Metadata),
    Directory,
    Nothing,
}

/// A path under the UI's directory, refused where it climbs out of it, as `lookup_path` finds it.
fn lookup(root: &Path, relative: &str) -> Result<Found, StatusCode> {
    if relative.starts_with('/') || relative.starts_with('\\') {
        return Ok(Found::Nothing);
    }
    let Ok(root) = std::fs::canonicalize(root) else {
        return Ok(Found::Nothing);
    };
    let full = match std::fs::canonicalize(root.join(relative)) {
        Ok(full) => full,
        Err(error) => {
            return match error.kind() {
                std::io::ErrorKind::PermissionDenied => Err(StatusCode::UNAUTHORIZED),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory => {
                    Ok(Found::Nothing)
                }
                // A name too long or a null byte: no file can be named so.
                _ if error.raw_os_error() == Some(nix::libc::ENAMETOOLONG) => {
                    Err(StatusCode::NOT_FOUND)
                }
                std::io::ErrorKind::InvalidInput => Err(StatusCode::NOT_FOUND),
                _ => Ok(Found::Nothing),
            };
        }
    };
    if !full.starts_with(&root) {
        return Ok(Found::Nothing);
    }
    match std::fs::metadata(&full) {
        Ok(metadata) if metadata.is_file() => Ok(Found::File(full, metadata)),
        Ok(metadata) if metadata.is_dir() => Ok(Found::Directory),
        Ok(_) => Ok(Found::Nothing),
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
            Err(StatusCode::UNAUTHORIZED)
        }
        Err(_) => Ok(Found::Nothing),
    }
}

/// `os.path.normpath(os.path.join(*route_path.split("/")))`: a relative path, `.` for none.
fn relative_path(route_path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in route_path.split('/') {
        match part {
            "" | "." => {}
            ".." if parts.last().is_some_and(|last| *last != "..") => {
                parts.pop();
            }
            part => parts.push(part),
        }
    }
    if parts.is_empty() {
        ".".to_owned()
    } else {
        parts.join("/")
    }
}

fn mounted(mut response: Response) -> Response {
    response.extensions_mut().insert(Mounted);
    response
}

fn refusal(status: StatusCode) -> Response {
    let reason = status.canonical_reason().unwrap_or_default();
    mounted(HttpError::new(status, reason).into_response())
}

/// The `/ui` mount: a file of the built UI, a page wearing the brand, or a refusal.
pub(super) async fn ui_static(State(app): State<Shared>, request: Request) -> Response {
    let method = request
        .extensions()
        .get::<Original>()
        .map_or_else(|| request.method().clone(), |original| original.0.clone());
    let headers = request.headers().clone();
    let brand = brand_of(&app, &headers).await;
    if method != Method::GET && method != Method::HEAD {
        let mut response = refusal(StatusCode::METHOD_NOT_ALLOWED);
        set(&mut response, header::ALLOW, "GET, HEAD");
        return response;
    }
    let raw_path = request.uri().path();
    let path = percent_encoding::percent_decode_str(raw_path)
        .decode_utf8_lossy()
        .into_owned();
    let route_path = path.strip_prefix("/ui").unwrap_or(&path);
    let relative = relative_path(route_path);
    let root = PathBuf::from(&app.settings.ui_path);
    let found = match lookup(&root, &relative) {
        Ok(found) => found,
        Err(status) => return refusal(status),
    };
    match found {
        Found::File(full, metadata) => {
            return file_response(&app, &full, &metadata, &headers, &relative, &brand);
        }
        Found::Directory => {
            if let Ok(Found::File(full, metadata)) =
                lookup(&root, &format!("{relative}/index.html"))
            {
                if !path.ends_with('/') {
                    let query = request
                        .uri()
                        .query()
                        .map(|query| format!("?{query}"))
                        .unwrap_or_default();
                    let host = header_text(&headers, "host").unwrap_or_default();
                    let mut response = StatusCode::TEMPORARY_REDIRECT.into_response();
                    set(
                        &mut response,
                        header::LOCATION,
                        &format!("{}://{host}{raw_path}/{query}", scheme_of(&request)),
                    );
                    return mounted(response);
                }
                return file_response(&app, &full, &metadata, &headers, &relative, &brand);
            }
        }
        Found::Nothing => {}
    }
    if let Ok(Found::File(full, metadata)) = lookup(&root, "404.html") {
        let stats = Stats::of(&metadata);
        let mut response = plain_file(&full, &stats, StatusCode::NOT_FOUND, &headers);
        response.extensions_mut().insert(Mounted);
        return response;
    }
    refusal(StatusCode::NOT_FOUND)
}

/// What `FileResponse` reads of a file's status.
struct Stats {
    size: u64,
    last_modified: String,
    etag: String,
}

impl Stats {
    fn of(metadata: &std::fs::Metadata) -> Self {
        #[expect(
            clippy::cast_precision_loss,
            reason = "Python's st_mtime is the same double"
        )]
        let mtime = metadata.mtime() as f64 + metadata.mtime_nsec() as f64 * 1e-9;
        let base = format!("{}-{}", yaml::python_repr(mtime), metadata.size());
        let digest: String = md5::compute(base.as_bytes())
            .0
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        Self {
            size: metadata.size(),
            last_modified: super::auth::http_date(metadata.mtime()),
            etag: format!("\"{digest}\""),
        }
    }
}

fn media_type(path: &Path) -> String {
    let media = mimetypes::guess_type(&path.to_string_lossy())
        .unwrap_or_else(|| "application/octet-stream".into());
    if media.starts_with("text/") && !media.to_lowercase().contains("charset=") {
        format!("{media}; charset=utf-8")
    } else {
        media
    }
}

/// A file as `StaticFiles.file_response` answers it: a page wearing the brand, anything else
/// whole, by range, or not modified; then the cache and isolation headers.
fn file_response(
    app: &App,
    full: &Path,
    metadata: &std::fs::Metadata,
    headers: &HeaderMap,
    asset: &str,
    brand: &str,
) -> Response {
    let name = full
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut response = if name.ends_with(".html") {
        match std::fs::read_to_string(full) {
            Ok(page) => {
                let page = app
                    .brand
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .page(&page, brand);
                html(StatusCode::OK, page)
            }
            Err(error) => {
                log::error!("Could not read {}: {error}", full.display());
                return mounted(super::accounts::internal(&error.to_string()).into_response());
            }
        }
    } else {
        let stats = Stats::of(metadata);
        if not_modified(&stats, headers) {
            let mut response = StatusCode::NOT_MODIFIED.into_response();
            set(&mut response, header::ETAG, &stats.etag);
            response
        } else {
            let response = plain_file(full, &stats, StatusCode::OK, headers);
            // A refused range is answered as it is, without the mount's headers.
            if matches!(
                response.status(),
                StatusCode::RANGE_NOT_SATISFIABLE | StatusCode::BAD_REQUEST
            ) {
                return mounted(response);
            }
            response
        }
    };
    let hashed = regex::Regex::new(CONTENT_HASHED).is_ok_and(|hashed| hashed.is_match(asset));
    set(
        &mut response,
        header::CACHE_CONTROL,
        if hashed {
            "public, max-age=31536000, immutable"
        } else {
            "no-cache"
        },
    );
    let policy = match name.as_str() {
        "index.html" | "receive.html" | "launching.html" => Some(WEB_APP_CSP),
        "widget-frame.html" => Some(WIDGET_FRAME_CSP),
        "room.html" => Some(ROOM_CSP),
        name if name.ends_with(".html") => Some(PAGE_CSP),
        _ => None,
    };
    if let Some(policy) = policy {
        set(&mut response, header::CONTENT_SECURITY_POLICY, policy);
    }
    if name == "index.html" {
        set(
            &mut response,
            header::HeaderName::from_static("cross-origin-opener-policy"),
            "same-origin-allow-popups",
        );
    }
    mounted(response)
}

/// Python's `email.utils.parsedate` of an HTTP date, as the fields its tuples are compared by.
fn parse_date(text: &str) -> Option<[i64; 6]> {
    const MONTHS: [&str; 12] = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    let words: Vec<&str> = text
        .split(|ch: char| ch.is_whitespace() || ch == ',' || ch == '-')
        .filter(|word| !word.is_empty())
        .collect();
    let month_of = |word: &str| {
        MONTHS
            .iter()
            .position(|month| word.to_lowercase().starts_with(month))
            .and_then(|index| i64::try_from(index + 1).ok())
    };
    let time = |word: &str| -> Option<[i64; 3]> {
        let parts: Vec<i64> = word
            .split(':')
            .map(str::parse)
            .collect::<Result<_, _>>()
            .ok()?;
        match parts.as_slice() {
            [h, m, s] => Some([*h, *m, *s]),
            [h, m] => Some([*h, *m, 0]),
            _ => None,
        }
    };
    let words: Vec<&str> = if words
        .first()
        .is_some_and(|word| word.chars().all(char::is_alphabetic) && month_of(word).is_none())
    {
        words[1..].to_vec()
    } else {
        words
    };
    // `Sun Nov  6 08:49:37 1994`: month, day, time, year.
    if let [month, day, clock, year, ..] = words.as_slice()
        && let Some(month) = month_of(month)
    {
        let [h, m, s] = time(clock)?;
        return Some([year.parse().ok()?, month, day.parse().ok()?, h, m, s]);
    }
    let [day, month, year, clock, ..] = words.as_slice() else {
        return None;
    };
    let mut year: i64 = year.parse().ok()?;
    if year < 100 {
        year += if year > 68 { 1900 } else { 2000 };
    }
    let [h, m, s] = time(clock)?;
    Some([year, month_of(month)?, day.parse().ok()?, h, m, s])
}

/// Whether a request already holds the file: its `If-None-Match` names the `ETag`, or its
/// `If-Modified-Since` is no earlier than the file's date.
fn not_modified(stats: &Stats, headers: &HeaderMap) -> bool {
    if let Some(wanted) = header_text(headers, "if-none-match").filter(|wanted| !wanted.is_empty())
    {
        if wanted.trim() == "*" {
            return true;
        }
        return wanted
            .split(',')
            .any(|tag| tag.trim().strip_prefix("W/").unwrap_or(tag.trim()) == stats.etag);
    }
    match (
        header_text(headers, "if-modified-since").and_then(parse_date),
        parse_date(&stats.last_modified),
    ) {
        (Some(since), Some(modified)) => since >= modified,
        _ => false,
    }
}

/// The ranges a `Range` header asks for, as `FileResponse` reads them.
fn parse_ranges(range: &str, size: u64) -> Result<Vec<(u64, u64)>, Response> {
    let malformed = |why: &str| {
        (
            StatusCode::BAD_REQUEST,
            [(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/plain; charset=utf-8"),
            )],
            why.to_owned(),
        )
            .into_response()
    };
    let Some((units, ranges)) = range.split_once('=') else {
        return Err(malformed("Malformed range header."));
    };
    if units.trim().to_lowercase() != "bytes" {
        return Err(malformed("Only support bytes range"));
    }
    if ranges.matches(',').count() + 1 > MAX_RANGES {
        return Ok(Vec::new());
    }
    let mut found = Vec::new();
    for part in ranges.split(',') {
        let part = part.trim();
        if part.is_empty() || part == "-" {
            continue;
        }
        let Some((start, end)) = part.split_once('-') else {
            continue;
        };
        let (start, end) = (start.trim(), end.trim());
        let number = |text: &str| python_int(text);
        let parsed = if start.is_empty() {
            number(end).map(|end| (size.saturating_sub(end), size))
        } else {
            number(start).and_then(|from| {
                if end.is_empty() {
                    Some((from, size))
                } else {
                    number(end).map(|to| (from, if to < size { to + 1 } else { size }))
                }
            })
        };
        if let Some(range) = parsed {
            found.push(range);
        }
    }
    if found.is_empty() {
        return Err(malformed("Range header: range must be requested"));
    }
    if found.iter().any(|(start, _)| *start >= size) {
        let mut response = (
            StatusCode::RANGE_NOT_SATISFIABLE,
            [(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/plain; charset=utf-8"),
            )],
        )
            .into_response();
        set(
            &mut response,
            header::CONTENT_RANGE,
            &format!("bytes */{size}"),
        );
        return Err(response);
    }
    if found.iter().any(|(start, end)| start >= end) {
        return Err(malformed("Range header: start must be less than end"));
    }
    if found.len() == 1 {
        return Ok(found);
    }
    found.sort_unstable();
    let mut merged: Vec<(u64, u64)> = vec![found[0]];
    for (start, end) in found.into_iter().skip(1) {
        let last = merged.len() - 1;
        if start <= merged[last].1 {
            merged[last].1 = merged[last].1.max(end);
        } else {
            merged.push((start, end));
        }
    }
    Ok(merged)
}

/// Python's `int` of a range's bound: digits, an optional sign, and `_` between digits; a
/// negative one is a bound past which nothing lies.
fn python_int(text: &str) -> Option<u64> {
    let digits = text.strip_prefix('+').unwrap_or(text);
    if digits.is_empty()
        || digits.starts_with('_')
        || digits.ends_with('_')
        || digits.contains("__")
        || !digits.chars().all(|ch| ch.is_ascii_digit() || ch == '_')
    {
        return None;
    }
    digits.replace('_', "").parse().ok()
}

/// A file as Starlette's `FileResponse` answers it, with its ranges where `status` is 200.
fn plain_file(path: &Path, stats: &Stats, status: StatusCode, headers: &HeaderMap) -> Response {
    served(path, stats, status, headers, media_type(path))
}

/// A file as Starlette's `FileResponse` answers it under a media type of the caller's.
pub(super) fn download(path: &Path, media: &str, headers: &HeaderMap) -> Response {
    match std::fs::metadata(path) {
        Ok(metadata) => served(
            path,
            &Stats::of(&metadata),
            StatusCode::OK,
            headers,
            media.to_owned(),
        ),
        Err(error) => super::accounts::internal(&error.to_string()).into_response(),
    }
}

/// Bytes of a file held at a time while it is sent.
const FILE_CHUNK: u64 = 256 * 1024;

/// A piece of an answer that serves a file: text of its own, or the file's bytes from one place
/// up to another.
enum Piece {
    Text(String),
    File(u64, u64),
}

/// The pieces as a body that reads the file as it is sent, so that a large one, or many at once,
/// is never held in memory; a file cut short meanwhile ends the connection.
fn pieces_of(file: std::fs::File, pieces: Vec<Piece>) -> Body {
    use std::os::unix::fs::FileExt as _;
    let file = std::sync::Arc::new(file);
    Body::from_stream(futures_util::stream::try_unfold(
        std::collections::VecDeque::from(pieces),
        move |mut pieces| {
            let file = file.clone();
            async move {
                let sent = loop {
                    match pieces.pop_front() {
                        None => return Ok::<_, std::io::Error>(None),
                        Some(Piece::Text(text)) => break text.into_bytes(),
                        Some(Piece::File(start, end)) if start >= end => {}
                        Some(Piece::File(start, end)) => {
                            let next = end.min(start + FILE_CHUNK);
                            pieces.push_front(Piece::File(next, end));
                            let read = tokio::task::spawn_blocking(move || {
                                let size = usize::try_from(next - start).unwrap_or_default();
                                let mut data = vec![0; size];
                                file.read_exact_at(&mut data, start).map(|()| data)
                            });
                            break crate::fsutil::joined(read).await?;
                        }
                    }
                };
                Ok(Some((axum::body::Bytes::from(sent), pieces)))
            }
        },
    ))
}

fn served(
    path: &Path,
    stats: &Stats,
    status: StatusCode,
    headers: &HeaderMap,
    media: String,
) -> Response {
    let mut ranges = Vec::new();
    if status == StatusCode::OK
        && let Some(range) = header_text(headers, "range")
    {
        let usable = header_text(headers, "if-range").is_none_or(|condition| {
            !condition.starts_with("W/")
                && (condition == stats.last_modified || condition == stats.etag)
        });
        if usable {
            match parse_ranges(range, stats.size) {
                Ok(found) => ranges = found,
                Err(refused) => return refused,
            }
        }
    }
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) => {
            log::error!("Could not read {}: {error}", path.display());
            return super::accounts::internal(&error.to_string()).into_response();
        }
    };
    let (status, pieces, content_type, content_range) = match ranges.as_slice() {
        [] => (status, vec![Piece::File(0, stats.size)], media, None),
        [(start, end)] => (
            StatusCode::PARTIAL_CONTENT,
            vec![Piece::File(*start, *end)],
            media,
            Some(format!("bytes {start}-{}/{}", end - 1, stats.size)),
        ),
        many => {
            let boundary = crate::application_keys::random_hex(13);
            let mut pieces = Vec::new();
            for (start, end) in many {
                pieces.push(Piece::Text(format!(
                    "--{boundary}\r\nContent-Type: {media}\r\nContent-Range: bytes {start}-{}/{}\r\n\r\n",
                    end - 1,
                    stats.size
                )));
                pieces.push(Piece::File(*start, *end));
                pieces.push(Piece::Text("\r\n".to_owned()));
            }
            pieces.push(Piece::Text(format!("--{boundary}--")));
            (
                StatusCode::PARTIAL_CONTENT,
                pieces,
                format!("multipart/byteranges; boundary={boundary}"),
                None,
            )
        }
    };
    let length: u64 = pieces
        .iter()
        .map(|piece| match piece {
            Piece::Text(text) => text.len() as u64,
            Piece::File(start, end) => end - start,
        })
        .sum();
    let mut response = (status, pieces_of(file, pieces)).into_response();
    set(&mut response, header::CONTENT_LENGTH, &length.to_string());
    set(&mut response, header::CONTENT_TYPE, &content_type);
    set(&mut response, header::ACCEPT_RANGES, "bytes");
    set(&mut response, header::LAST_MODIFIED, &stats.last_modified);
    set(&mut response, header::ETAG, &stats.etag);
    if let Some(content_range) = content_range {
        set(&mut response, header::CONTENT_RANGE, &content_range);
    }
    response
}

#[cfg(test)]
mod tests;
