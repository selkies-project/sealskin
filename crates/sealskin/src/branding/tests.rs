// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The brand: the cases of the Python server's `test_branding.py`, and the pages and palettes the
//! Python server wrote (`tests/fixtures/write_branding.py`).

use super::*;
use base64::Engine as _;

fn fixture(name: &str) -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/branding")
        .join(name);
    serde_json::from_str(&std::fs::read_to_string(path).expect("a fixture")).expect("JSON")
}

/// A picture of a format, base64 encoded.
fn picture(width: u32, height: u32, format: image::ImageFormat) -> String {
    let pixels = image::RgbImage::from_pixel(width, height, image::Rgb([10, 20, 30]));
    let data = if format == image::ImageFormat::Jpeg {
        crate::pillow::jpeg::encode(pixels.as_raw(), width, height, 75).expect("encoded")
    } else {
        let mut data = std::io::Cursor::new(Vec::new());
        pixels.write_to(&mut data, format).expect("encoded");
        data.into_inner()
    };
    base64::engine::general_purpose::STANDARD.encode(data)
}

fn object(value: Value) -> Map<String, Value> {
    value.as_object().cloned().expect("an object")
}

fn brand() -> (tempfile::TempDir, Brand) {
    let directory = tempfile::tempdir().expect("a directory");
    let brand = Brand::load(directory.path());
    (directory, brand)
}

#[test]
fn the_palette_is_the_one_python_derives() {
    let Value::Object(palettes) = fixture("palettes.json") else {
        unreachable!("an object")
    };
    for (accent, css) in palettes {
        assert_eq!(accent_css(&accent), css, "{accent}");
    }
}

#[test]
fn every_page_wears_the_brand_as_python_dresses_it() {
    let pages = fixture("pages.json");
    let page = pages["page"].as_str().expect("the page");
    let logo = std::fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/parity/fixtures/logo.png"),
    )
    .expect("the logo");
    for case in pages["cases"].as_array().expect("cases") {
        let (_directory, mut brand) = brand();
        let record = validate(&object(case["record"].clone())).expect("valid");
        brand.save(record).expect("saved");
        if case["logo"] == json!(true) {
            let encoded = base64::engine::general_purpose::STANDARD.encode(&logo);
            brand.save_image("logo", &encoded, "").expect("kept");
        }
        let id = case["brand"].as_str().expect("an id");
        assert_eq!(
            brand.page(page, id),
            case["page"].as_str().expect("a page"),
            "{case}"
        );
    }
}

#[test]
fn the_defaults_leave_the_pages_as_built() {
    let (_directory, brand) = brand();
    let page = brand.page("<head><title>SealSkin</title></head>", "");
    assert!(page.contains("<title>SealSkin</title>"));
    assert!(page.contains("<meta name=\"application-name\" content=\"SealSkin\">"));
    assert!(!page.contains("<style>"));
    assert_eq!(brand.view("")["is_default"], json!(true));
}

#[test]
fn pictures_are_checked_and_replaced_by_kind() {
    let (directory, mut brand) = brand();
    brand
        .save_image(
            "wallpaper",
            &picture(300, 200, image::ImageFormat::Jpeg),
            "",
        )
        .expect("kept");
    assert_eq!(brand.image("wallpaper", "")["type"], json!("image/jpeg"));
    let first = brand.image("wallpaper", "")["url"].clone();
    brand
        .save_image(
            "wallpaper",
            &picture(300, 200, image::ImageFormat::WebP),
            "",
        )
        .expect("kept");
    assert_eq!(brand.image("wallpaper", "")["type"], json!("image/webp"));
    assert_ne!(brand.image("wallpaper", "")["url"], first);
    assert_eq!(
        persistence::list_names(directory.path()),
        ["wallpaper.webp"]
    );
    let refused = |result: Result<(), Refused>| result.expect_err("refused").1;
    let not_a_picture = base64::engine::general_purpose::STANDARD.encode(b"not a picture");
    assert!(refused(brand.save_image("logo", &not_a_picture, "")).contains("not a PNG"));
    let mut large = b"\x89PNG".to_vec();
    large.extend(std::iter::repeat_n(b'0', 1_100_000));
    let large = base64::engine::general_purpose::STANDARD.encode(large);
    assert!(refused(brand.save_image("logo", &large, "")).contains("at most"));
    assert!(
        refused(brand.save_image("banner", &picture(4, 4, image::ImageFormat::Png), ""))
            .contains("logo or a wallpaper")
    );
    brand.reset().expect("reset");
    assert_eq!(brand.view("")["is_default"], json!(true));
    assert!(brand.image("wallpaper", "").is_null());
}

#[test]
fn a_broken_record_leaves_the_defaults() {
    let directory = tempfile::tempdir().expect("a directory");
    std::fs::write(directory.path().join(YAML_NAME), "name: ''\naccent: red\n").expect("written");
    let brand = Brand::load(directory.path());
    assert_eq!(brand.record, defaults());
}

#[test]
fn links_and_the_logo_link_are_checked() {
    assert!(validate(&object(json!({ "logo_link": "javascript:alert(1)" }))).is_err());
    assert!(
        validate(&object(
            json!({ "links": [{ "name": "Wiki", "url": "ftp://wiki" }] })
        ))
        .is_err()
    );
    assert!(
        validate(&object(
            json!({ "links": [{ "name": "Wiki", "url": "https://wiki", "icon": "<img>" }] })
        ))
        .is_err()
    );
    let record = validate(&object(json!({
        "links": [{ "name": "Wiki", "url": "https://wiki", "icon": "fab   fa-github", "open": "isolated" }]
    })))
    .expect("valid");
    assert_eq!(record["links"][0]["open"], json!("isolated"));
    assert_eq!(record["links"][0]["icon"], json!("fab fa-github"));
}

#[test]
fn apps_sessions_and_links_hand_out_the_served_address() {
    let (_directory, mut brand) = brand();
    let record = validate(&object(json!({ "links": [
        { "name": "Wiki", "url": "https://wiki", "icon": "https://example.invalid/wiki.png" },
        { "name": "Docs", "url": "https://docs", "icon": "fa-book" },
    ] })))
    .expect("valid");
    brand.save(record).expect("saved");
    let view = brand.view("");
    let links = &view["links"];
    assert_eq!(links[0]["icon"], "https://example.invalid/wiki.png");
    assert!(
        links[0]["image"]
            .as_str()
            .is_some_and(|image| image.starts_with(crate::logos::ROUTE))
    );
    assert_eq!(links[1]["image"], "");
    let again = validate(view.as_object().expect("a brand")).expect("valid");
    assert_eq!(
        again["links"][0]["icon"],
        "https://example.invalid/wiki.png"
    );
}

#[test]
fn a_variant_is_worn_at_its_host_names_and_by_its_groups_with_its_own_pictures() {
    let (_directory, mut brand) = brand();
    let record = validate(&object(json!({
        "name": "Acme", "accent": "#336699", "variants": [
            { "id": "render", "label": "Render farm", "hosts": ["Render.Example.org", "*.farm.example.org"], "name": "Render Farm", "accent": "#aa3300", "wallpaper_forced": true },
            { "id": "ops", "label": "Operations", "groups": ["ops"], "name": "Ops Portal" },
        ]
    })))
    .expect("valid");
    brand.save(record).expect("saved");
    brand
        .save_image("logo", &picture(64, 32, image::ImageFormat::Png), "")
        .expect("kept");
    brand
        .save_image("logo", &picture(40, 40, image::ImageFormat::Png), "render")
        .expect("kept");
    brand
        .save_image(
            "wallpaper",
            &picture(300, 200, image::ImageFormat::Jpeg),
            "ops",
        )
        .expect("kept");
    let chosen: Vec<String> = [
        "render.example.org:8443",
        "a.farm.example.org",
        "farm.example.org",
        "portal.example.org",
        "[::1]:8443",
        "",
    ]
    .iter()
    .map(|host| brand.choose(host, &[]))
    .collect();
    assert_eq!(chosen, ["render", "render", "", "", "", ""]);
    assert_eq!(
        brand.choose("portal.example.org", &["staff".into(), "ops".into()]),
        "ops"
    );
    assert_eq!(
        brand.choose("render.example.org", &["ops".into()]),
        "render"
    );
    let farm = brand.page("<head><title>SealSkin</title></head>", "render");
    assert!(
        farm.contains("<title>Render Farm</title>") && farm.contains("--accent-primary:#aa3300")
    );
    assert!(farm.contains("&amp;b=render"));
    let (render, ops, own) = (brand.view("render"), brand.view("ops"), brand.view(""));
    assert_eq!(render["logo"]["width"], json!(40));
    assert!(render["wallpaper"].is_null());
    assert_eq!(
        render["hosts"],
        json!(["render.example.org", "*.farm.example.org"])
    );
    assert_eq!(ops["logo"]["url"], own["logo"]["url"]);
    assert!(
        ops["wallpaper"]["url"]
            .as_str()
            .is_some_and(|url| url.ends_with("&b=ops"))
    );
    assert!(own["wallpaper"].is_null());
    assert_ne!(
        brand.image_bytes("logo", "render"),
        brand.image_bytes("logo", "ops")
    );
    assert_eq!(
        brand.image_bytes("logo", "../../x"),
        brand.image_bytes("logo", "")
    );
    let names: Vec<Value> = brand
        .views()
        .as_array()
        .expect("views")
        .iter()
        .map(|view| view["name"].clone())
        .collect();
    assert_eq!(
        names,
        [json!("Acme"), json!("Render Farm"), json!("Ops Portal")]
    );
    let record = validate(&object(json!({
        "name": "Acme", "variants": [{ "id": "ops", "label": "Operations", "groups": ["ops"] }]
    })))
    .expect("valid");
    brand.save(record).expect("saved");
    assert_eq!(brand.choose("render.example.org", &[]), "");
    assert!(
        !brand.images.contains_key("logo.render") && brand.images.contains_key("wallpaper.ops")
    );
    for bad in [
        json!({ "hosts": ["https://x"] }),
        json!({ "hosts": ["x:8443"] }),
        json!({ "id": "a.b" }),
    ] {
        let mut variant = object(json!({ "id": "v", "label": "V" }));
        variant.extend(object(bad));
        assert!(validate(&object(json!({ "variants": [variant] }))).is_err());
    }
    assert!(
        validate(&object(
            json!({ "variants": [{ "id": "v", "label": "A" }, { "id": "v", "label": "B" }] })
        ))
        .is_err()
    );
}

#[test]
fn text_is_escaped_as_python_escapes_it() {
    assert_eq!(
        html_escape("<a href=\"x\">'&'</a>"),
        "&lt;a href=&quot;x&quot;&gt;&#x27;&amp;&#x27;&lt;/a&gt;"
    );
    assert_eq!(
        ascii_json(&json!({ "b": "\u{e9}\u{1f9ad}\u{7f}", "a": [1, true] })),
        r#"{"b":"\u00e9\ud83e\uddad\u007f","a":[1,true]}"#
    );
}

/// Broken PNGs an icon upload answers otherwise than Pillow: the png crate checks the checksum of
/// every image data chunk and wants an `IEND`, and Pillow refuses a chunk past the image data
/// whose length runs past the end, which the png crate never reads.
/// Icons refused here that Pillow keeps: image data whose checksum is off, and no `IEND`, both
/// a corrupt PNG by its specification, which the png crate holds to.
const ICON_GAPS: [&str; 3] = [
    "checksum of IDAT off",
    "checksum of the second image data chunk off",
    "no IEND",
];

#[test]
fn a_jpeg_is_measured_as_pillows_open_measures_it() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/pictures/jpegs.json");
    let cases: Value =
        serde_json::from_str(&std::fs::read_to_string(path).expect("a fixture")).expect("JSON");
    for case in cases.as_array().expect("cases") {
        let data = base64::engine::general_purpose::STANDARD
            .decode(case["data"].as_str().expect("data"))
            .expect("base64");
        let ours = inspect(&data)
            .map(|(extension, media_type, width, height)| {
                json!([extension, media_type, width, height])
            })
            .unwrap_or_else(|refusal| json!(refusal.1));
        // Pillow refuses a decompression bomb with an exception Python's handler lets through.
        let python = match &case["inspect"] {
            Value::String(answer) if answer == "a 500" => json!(NOT_A_PICTURE),
            answer => answer.clone(),
        };
        assert_eq!(ours, python, "{}", case["name"]);
    }
}

#[test]
fn a_broken_png_is_refused_where_pillows_verify_refuses_it() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/pictures/checks.json");
    let cases: Value =
        serde_json::from_str(&std::fs::read_to_string(path).expect("a fixture")).expect("JSON");
    let mut refused = 0;
    for case in cases.as_array().expect("cases") {
        let data = base64::engine::general_purpose::STANDARD
            .decode(case["data"].as_str().expect("data"))
            .expect("base64");
        let ours = inspect(&data)
            .map(|(extension, media_type, width, height)| {
                json!([extension, media_type, width, height])
            })
            .map_err(|refusal| refusal.1);
        let python = match case.get("kept") {
            Some(kept) => Ok(kept.clone()),
            None => Err(case["refused"].as_str().expect("a refusal").to_owned()),
        };
        refused += usize::from(python.is_err());
        assert_eq!(ours, python, "{}", case["name"]);
        let name = case["name"].as_str().expect("a name");
        let icon = if crate::logos::to_png(&data, 192).is_ok() {
            "kept"
        } else {
            "refused"
        };
        assert_eq!(
            icon == case["icon"],
            !ICON_GAPS.contains(&name),
            "{name}: an icon {icon} here"
        );
    }
    assert!(refused >= 10, "{refused}");
}
