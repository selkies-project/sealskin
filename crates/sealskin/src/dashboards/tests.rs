// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::*;

fn schemes() -> Vec<String> {
    link_schemes("mailto,tel,ssh,sftp,rdp,vnc")
}

fn link(fields: &Value) -> Checked<Map<String, Value>> {
    let mut body =
        object(json!({"id": "t1", "kind": "link", "name": "Wiki", "url": "https://wiki.corp/"}));
    body.extend(fields.as_object().cloned().unwrap_or_default());
    tile(&Value::Object(body), &schemes())
}

fn settings(value: Value) -> Map<String, Value> {
    object(value)
}

#[test]
fn a_link_a_browser_would_run_or_no_scheme_lists_is_refused() {
    for url in [
        "javascript:alert(1)",
        "JaVaScRiPt:alert(1)",
        " javascript:alert(1)",
        "data:text/html,<script>1</script>",
        "vbscript:x",
        "file:///etc/passwd",
        "blob:https://x/1",
        "steam://run/1",
        "https://",
        "https://a b",
        "//wiki.corp/",
        "wiki.corp",
    ] {
        assert!(link(&json!({ "url": url })).is_err(), "{url}");
    }
}

#[test]
fn listed_schemes_are_taken_and_the_never_list_overrides_the_setting() {
    assert_eq!(
        link(&json!({"url": "ssh://{username}@bastion.corp"})).expect("a link")["url"],
        "ssh://{username}@bastion.corp"
    );
    let listed = link_schemes("steam, javascript, DATA:, rdp");
    assert_eq!(listed, ["http", "https", "steam", "rdp"]);
    assert!(check_link("steam://run/1", false, &listed).is_ok());
    for url in ["javascript:alert(1)", "data:text/html,x"] {
        assert!(check_link(url, false, &listed).is_err());
    }
    for mode in ["same", "isolated"] {
        assert!(link(&json!({"url": "rdp://host", "open": mode})).is_err());
    }
    let bundle = json!({"id": "b", "kind": "bundle", "name": "Morning", "urls": ["https://a.corp/", "ssh://b"]});
    assert!(tile(&bundle, &schemes()).is_err());
}

#[test]
fn a_user_gets_the_dashboards_that_name_them_with_their_name_filled_in() {
    let folder = tempfile::tempdir().expect("a directory");
    let dashboards = Dashboards::new(folder.path(), "mailto,tel,ssh,sftp,rdp,vnc");
    let library = library_body(&object(json!({"widgets": [
        {"id": "ops-feed", "name": "Ops", "type": "text", "config": {"text": "hi"}, "groups": ["ops"]},
        {"id": "news", "name": "News", "type": "text", "config": {"text": "all"}},
    ]})))
    .expect("a library");
    dashboards.save_library(&library).expect("kept");
    let boards = boards_body(&object(json!({"boards": [
        {"id": "ops", "name": "Ops", "groups": ["ops"], "locked": true, "tiles": [
            {"id": "t1", "kind": "link", "name": "Wiki", "url": "https://files.corp/~{username}/", "x": 2, "y": 1, "w": 3},
            {"id": "w1", "kind": "widget", "widget": "ops-feed", "x": 5, "y": 1},
            {"id": "w2", "kind": "widget", "widget": "gone"},
        ]},
        {"id": "everyone", "name": "Everyone", "tiles": [
            {"id": "apps", "kind": "apps", "x": 4, "w": 2, "y": 3},
            {"id": "w", "kind": "widget", "widget": "ops-feed"},
        ]},
    ]})), &schemes())
    .expect("boards");
    dashboards.save_boards(&boards).expect("kept");
    let (ops, plain) = (vec!["ops".to_owned()], vec!["default".to_owned()]);
    let empty = Map::new();
    let alice = Viewer {
        username: "alice@corp",
        is_admin: false,
        groups: &ops,
        effective: &empty,
    };
    let bob = Viewer {
        username: "bob",
        is_admin: false,
        groups: &plain,
        effective: &empty,
    };
    let (alice, bob) = (dashboards.view(&alice, &[]), dashboards.view(&bob, &[]));
    let ids = |view: &Value| -> Vec<Value> {
        view["boards"]
            .as_array()
            .expect("boards")
            .iter()
            .map(|board| board["id"].clone())
            .collect()
    };
    assert_eq!(ids(&alice), [json!("ops"), json!("everyone")]);
    assert_eq!(ids(&bob), [json!("everyone")]);
    assert_eq!(alice["boards"][0]["locked"], true);
    assert!(alice["boards"][0].get("groups").is_none());
    let tiles = alice["boards"][0]["tiles"].as_array().expect("tiles");
    assert_eq!(tiles.len(), 2);
    assert_eq!(tiles[0]["url"], "https://files.corp/~alice%40corp/");
    assert_eq!((&tiles[1]["x"], &tiles[1]["w"]), (&json!(5), &json!(1)));
    let catalog = &bob["boards"][0]["tiles"][0];
    assert_eq!(
        (&catalog["kind"], &catalog["x"], &catalog["w"]),
        (&json!("apps"), &json!(0), &json!(12))
    );
    assert_eq!(bob["boards"][0]["tiles"].as_array().map(Vec::len), Some(1));
    assert_eq!(alice["widgets"].as_array().map(Vec::len), Some(2));
    assert_eq!(
        bob["widgets"],
        json!([{"id": "news", "name": "News", "type": "text", "w": 3, "h": 2}])
    );
}

#[test]
fn without_dashboards_the_page_is_the_brands_links_and_the_applications() {
    let folder = tempfile::tempdir().expect("a directory");
    let dashboards = Dashboards::new(folder.path(), "");
    let links = [object(
        json!({"name": "Docs", "url": "https://docs.corp/", "icon": "", "open": "isolated"}),
    )];
    let plain = vec!["default".to_owned()];
    let empty = Map::new();
    let bob = Viewer {
        username: "bob",
        is_admin: false,
        groups: &plain,
        effective: &empty,
    };
    let board = &dashboards.view(&bob, &links)["boards"][0];
    assert_eq!(board["id"], "default");
    let placed: Vec<(Value, Value)> = board["tiles"]
        .as_array()
        .expect("tiles")
        .iter()
        .map(|tile| (tile["kind"].clone(), tile["y"].clone()))
        .collect();
    assert_eq!(
        placed,
        [(json!("link"), json!(0)), (json!("apps"), json!(1))]
    );
    assert_eq!(board["tiles"][0]["open"], "isolated");
}

#[test]
fn two_tiles_of_one_id_and_two_catalogs_are_refused() {
    let one = json!({"id": "t1", "kind": "link", "name": "Wiki", "url": "https://wiki.corp/"});
    assert!(
        dashboard(
            &json!({"id": "d", "name": "D", "tiles": [one, one]}),
            &schemes()
        )
        .is_err()
    );
    let apps = json!({"id": "d", "name": "D", "tiles": [{"id": "a", "kind": "apps"}, {"id": "b", "kind": "apps"}]});
    assert!(dashboard(&apps, &schemes()).is_err());
    let heading = tile(
        &json!({"id": "w", "kind": "heading", "name": "Tools", "x": 10, "w": 6}),
        &schemes(),
    )
    .expect("a tile");
    assert_eq!(heading["w"], 2);
    let folder = tempfile::tempdir().expect("a directory");
    let dashboards = Dashboards::new(folder.path(), "");
    let twice = boards_body(
        &object(json!({"boards": [{"id": "d", "name": "D"}, {"id": "d", "name": "E"}]})),
        &schemes(),
    )
    .expect("boards");
    assert!(matches!(
        dashboards.save_boards(&twice),
        Err(Refused::Invalid(_))
    ));
}

#[test]
fn a_record_edited_by_hand_keeps_its_valid_entries() {
    let folder = tempfile::tempdir().expect("a directory");
    std::fs::write(
        folder.path().join("boards.yml"),
        "boards:\n- id: ok\n  name: Fine\n- id: bad\n  name: Bad\n  tiles:\n  - id: t\n    kind: link\n    name: x\n    url: javascript:1\n- junk\n",
    )
    .expect("written");
    let dashboards = Dashboards::new(folder.path(), "");
    let ids: Vec<Value> = dashboards
        .boards()
        .iter()
        .map(|board| board["id"].clone())
        .collect();
    assert_eq!(ids, [json!("ok")]);
}

#[test]
fn what_a_user_may_change_follows_their_settings() {
    let folder = tempfile::tempdir().expect("a directory");
    let dashboards = Dashboards::new(folder.path(), "");
    let groups = Vec::new();
    let policy = |effective: &Map<String, Value>| {
        let viewer = Viewer {
            username: "u",
            is_admin: false,
            groups: &groups,
            effective,
        };
        let policy = dashboards.policy(&viewer);
        (
            policy["customize"].clone(),
            policy["links"].clone(),
            policy["feeds"].clone(),
        )
    };
    assert_eq!(policy(&Map::new()), (json!(true), json!(true), json!(true)));
    assert_eq!(
        policy(&settings(json!({"dashboard_feeds": false}))),
        (json!(true), json!(true), json!(false))
    );
    assert_eq!(
        policy(&settings(json!({"dashboard_customize": false}))),
        (json!(false), json!(false), json!(false))
    );
}

#[test]
fn a_dashboard_kept_as_sections_is_read_onto_the_grid() {
    let board = dashboard(
        &json!({"id": "old", "name": "Old", "sections": [
            {"id": "sessions", "kind": "sessions"},
            {"id": "s1", "name": "Work", "tiles": [
                {"id": "a", "kind": "heading", "name": "A", "w": 5},
                {"id": "b", "kind": "heading", "name": "B", "w": 6, "h": 2},
                {"id": "c", "kind": "heading", "name": "C", "w": 4},
            ]},
            {"id": "apps", "kind": "apps"},
        ]}),
        &schemes(),
    )
    .expect("a dashboard");
    let placed: Vec<Value> = board["tiles"]
        .as_array()
        .expect("tiles")
        .iter()
        .map(|tile| {
            json!([
                tile["id"],
                tile["kind"],
                tile["x"],
                tile["y"],
                tile["w"],
                tile["h"]
            ])
        })
        .collect();
    assert_eq!(
        placed,
        [
            json!(["s1", "heading", 0, 0, 12, 1]),
            json!(["a", "heading", 0, 1, 5, 1]),
            json!(["b", "heading", 5, 1, 6, 2]),
            json!(["c", "heading", 0, 3, 4, 1]),
            json!(["apps", "apps", 0, 4, 12, 1]),
        ]
    );
    let kept = dashboard(&json!({"id": "d", "name": "D", "tiles": [{"id": "sessions", "kind": "sessions"}, {"id": "apps", "kind": "apps"}]}), &schemes()).expect("a dashboard");
    assert_eq!(kept["tiles"].as_array().map(Vec::len), Some(1));
}

#[test]
fn icons_are_classes_pack_names_uploads_or_https_and_come_from_this_server() {
    for icon in [
        "fa-book",
        "fab fa-github",
        "di-plex",
        "sh-jellyfin",
        "si-github",
        "mdi-home-assistant",
        "https://corp/x.png",
        "icon:0123456789abcdef",
    ] {
        assert_eq!(link(&json!({"icon": icon})).expect("a link")["icon"], icon);
    }
    for icon in [
        "javascript:alert(1)",
        "http://corp/x.png",
        "di-../../etc",
        "xx-plex",
        "icon:zz",
        "<img>",
    ] {
        assert!(link(&json!({"icon": icon})).is_err(), "{icon}");
    }
    let plex = icon_image("di-plex");
    let name = plex.strip_prefix(crate::logos::ROUTE).expect("served here");
    assert_eq!(
        crate::logos::address_of(name)
            .map(|(address, _)| address)
            .as_deref(),
        Some("https://cdn.jsdelivr.net/gh/homarr-labs/dashboard-icons/png/plex.png")
    );
    let names: Vec<String> = ["di-plex", "fa-book", "https://evil/x"]
        .iter()
        .map(|name| (*name).to_owned())
        .collect();
    assert_eq!(pack_images(&names), json!({ "di-plex": plex }));
    let folder = tempfile::tempdir().expect("a directory");
    let dashboards = Dashboards::new(folder.path(), "");
    let mut picture = std::io::Cursor::new(Vec::new());
    image::RgbImage::from_pixel(800, 400, image::Rgb([200, 30, 30]))
        .write_to(&mut picture, image::ImageFormat::Jpeg)
        .expect("a JPEG");
    let encoded = base64::engine::general_purpose::STANDARD.encode(picture.into_inner());
    let saved = dashboards
        .save_icon(&format!("data:image/jpeg;base64,{encoded}"))
        .expect("kept");
    let hash = saved.strip_prefix("icon:").expect("an icon");
    let kept = image::load_from_memory(&dashboards.icon(hash).expect("served")).expect("a picture");
    assert_eq!((kept.width(), kept.height()), (192, 96));
    assert_eq!(icon_image(&saved), format!("/api/dashboard/icons/{hash}"));
    dashboards.load();
    assert!(dashboards.icon(hash).is_some() && dashboards.icon(&"0".repeat(16)).is_none());
    for data in [
        "not base64!".to_owned(),
        base64::engine::general_purpose::STANDARD.encode("<svg onload=alert(1)>"),
        base64::engine::general_purpose::STANDARD.encode(b"MZ\x90\x00"),
    ] {
        assert!(dashboards.save_icon(&data).is_err());
    }
}

#[test]
fn a_page_names_its_icons_in_its_order() {
    let base = url::Url::parse("https://site.example/a/page.html").expect("an address");
    let page = r#"<html><head><!-- <link rel="icon" href="/hidden.png"> -->
<LINK REL="Shortcut Icon" HREF="../icon.png?a=1&amp;b=2"><link rel=stylesheet href=x.css>
<link href='https://cdn.example/apple.png' rel='apple-touch-icon'></head></html>"#;
    assert_eq!(
        page_icons(page, &base),
        [
            "https://site.example/icon.png?a=1&b=2",
            "https://cdn.example/apple.png"
        ]
    );
}
