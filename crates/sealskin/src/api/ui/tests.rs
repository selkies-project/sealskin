// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The served UI through the router: the cases of the Python server's `test_web_app.py`,
//! Starlette's `StaticFiles` and `FileResponse` answers the parity scenarios cannot see
//! (conditional requests, `If-Range`, suffix and multiple ranges, `404.html`, a directory's index),
//! and the template schema as the Python server reads it.

use super::*;
use crate::api::router;
use crate::api::tests::start_with;
use axum::body::to_bytes;
use tower::ServiceExt as _;

/// A server whose UI is a directory of the test's own, holding `files`.
fn served(state: &Path, files: &[(&str, &str)]) -> Shared {
    let ui = state.join("ui");
    for (name, text) in files {
        let path = ui.join(name);
        std::fs::create_dir_all(path.parent().expect("a parent")).expect("a directory");
        std::fs::write(path, text).expect("written");
    }
    start_with(state, &[("ui_path", ui.to_str().expect("a path"))])
}

struct Answer {
    status: StatusCode,
    headers: HeaderMap,
    body: Vec<u8>,
}

impl Answer {
    fn header(&self, name: &str) -> &str {
        header_text(&self.headers, name).unwrap_or_default()
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

async fn get(app: &Shared, method: &str, path: &str, headers: &[(&str, &str)]) -> Answer {
    let mut request = Request::builder().method(method).uri(path);
    if !headers.iter().any(|(name, _)| *name == "host") {
        request = request.header("host", "testserver");
    }
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let response = router(app.clone())
        .oneshot(request.body(Body::empty()).expect("a request"))
        .await
        .expect("an answer");
    let status = response.status();
    let headers = response.headers().clone();
    let body = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("a body")
        .to_vec();
    Answer {
        status,
        headers,
        body,
    }
}

const BUILD: &[(&str, &str)] = &[
    ("receive.html", "receive.html"),
    ("popup.html", "popup.html"),
    ("sw.js", "sw.js"),
    ("app.ABCD2345.js", "app.ABCD2345.js"),
    ("i18n/en.0A1B2C3D.js", "i18n/en.0A1B2C3D.js"),
    ("icons/icon128.png", "icons/icon128.png"),
    (
        "vendor/fa.0A1B2C3D/css/all.css",
        "vendor/fa.0A1B2C3D/css/all.css",
    ),
    (
        "index.html",
        "<link rel=\"manifest\" href=\"manifest.webmanifest\"><script src=\"app.ABCD2345.js\"></script>",
    ),
];

#[tokio::test]
async fn the_web_app_lives_at_the_root_and_its_old_address_leads_there() {
    let state = tempfile::tempdir().expect("a directory");
    let app = served(state.path(), BUILD);
    let page = get(&app, "GET", "/", &[]).await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(
        page.text().contains("src=\"/ui/app.ABCD2345.js\"")
            && page.text().contains("href=\"/ui/manifest.webmanifest\"")
    );
    assert_eq!(
        page.header("cross-origin-opener-policy"),
        "same-origin-allow-popups"
    );
    assert!(
        page.header("content-security-policy")
            .starts_with("frame-ancestors 'none'; script-src 'self'")
    );
    let moved = get(&app, "GET", "/ui/?q=terms", &[]).await;
    assert_eq!(
        (moved.status, moved.header("location")),
        (StatusCode::PERMANENT_REDIRECT, "/?q=terms")
    );
    assert_eq!(
        get(&app, "GET", "/ui/index.html", &[])
            .await
            .header("location"),
        "/"
    );
    let moved = get(&app, "GET", "/ui", &[]).await;
    assert_eq!(
        (moved.status, moved.header("location")),
        (StatusCode::TEMPORARY_REDIRECT, "http://testserver/ui/")
    );
}

#[tokio::test]
async fn only_the_app_page_is_isolated() {
    let state = tempfile::tempdir().expect("a directory");
    let app = served(state.path(), BUILD);
    let page = get(&app, "GET", "/", &[]).await;
    assert_eq!(page.header("cache-control"), "no-cache");
    let framed = get(&app, "GET", "/ui/popup.html", &[]).await;
    assert!(framed.header("cross-origin-opener-policy").is_empty());
    assert_eq!(framed.header("content-security-policy"), PAGE_CSP);
    let receive = get(&app, "GET", "/ui/receive.html", &[]).await;
    assert!(receive.header("cross-origin-opener-policy").is_empty());
    assert_eq!(receive.header("content-security-policy"), WEB_APP_CSP);
    assert_eq!(
        get(&app, "GET", "/ui/sw.js", &[])
            .await
            .header("cache-control"),
        "no-cache"
    );
    for hashed in [
        "app.ABCD2345.js",
        "i18n/en.0A1B2C3D.js",
        "vendor/fa.0A1B2C3D/css/all.css",
    ] {
        let cache = get(&app, "GET", &format!("/ui/{hashed}"), &[]).await;
        assert!(
            cache.header("cache-control").contains("immutable"),
            "{hashed}"
        );
    }
    let language = get(&app, "GET", "/ui/i18n/en.0A1B2C3D.js", &[]).await;
    assert!(
        ["text/javascript", "application/javascript"].contains(
            &language
                .header("content-type")
                .split(';')
                .next()
                .unwrap_or_default()
        )
    );
    assert_eq!(
        get(&app, "GET", "/ui/icons/icon128.png", &[])
            .await
            .header("cache-control"),
        "no-cache"
    );
}

#[tokio::test]
async fn every_page_runs_its_own_scripts_alone_and_a_widget_frame_is_sandboxed() {
    let state = tempfile::tempdir().expect("a directory");
    let page = "<!DOCTYPE html><html><head><title>SealSkin</title></head><body></body></html>";
    let app = served(
        state.path(),
        &[
            ("home.html", page),
            ("widget-frame.html", page),
            ("options.html", page),
            ("room/room.html", page),
        ],
    );
    assert_eq!(
        get(&app, "GET", "/ui/home.html", &[])
            .await
            .header("content-security-policy"),
        PAGE_CSP
    );
    let frame = get(&app, "GET", "/ui/widget-frame.html", &[]).await;
    let frame = frame.header("content-security-policy");
    assert!(
        frame.starts_with("sandbox allow-scripts ")
            && !frame.contains("allow-same-origin")
            && !frame.contains("allow-top-navigation")
    );
    assert_eq!(
        get(&app, "GET", "/ui/options.html", &[])
            .await
            .header("content-security-policy"),
        PAGE_CSP
    );
    let room = get(&app, "GET", "/ui/room/room.html", &[]).await;
    assert!(
        room.header("content-security-policy")
            .starts_with("script-src 'self' blob:; worker-src 'self' blob:")
    );
}

#[tokio::test]
async fn opensearch_template_names_the_address_the_browser_used() {
    let state = tempfile::tempdir().expect("a directory");
    let app = served(state.path(), BUILD);
    let answer = get(
        &app,
        "GET",
        "/ui/opensearch.xml",
        &[("host", "sealskin.example:8443")],
    )
    .await;
    assert!(
        answer
            .header("content-type")
            .starts_with("application/opensearchdescription+xml")
    );
    let text = answer.text();
    assert!(
        text.contains("template=\"http://sealskin.example:8443/?q={searchTerms}\""),
        "{text}"
    );
    assert!(text.contains("http://sealskin.example:8443/ui/icons/icon128.png"));
}

#[tokio::test]
async fn files_are_served_by_range_as_starlette_serves_them() {
    let state = tempfile::tempdir().expect("a directory");
    let app = served(state.path(), &[("data.txt", "0123456789")]);
    let whole = get(&app, "GET", "/ui/data.txt", &[]).await;
    assert_eq!(
        (whole.status, whole.text().as_str()),
        (StatusCode::OK, "0123456789")
    );
    assert_eq!(whole.header("accept-ranges"), "bytes");
    let part = |range: &'static str| {
        let app = app.clone();
        async move { get(&app, "GET", "/ui/data.txt", &[("range", range)]).await }
    };
    let first = part("bytes=0-3").await;
    assert_eq!(
        (
            first.status,
            first.text().as_str(),
            first.header("content-range")
        ),
        (StatusCode::PARTIAL_CONTENT, "0123", "bytes 0-3/10")
    );
    let suffix = part("bytes=-3").await;
    assert_eq!(
        (suffix.text().as_str(), suffix.header("content-range")),
        ("789", "bytes 7-9/10")
    );
    let open = part("bytes=8-").await;
    assert_eq!(open.text(), "89");
    let past = part("bytes=4-100").await;
    assert_eq!(past.header("content-range"), "bytes 4-9/10");
    let refused = part("bytes=10-").await;
    assert_eq!(
        (refused.status, refused.header("content-range")),
        (StatusCode::RANGE_NOT_SATISFIABLE, "bytes */10")
    );
    assert!(refused.header("cache-control").is_empty());
    let malformed = part("items=0-1").await;
    assert_eq!(
        (malformed.status, malformed.text().as_str()),
        (StatusCode::BAD_REQUEST, "Only support bytes range")
    );
    assert_eq!(
        part("bytes=x").await.text(),
        "Range header: range must be requested"
    );
    assert_eq!(
        part("bytes=5-2").await.text(),
        "Range header: start must be less than end"
    );
    let many = part("bytes=0-1, 1-2, 6-7").await;
    let kind = many.header("content-type").to_owned();
    let boundary = kind
        .strip_prefix("multipart/byteranges; boundary=")
        .expect("a multipart answer");
    assert_eq!(boundary.len(), 26);
    let text = many.text();
    assert!(
        text.contains("Content-Range: bytes 0-2/10\r\n\r\n012\r\n")
            && text.contains("Content-Range: bytes 6-7/10\r\n\r\n67\r\n"),
        "{text}"
    );
    assert!(text.ends_with(&format!("--{boundary}--")));
    let pages = part("bytes=0-1").await;
    assert_eq!(pages.status, StatusCode::PARTIAL_CONTENT);
}

#[tokio::test]
async fn a_file_the_browser_holds_is_not_sent_again() {
    let state = tempfile::tempdir().expect("a directory");
    let app = served(
        state.path(),
        &[("data.txt", "0123456789"), ("page.html", "<p>x</p>")],
    );
    let whole = get(&app, "GET", "/ui/data.txt", &[]).await;
    let etag = whole.header("etag").to_owned();
    let modified = whole.header("last-modified").to_owned();
    assert!(etag.starts_with('"') && etag.len() == 34, "{etag}");
    let weak = format!("\"other\", W/{etag}");
    for headers in [
        vec![("if-none-match", etag.as_str())],
        vec![("if-none-match", weak.as_str())],
        vec![("if-none-match", "*")],
        vec![("if-modified-since", modified.as_str())],
    ] {
        let held = get(&app, "GET", "/ui/data.txt", &headers).await;
        assert_eq!(held.status, StatusCode::NOT_MODIFIED, "{headers:?}");
        assert_eq!(
            (held.header("etag"), held.header("cache-control")),
            (etag.as_str(), "no-cache")
        );
        assert!(held.body.is_empty());
    }
    let changed = get(
        &app,
        "GET",
        "/ui/data.txt",
        &[("if-modified-since", "Thu, 01 Jan 1970 00:00:00 GMT")],
    )
    .await;
    assert_eq!(changed.status, StatusCode::OK);
    let other = get(
        &app,
        "GET",
        "/ui/data.txt",
        &[("range", "bytes=0-1"), ("if-range", "\"other\"")],
    )
    .await;
    assert_eq!(
        (other.status, other.text().as_str()),
        (StatusCode::OK, "0123456789")
    );
    let same = get(
        &app,
        "GET",
        "/ui/data.txt",
        &[("range", "bytes=0-1"), ("if-range", etag.as_str())],
    )
    .await;
    assert_eq!(same.status, StatusCode::PARTIAL_CONTENT);
    let page = get(
        &app,
        "GET",
        "/ui/page.html",
        &[("range", "bytes=0-1"), ("if-none-match", "*")],
    )
    .await;
    assert_eq!(
        page.status,
        StatusCode::OK,
        "a page is answered whole, every time"
    );
    assert!(page.header("etag").is_empty() && page.header("accept-ranges").is_empty());
}

#[tokio::test]
async fn directories_paths_and_methods_are_answered_as_the_mount_answers_them() {
    let state = tempfile::tempdir().expect("a directory");
    let app = served(
        state.path(),
        &[("docs/index.html", "<p>docs</p>"), ("empty/x.txt", "x")],
    );
    let moved = get(&app, "GET", "/ui/docs?a=1", &[]).await;
    assert_eq!(
        (moved.status, moved.header("location")),
        (
            StatusCode::TEMPORARY_REDIRECT,
            "http://testserver/ui/docs/?a=1"
        )
    );
    assert!(
        get(&app, "GET", "/ui/docs/", &[])
            .await
            .text()
            .contains("<p>docs</p>")
    );
    for path in [
        "/ui/empty",
        "/ui/empty/",
        "/ui/%2e%2e/%2e%2e/config/admin.json",
        "/ui/nothing",
        "/ui/x%00y",
    ] {
        let missing = get(&app, "GET", path, &[]).await;
        assert_eq!(
            (missing.status, missing.text().as_str()),
            (StatusCode::NOT_FOUND, "{\"detail\":\"Not Found\"}"),
            "{path}"
        );
    }
    for path in [
        "/ui/empty/x.txt",
        "/ui/manifest.webmanifest",
        "/ui/",
        "/ui/index.html",
    ] {
        let refused = get(&app, "POST", path, &[]).await;
        assert_eq!(
            (refused.status, refused.header("allow")),
            (StatusCode::METHOD_NOT_ALLOWED, "GET, HEAD"),
            "{path}"
        );
    }
    let head = get(&app, "HEAD", "/ui/empty/x.txt", &[]).await;
    assert_eq!(head.status, StatusCode::OK);
    for path in ["/api/admin/apps/templates/a%2Fb", "/app/a%2fb/"] {
        let parted = get(&app, "DELETE", path, &[]).await;
        assert_eq!(
            (parted.status, parted.text().as_str()),
            (StatusCode::NOT_FOUND, "{\"detail\":\"Not Found\"}"),
            "{path}"
        );
    }
    let head = get(&app, "HEAD", "/ui/manifest.webmanifest", &[]).await;
    assert_eq!(
        (head.status, head.header("allow")),
        (StatusCode::NOT_FOUND, ""),
        "the mount's, which has no such file"
    );
    let refused = get(&app, "POST", "/", &[]).await;
    assert_eq!(
        (refused.status, refused.header("allow")),
        (StatusCode::METHOD_NOT_ALLOWED, "GET")
    );
    std::fs::write(state.path().join("ui/404.html"), "<p>lost</p>").expect("written");
    let lost = get(&app, "GET", "/ui/nothing", &[]).await;
    assert_eq!(
        (lost.status, lost.text().as_str()),
        (StatusCode::NOT_FOUND, "<p>lost</p>")
    );
    assert!(lost.header("cache-control").is_empty() && !lost.header("etag").is_empty());
}

#[test]
fn a_page_points_its_assets_at_the_build() {
    let page = r##"<a href="room/"><img src="./x.png"><script src="../a/./b.js"></script><link href="#top"><img src="https://x/y">"##;
    assert_eq!(
        absolutize(page, "/ui/"),
        r##"<a href="/ui/room"><img src="./x.png"><script src="/a/b.js"></script><link href="#top"><img src="https://x/y">"##
    );
    assert_eq!(relative_path("/a//b/../c/"), "a/c");
    assert_eq!(relative_path("/../../x"), "../../x");
    assert_eq!(relative_path("/"), ".");
}

#[test]
fn http_dates_are_read_as_parsedate_reads_them() {
    assert_eq!(
        parse_date("Sun, 06 Nov 1994 08:49:37 GMT"),
        Some([1994, 11, 6, 8, 49, 37])
    );
    assert_eq!(
        parse_date("Sunday, 06-Nov-94 08:49:37 GMT"),
        Some([1994, 11, 6, 8, 49, 37])
    );
    assert_eq!(
        parse_date("Sun Nov  6 08:49:37 1994"),
        Some([1994, 11, 6, 8, 49, 37])
    );
    assert_eq!(parse_date("yesterday"), None);
}

/// The schema this server serves is the one the Python server read from the same file (its
/// `load_template_schema().model_dump()`, recorded).
#[test]
fn the_template_schema_is_the_one_python_read() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/assets/template_schema.yml");
    let ours = template_schema(path).expect("the schema");
    let python: Value = serde_json::from_str(include_str!(
        "../../../tests/fixtures/ui/template_schema.json"
    ))
    .expect("JSON");
    assert_eq!(ours, python);
    let settings = ours["settings"].as_array().expect("settings");
    let mut names: Vec<&str> = settings
        .iter()
        .filter_map(|entry| entry["name"].as_str())
        .collect();
    let count = names.len();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), count, "no setting is named twice");
}

const WEBRTC_GROUPS: [&str; 7] = [
    "mode",
    "transport",
    "stun",
    "turn",
    "turnRest",
    "cloudflare",
    "extra",
];

/// The schema the server serves, read from the repository's file.
fn served_schema() -> Value {
    template_schema(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/assets/template_schema.yml"
    ))
    .expect("the schema")
}

fn texts(values: &Value, field: &str) -> Vec<String> {
    values
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|value| value[field].as_str().map(str::to_owned))
        .collect()
}

#[test]
fn schema_entries_are_well_formed() {
    let schema = served_schema();
    let entries = schema["settings"].as_array().expect("settings");
    let mut names = texts(&schema["settings"], "name");
    let count = names.len();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), count, "duplicate names");
    let sections = texts(&schema["sections"], "id");
    let mut unique = sections.clone();
    unique.sort_unstable();
    unique.dedup();
    assert!(!sections.is_empty() && unique.len() == sections.len());
    assert!(
        schema["sections"]
            .as_array()
            .expect("sections")
            .iter()
            .all(|section| crate::users::truthy(section.get("icon")))
    );
    let categories = ["ui", "app", "hardening", "general", "webrtc", "docker"];
    for entry in entries {
        let name = entry["name"].as_str().expect("a name");
        let text = |field: &str| entry[field].as_str().unwrap_or_default();
        assert!(categories.contains(&text("category")), "{name}");
        assert!(sections.iter().any(|id| id == text("section")), "{name}");
        assert_eq!(
            text("category") == "webrtc",
            text("section") == "webrtc",
            "{name}"
        );
        assert_eq!(
            text("category") == "docker",
            text("section") == "container",
            "{name}"
        );
        if text("category") == "webrtc" {
            assert!(WEBRTC_GROUPS.contains(&text("group")), "{name}");
        } else {
            assert!(text("group").is_empty(), "{name}");
        }
        assert!(
            ["text", "boolean", "select", "yaml"].contains(&text("type")),
            "{name}"
        );
        if text("type") == "boolean" {
            assert!(["true", "false"].contains(&text("default")), "{name}");
        }
        let options = entry["options"].as_array().cloned().unwrap_or_default();
        if text("type") == "select" {
            let values = texts(&entry["options"], "value");
            assert!(
                !values.is_empty() && values.iter().any(|value| value == text("default")),
                "{name}"
            );
            assert!(
                options
                    .iter()
                    .all(|option| crate::users::truthy(option.get("label"))
                        || crate::users::truthy(option.get("label_key"))),
                "{name}"
            );
        } else {
            assert!(options.is_empty(), "{name}");
        }
    }
}

#[test]
fn every_locale_labels_every_setting() {
    let schema = served_schema();
    let keys = |value: &Value| -> std::collections::BTreeSet<String> {
        value
            .as_object()
            .map(|object| object.keys().cloned().collect())
            .unwrap_or_default()
    };
    let sections: std::collections::BTreeSet<String> =
        texts(&schema["sections"], "id").into_iter().collect();
    let names: std::collections::BTreeSet<String> =
        texts(&schema["settings"], "name").into_iter().collect();
    let groups: std::collections::BTreeSet<String> = WEBRTC_GROUPS
        .iter()
        .map(|group| (*group).to_owned())
        .collect();
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../client/src/i18n");
    let mut locales: Vec<std::path::PathBuf> = std::fs::read_dir(&folder)
        .expect("the translations")
        .filter_map(|entry| Some(entry.ok()?.path()))
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
        })
        .collect();
    locales.sort();
    assert!(!locales.is_empty());
    for locale in locales {
        let document: Value =
            serde_json::from_slice(&std::fs::read(&locale).expect("a locale")).expect("JSON");
        let texts = &document["options"]["appTemplates"];
        let label = locale.display();
        assert_eq!(keys(&texts["sections"]), sections, "{label}");
        assert_eq!(keys(&texts["groups"]), groups, "{label}");
        assert_eq!(keys(&texts["settings"]), names, "{label}");
        for entry in schema["settings"].as_array().expect("settings") {
            let name = entry["name"].as_str().expect("a name");
            let text = &texts["settings"][name];
            assert!(
                crate::users::truthy(text.get("label"))
                    && crate::users::truthy(text.get("description")),
                "{label} {name}"
            );
            let wanted: std::collections::BTreeSet<String> = label_keys(&entry["options"]);
            assert_eq!(keys(&text["options"]), wanted, "{label} {name}");
        }
    }
}

/// The `label_key`s of a select's options.
fn label_keys(options: &Value) -> std::collections::BTreeSet<String> {
    texts(options, "label_key")
        .into_iter()
        .filter(|key| !key.is_empty())
        .collect()
}

#[tokio::test]
async fn manifest_opens_what_installed_apps_open() {
    let state = tempfile::tempdir().expect("a directory");
    let app = served(state.path(), BUILD);
    let manifest = get(&app, "GET", "/ui/manifest.webmanifest", &[]).await;
    assert!(!manifest.text().contains("file_handlers"));
    {
        let mut catalog = app.catalog.write().await;
        for (id, extensions) in [
            ("app-1", json!(["html", "htm", "pdf"])),
            ("app-2", json!([".PDF", "unknownext", ""])),
        ] {
            let Value::Object(record) = json!({
                "id": id, "source": "Nowhere", "source_app_id": "x", "app_template": "Default", "users": [], "groups": [],
                "auto_update": true, "home_directories": true, "is_meta_app": false,
                "overrides": { "name": id, "logo": "", "url": "", "provider": "docker", "provider_config": {
                    "image": "x", "port": 1, "nvidia_support": false, "dri3_support": false, "type": "app",
                    "url_support": false, "open_support": false, "extensions": extensions,
                } },
            }) else {
                unreachable!("an object literal")
            };
            assert!(catalog.set_record(record).is_some());
        }
    }
    let answer = get(&app, "GET", "/ui/manifest.webmanifest", &[]).await;
    assert_eq!(answer.header("content-type"), "application/manifest+json");
    let manifest: Value = serde_json::from_slice(&answer.body).expect("JSON");
    assert_eq!(
        manifest["file_handlers"],
        json!([{ "action": "/", "accept": { "text/html": [".htm", ".html"], "application/pdf": [".pdf"] } }])
    );
    assert_eq!(
        (&manifest["start_url"], &manifest["scope"]),
        (&json!("/"), &json!("/"))
    );
    assert_eq!(
        manifest["protocol_handlers"],
        json!([{ "protocol": "web+sealskin", "url": "/?url=%s" }])
    );
}

#[tokio::test]
async fn the_icon_is_the_store_logo_or_the_uploaded_one() {
    const APP_ID: &str = "0f3a9b2c-1111-4222-8333-444455556666";
    let state = tempfile::tempdir().expect("a directory");
    let app = served(state.path(), BUILD);
    let install = |logo: &str| {
        let Value::Object(record) = json!({
            "id": APP_ID, "source": "Test Store", "source_app_id": "firefox", "app_template": "Default",
            "users": ["all"], "groups": [], "auto_update": true, "home_directories": true, "is_meta_app": false,
            "overrides": { "name": "Firefox", "logo": logo, "url": "x", "provider": "docker", "provider_config": {
                "image": "img:latest", "port": 3000, "nvidia_support": false, "dri3_support": true, "type": "browser",
                "url_support": true, "open_support": false, "extensions": [], "env": [], "docker_overrides": {},
            } },
        }) else {
            unreachable!("an object literal")
        };
        record
    };
    let icon = format!("/app/{APP_ID}/icon.png");
    let store = "https://example.invalid/firefox.png";
    let local = crate::logos::local(store, false);
    assert!(local.starts_with("/api/logos/"));
    // A store's logo reaches the catalog as this node's copy of it.
    for logo in [store, local.as_str()] {
        assert!(
            app.catalog
                .write()
                .await
                .set_record(install(logo))
                .is_some()
        );
        let answer = get(&app, "GET", &icon, &[]).await;
        assert_eq!(
            (answer.status, answer.header("location")),
            (StatusCode::FOUND, local.as_str())
        );
    }
    let uploaded = format!("/api/app_icon/{APP_ID}");
    assert!(
        app.catalog
            .write()
            .await
            .set_record(install(&uploaded))
            .is_some()
    );
    let icons = Path::new(&app.settings.app_icons_path);
    std::fs::create_dir_all(icons).expect("a directory");
    std::fs::write(icons.join(format!("{APP_ID}.png")), b"\x89PNG-uploaded").expect("written");
    let answer = get(&app, "GET", &icon, &[]).await;
    assert_eq!(
        (answer.status, answer.body.as_slice()),
        (StatusCode::OK, b"\x89PNG-uploaded".as_slice())
    );
    assert!(app.catalog.write().await.set_record(install("")).is_some());
    assert_eq!(
        get(&app, "GET", &icon, &[]).await.text(),
        "icons/icon128.png"
    );
}

#[tokio::test]
async fn a_file_is_read_as_it_is_sent() {
    use futures_util::StreamExt as _;
    let state = tempfile::tempdir().expect("a directory");
    // A terabyte of nothing: more than the server could hold.
    let size: u64 = 1 << 40;
    let path = state.path().join("large");
    std::fs::File::create(&path)
        .and_then(|file| file.set_len(size))
        .expect("a sparse file");
    let asked = |range: Option<&'static str>| {
        let mut headers = HeaderMap::new();
        if let Some(range) = range {
            headers.insert("range", HeaderValue::from_static(range));
        }
        download(&path, "application/octet-stream", &headers)
    };
    let whole = asked(None);
    assert_eq!(whole.status(), StatusCode::OK);
    assert_eq!(whole.headers()["content-length"], size.to_string());
    let mut pieces = whole.into_body().into_data_stream();
    let first = pieces.next().await.expect("a piece").expect("read");
    assert!(!first.is_empty() && first.len() <= 1024 * 1024);
    let part = asked(Some("bytes=5-6"));
    assert_eq!(part.status(), StatusCode::PARTIAL_CONTENT);
    let body = axum::body::to_bytes(part.into_body(), 16).await;
    assert_eq!(body.expect("the part"), [0, 0].as_slice());
}
