// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The icons an administrator uploads for installed applications, as the Python server's
//! `app_icons` keeps them: a PNG of at most [`EDGE`] pixels, `<id>.png` under `app_icons_path`,
//! named by the application's logo `/api/app_icon/<id>`.

use std::path::{Path, PathBuf};

use base64::Engine as _;

use crate::{fsutil, logos, persistence};

/// Where a client finds an application's uploaded icon, followed by the application's id.
pub const ROUTE: &str = "/api/app_icon/";
/// Pixels of the kept icon's longer edge at most.
const EDGE: u32 = 512;
/// Bytes an uploaded picture may be at most.
const MAX_BYTES: usize = 4_000_000;

fn application_id(app_id: &str) -> bool {
    (1..=64).contains(&app_id.len())
        && app_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

/// The file an application's icon is kept in.
///
/// # Errors
///
/// An id no file can be named by.
fn path(directory: &Path, app_id: &str) -> Result<PathBuf, String> {
    if !application_id(app_id) {
        return Err(format!("'{app_id}' is not an application id."));
    }
    fsutil::safe_join(directory, &[&format!("{app_id}.png")])
        .ok_or_else(|| format!("'{app_id}' is not an application id."))
}

/// An application's uploaded icon; none where it has none or `app_id` names no file.
///
/// # Errors
///
/// The icon's file or object cannot be read.
pub fn read(directory: &Path, app_id: &str) -> std::io::Result<Option<Vec<u8>>> {
    match path(directory, app_id) {
        Ok(path) => persistence::read_bytes(&path),
        Err(_) => Ok(None),
    }
}

fn write(directory: &Path, app_id: &str, picture: &[u8]) -> Result<String, String> {
    let file = path(directory, app_id)?;
    persistence::write_bytes(&file, picture).map_err(|error| error.to_string())?;
    log::info!("Saved the icon of application {app_id}");
    Ok(format!("{ROUTE}{app_id}"))
}

/// Keep the icon a logo carries for an application, and the logo it is named by: base64 picture
/// data (bare or a `data:` URL) kept as its icon, another application's [`ROUTE`] copied, any
/// other address as it is.
///
/// # Errors
///
/// Picture data that is no picture [`logos::to_png`] takes, or larger than 4 MB.
pub fn save(directory: &Path, app_id: &str, logo: &str) -> Result<String, String> {
    if logo.is_empty()
        || logo.starts_with("http://")
        || logo.starts_with("https://")
        || logo.starts_with(logos::ROUTE)
        || logo == format!("{ROUTE}{app_id}")
    {
        return Ok(logo.to_owned());
    }
    if let Some(other) = logo.strip_prefix(ROUTE) {
        return match read(directory, other) {
            Ok(Some(copied)) if !copied.is_empty() => write(directory, app_id, &copied),
            _ => Ok(String::new()),
        };
    }
    let encoded = if logo.starts_with("data:") {
        logo.split_once(',').map_or("", |(_, data)| data)
    } else {
        logo
    };
    let Ok(data) = crate::api::STRICT.decode(encoded) else {
        return Ok(logo.to_owned());
    };
    if data.len() > MAX_BYTES {
        return Err("An icon is at most 4 MB.".into());
    }
    write(directory, app_id, &logos::to_png(&data, EDGE)?)
}

/// Remove an application's uploaded icon, unless `logo` still names it.
pub fn forget(directory: &Path, app_id: &str, logo: Option<&str>) {
    if logo == Some(format!("{ROUTE}{app_id}").as_str()) {
        return;
    }
    let Ok(file) = path(directory, app_id) else {
        return;
    };
    if persistence::exists(&file) && persistence::remove(&file).is_ok() {
        log::info!("Removed the icon of application {app_id}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picture(width: u32, height: u32, format: image::ImageFormat) -> String {
        let pixels = image::RgbImage::from_pixel(width, height, image::Rgb([255, 0, 0]));
        let data = if format == image::ImageFormat::Jpeg {
            crate::pillow::jpeg::encode(pixels.as_raw(), width, height, 75).expect("encoded")
        } else {
            let mut data = std::io::Cursor::new(Vec::new());
            pixels.write_to(&mut data, format).expect("encoded");
            data.into_inner()
        };
        base64::engine::general_purpose::STANDARD.encode(data)
    }

    /// `test_an_uploaded_icon_is_kept_as_a_png_and_copied_by_its_route` and
    /// `test_data_that_is_no_picture_is_refused` of the Python server's `test_app_icons.py`.
    #[test]
    fn an_uploaded_icon_is_kept_as_a_png_and_copied_by_its_route() {
        let directory = tempfile::tempdir().expect("a directory");
        let directory = directory.path();
        let jpeg = format!(
            "data:image/jpeg;base64,{}",
            picture(600, 300, image::ImageFormat::Jpeg)
        );
        assert_eq!(
            save(directory, "one", &jpeg),
            Ok("/api/app_icon/one".into())
        );
        let kept = read(directory, "one").expect("readable").expect("kept");
        assert_eq!(
            image::guess_format(&kept).expect("a format"),
            image::ImageFormat::Png
        );
        let decoded = image::load_from_memory(&kept).expect("a picture");
        assert_eq!(decoded.width().max(decoded.height()), EDGE);
        assert_eq!(
            save(directory, "two", "/api/app_icon/one"),
            Ok("/api/app_icon/two".into())
        );
        assert_eq!(
            read(directory, "two").expect("readable"),
            read(directory, "one").expect("readable")
        );
        assert_eq!(
            save(directory, "three", "/api/app_icon/missing"),
            Ok(String::new())
        );
        assert_eq!(
            save(directory, "one", "https://example.com/x.png"),
            Ok("https://example.com/x.png".into())
        );
        forget(directory, "one", Some("/api/app_icon/one"));
        assert!(read(directory, "one").expect("readable").is_some());
        forget(directory, "one", Some("https://example.com/x.png"));
        assert!(read(directory, "one").expect("readable").is_none());
        forget(directory, "two", None);
        assert!(read(directory, "two").expect("readable").is_none());
        assert!(save(directory, "one", "bm90IGEgcGljdHVyZQ==").is_err());
    }

    /// What this server adds: the other values a logo may be, the size limit, and the id.
    #[test]
    fn other_logos_stay_and_pictures_are_held_to_their_limits() {
        let directory = tempfile::tempdir().expect("a directory");
        let directory = directory.path();
        assert_eq!(save(directory, "a", ""), Ok(String::new()));
        assert_eq!(
            save(directory, "a", "/api/logos/0123"),
            Ok("/api/logos/0123".into())
        );
        assert_eq!(
            save(directory, "a", "not base64!"),
            Ok("not base64!".into())
        );
        let wide = picture(4097, 1, image::ImageFormat::Png);
        assert!(
            save(directory, "d", &wide)
                .expect_err("refused")
                .contains("4096 pixels")
        );
        assert!(
            save(directory, "../x", &picture(1, 1, image::ImageFormat::Png))
                .expect_err("refused")
                .contains("not an application id")
        );
        let small = picture(16, 8, image::ImageFormat::Gif);
        assert_eq!(
            save(directory, "small", &small),
            Ok("/api/app_icon/small".into())
        );
        let kept =
            image::load_from_memory(&read(directory, "small").expect("readable").expect("kept"))
                .expect("a picture");
        assert_eq!(
            (kept.width(), kept.height()),
            (16, 8),
            "a smaller picture is not enlarged"
        );
    }
}
