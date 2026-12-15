// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The web client taken out of an image: `server/tests/test_webclient.py`'s unpacking and
//! dashboard cases, on archives as the engine's copy API and a pod write them.

use std::io::Write as _;
use std::os::unix::fs::PermissionsExt as _;

use serde_json::json;

use super::*;

/// A tar of `files` (name, mode, content), its names written as given.
fn archive(files: &[(&str, u32, &str)], gzip: bool) -> Vec<u8> {
    let mut builder = tar::Builder::new(Vec::new());
    for (name, mode, content) in files {
        let mut header = tar::Header::new_ustar();
        header.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes());
        header.set_size(content.len() as u64);
        header.set_mode(*mode);
        header.set_mtime(1_700_000_000);
        header.set_entry_type(tar::EntryType::Regular);
        header.set_cksum();
        builder
            .append(&header, content.as_bytes())
            .expect("appended");
    }
    let data = builder.into_inner().expect("an archive");
    if !gzip {
        return data;
    }
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(&data).expect("compressed");
    encoder.finish().expect("compressed")
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .expect("a directory")
        .map(|entry| {
            entry
                .expect("an entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    names.sort();
    names
}

#[test]
fn the_client_is_unpacked_and_served_by_dashboard() {
    let bundle = tempfile::tempdir().expect("a directory");
    let data = archive(
        &[
            ("./selkies-dashboard/index.html", 0o644, "<html>"),
            ("./selkies-dashboard-wish/index.html", 0o644, "<wish>"),
        ],
        true,
    );
    unpack(&data, bundle.path(), "selkies").expect("unpacked");
    let read = |path: PathBuf| std::fs::read_to_string(path.join("index.html")).expect("a page");
    assert_eq!(read(bundle.path().join("selkies-dashboard")), "<html>");
    let env = |value: Value| value.as_object().cloned().expect("an object");
    let picked =
        |given: Value| dashboard_dir(bundle.path(), Some(&env(given))).expect("a dashboard");
    assert!(
        picked(json!({ "DASHBOARD": "selkies-dashboard-wish" }))
            .ends_with("selkies-dashboard-wish")
    );
    assert!(picked(json!({})).ends_with("selkies-dashboard"));
    assert!(picked(json!({ "DASHBOARD": "missing" })).ends_with("selkies-dashboard"));
    assert_eq!(
        bundle_dir("/n", "sha256:abc123"),
        PathBuf::from("/n/web/abc123")
    );
}

#[test]
fn a_copy_of_the_directory_itself_is_taken_as_its_contents() {
    let bundle = tempfile::tempdir().expect("a directory");
    let data = archive(
        &[
            ("selkies/selkies-dashboard/index.html", 0o644, "<html>"),
            ("selkies/www/icon.png", 0o644, "x"),
        ],
        false,
    );
    unpack(&data, bundle.path(), "selkies").expect("unpacked");
    assert_eq!(names(bundle.path()), ["selkies-dashboard", "www"]);
    assert_eq!(
        dashboard_dir(bundle.path(), None),
        Some(bundle.path().join("selkies-dashboard"))
    );
    let single = tempfile::tempdir().expect("a directory");
    let data = archive(
        &[
            ("selkies/web/index.html", 0o644, "<html>"),
            ("selkies/aaa/index.html", 0o644, "<other>"),
        ],
        false,
    );
    unpack(&data, single.path(), "selkies").expect("unpacked");
    assert_eq!(
        dashboard_dir(single.path(), None),
        Some(single.path().join("web"))
    );
    let none = tempfile::tempdir().expect("a directory");
    unpack(
        &archive(&[("./readme.txt", 0o644, "no client")], false),
        none.path(),
        "selkies",
    )
    .expect("unpacked");
    assert_eq!(dashboard_dir(none.path(), None), None);
}

#[test]
fn an_export_that_escapes_the_bundle_is_refused_whole() {
    let place = tempfile::tempdir().expect("a directory");
    let bundle = place.path().join("bundle");
    std::fs::create_dir(&bundle).expect("a directory");
    let data = archive(
        &[
            ("./selkies-dashboard/index.html", 0o644, "<html>"),
            ("../outside.html", 0o644, "x"),
        ],
        true,
    );
    let refused = unpack(&data, &bundle, "selkies").expect_err("refused");
    assert!(refused.contains("outside the bundle"), "{refused}");
    assert!(names(&bundle).is_empty(), "nothing is written");
    assert!(!place.path().join("outside.html").exists());
    let mut builder = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_ustar();
    header.set_entry_type(tar::EntryType::Symlink);
    header.set_size(0);
    builder
        .append_link(&mut header, "selkies/web/up", "../../../etc")
        .expect("appended");
    let data = builder.into_inner().expect("an archive");
    let refused = unpack(&data, &bundle, "selkies").expect_err("refused");
    assert!(refused.contains("links outside the bundle"), "{refused}");
    // Links that pass a lexical check one by one and lead out together.
    let mut builder = tar::Builder::new(Vec::new());
    for (name, link) in [("d/l", ".."), ("d/l/m", "../..")] {
        let mut header = tar::Header::new_ustar();
        header.set_entry_type(tar::EntryType::Symlink);
        header.set_size(0);
        builder
            .append_link(&mut header, name, link)
            .expect("appended");
    }
    let mut header = tar::Header::new_ustar();
    header.set_size(1);
    header.set_mode(0o644);
    header.set_entry_type(tar::EntryType::Regular);
    builder
        .append_data(&mut header, "d/l/m/x", &b"x"[..])
        .expect("appended");
    let data = builder.into_inner().expect("an archive");
    let refused = unpack(&data, &bundle, "selkies").expect_err("refused");
    assert_eq!(refused, "The export places 'd/l/m' outside the bundle.");
    // A link whose target climbs out through a name that does not exist yet.
    let fresh = place.path().join("fresh");
    std::fs::create_dir(&fresh).expect("a directory");
    let mut builder = tar::Builder::new(Vec::new());
    for (name, link) in [("d/l", ".."), ("d/l/leak", "n/../../x")] {
        let mut header = tar::Header::new_ustar();
        header.set_entry_type(tar::EntryType::Symlink);
        header.set_size(0);
        builder
            .append_link(&mut header, name, link)
            .expect("appended");
    }
    let data = builder.into_inner().expect("an archive");
    let refused = unpack(&data, &fresh, "selkies").expect_err("refused");
    assert_eq!(refused, "The export places 'd/l/leak' outside the bundle.");
    assert!(
        !place.path().join("x").exists()
            && !place.path().parent().expect("a parent").join("x").exists()
    );
}

#[test]
fn files_are_unpacked_as_the_data_filter_unpacks_them() {
    let bundle = tempfile::tempdir().expect("a directory");
    let data = archive(
        &[
            ("selkies/web/index.html", 0o4777, "<html>"),
            ("selkies/web/plain.js", 0o466, "x"),
            ("selkies/web/own.css", 0o640, "y"),
        ],
        false,
    );
    let mut builder = tar::Builder::new(data[..data.len() - 1024].to_vec());
    let mut header = tar::Header::new_ustar();
    header.set_entry_type(tar::EntryType::Symlink);
    header.set_size(0);
    builder
        .append_link(&mut header, "selkies/web/latest.html", "index.html")
        .expect("appended");
    let mut fifo = tar::Header::new_ustar();
    fifo.set_entry_type(tar::EntryType::Fifo);
    fifo.set_size(0);
    builder
        .append_data(&mut fifo, "selkies/web/pipe", std::io::empty())
        .expect("appended");
    let data = builder.into_inner().expect("an archive");
    unpack(&data, bundle.path(), "selkies").expect("unpacked");
    let web = bundle.path().join("web");
    let mode = |name: &str| {
        std::fs::metadata(web.join(name))
            .expect("a file")
            .permissions()
            .mode()
            & 0o7777
    };
    assert_eq!(mode("index.html"), 0o755);
    assert_eq!(mode("plain.js"), 0o644);
    assert_eq!(mode("own.css"), 0o640);
    assert_eq!(
        std::fs::read_link(web.join("latest.html")).expect("a link"),
        PathBuf::from("index.html")
    );
    assert!(!web.join("pipe").exists(), "a pipe is passed over");
    let modified = std::fs::metadata(web.join("own.css"))
        .and_then(|meta| meta.modified())
        .expect("a time");
    assert_eq!(
        modified,
        std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000)
    );
}
