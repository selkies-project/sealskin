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

/// An application's uploaded icon; none where it has none.
#[must_use]
pub fn read(directory: &Path, app_id: &str) -> Option<Vec<u8>> {
    persistence::read_bytes(&path(directory, app_id).ok()?)
        .ok()
        .flatten()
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
            Some(copied) if !copied.is_empty() => write(directory, app_id, &copied),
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
    if file.exists() && persistence::remove(&file).is_ok() {
        log::info!("Removed the icon of application {app_id}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(width: u32, height: u32) -> String {
        let mut data = std::io::Cursor::new(Vec::new());
        image::RgbImage::from_pixel(width, height, image::Rgb([1, 2, 3]))
            .write_to(&mut data, image::ImageFormat::Png)
            .expect("encoded");
        base64::engine::general_purpose::STANDARD.encode(data.into_inner())
    }

    /// The cases of `server/tests/test_app_icons.py`.
    #[test]
    fn an_uploaded_icon_is_kept_as_a_png_and_named_by_its_route() {
        let directory = tempfile::tempdir().expect("a directory");
        let directory = directory.path();
        assert_eq!(save(directory, "a", ""), Ok(String::new()));
        assert_eq!(
            save(directory, "a", "https://x/y.png"),
            Ok("https://x/y.png".into())
        );
        assert_eq!(
            save(directory, "a", "/api/logos/0123"),
            Ok("/api/logos/0123".into())
        );
        assert_eq!(
            save(directory, "a", "not base64!"),
            Ok("not base64!".into())
        );
        assert_eq!(
            save(
                directory,
                "a",
                &format!("data:image/png;base64,{}", png(1024, 256))
            ),
            Ok("/api/app_icon/a".into())
        );
        let kept =
            image::load_from_memory(&read(directory, "a").expect("kept")).expect("a picture");
        assert_eq!((kept.width(), kept.height()), (512, 128));
        assert_eq!(
            save(directory, "b", "/api/app_icon/a"),
            Ok("/api/app_icon/b".into())
        );
        assert!(read(directory, "b").is_some());
        assert_eq!(
            save(directory, "c", "/api/app_icon/none"),
            Ok(String::new())
        );
        assert!(
            save(directory, "d", &png(4097, 1))
                .expect_err("refused")
                .contains("4096 pixels")
        );
        let text = base64::engine::general_purpose::STANDARD.encode(b"hello world");
        assert_eq!(
            save(directory, "d", &text),
            Err("An icon is a PNG, JPEG, WebP, GIF, BMP, or ICO picture.".into())
        );
        assert!(
            save(directory, "../x", &png(1, 1))
                .expect_err("refused")
                .contains("not an application id")
        );
        forget(directory, "b", Some("/api/app_icon/b"));
        assert!(read(directory, "b").is_some());
        forget(directory, "b", None);
        assert!(read(directory, "b").is_none());
    }
}
