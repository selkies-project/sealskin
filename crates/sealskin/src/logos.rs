// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The pictures of applications and links, served by this node so that no page loads one from
//! elsewhere, as the Python server's `logos` serves them.
//!
//! A web address a store, a PRoot Apps remote, or an administrator gives for a picture never
//! reaches a client: wherever the server hands one out, [`local`] turns it into
//! `/api/logos/<name>`, `<name>` being the hash of the address, and remembers the address under
//! that name, marking the ones an administrator wrote as trusted.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, PoisonError};

/// Where a client finds a picture, followed by its name.
pub const ROUTE: &str = "/api/logos/";

/// The addresses handed out since the server started, by name, and the names an administrator
/// gave.
#[derive(Default)]
struct Known {
    addresses: HashMap<String, String>,
    trusted: HashSet<String>,
}

static KNOWN: LazyLock<Mutex<Known>> = LazyLock::new(Mutex::default);

/// The name a picture at `address` is served under: the first 32 hex digits of its hash.
#[must_use]
pub fn name_of(address: &str) -> String {
    aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, address.as_bytes())
        .as_ref()
        .iter()
        .take(16)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The address a client loads a picture from: a web address under its name, remembered;
/// anything else as it is. `trusted` marks one an administrator wrote.
#[must_use]
pub fn local(address: &str, trusted: bool) -> String {
    if !address.starts_with("http://") && !address.starts_with("https://") {
        return address.to_owned();
    }
    let name = name_of(address);
    let mut known = KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
    known.addresses.insert(name.clone(), address.to_owned());
    if trusted {
        known.trusted.insert(name.clone());
    }
    format!("{ROUTE}{name}")
}

/// The address behind a name handed out, and whether an administrator gave it.
#[must_use]
pub fn address_of(name: &str) -> Option<(String, bool)> {
    let known = KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
    known
        .addresses
        .get(name)
        .map(|address| (address.clone(), known.trusted.contains(name)))
}

/// Bytes a picture may be at most.
const MAX_BYTES: usize = 2_000_000;
/// The picture formats taken, by media type, with the extension each is kept under.
const TYPES: [(&str, &str); 8] = [
    ("image/png", "png"),
    ("image/jpeg", "jpg"),
    ("image/webp", "webp"),
    ("image/gif", "gif"),
    ("image/svg+xml", "svg"),
    ("image/avif", "avif"),
    ("image/x-icon", "ico"),
    ("image/vnd.microsoft.icon", "ico"),
];
/// What every picture is served with: kept a day, and no script of an SVG run on the web app's
/// origin.
pub const HEADERS: [(&str, &str); 3] = [
    ("cache-control", "public, max-age=86400"),
    (
        "content-security-policy",
        "default-src 'none'; style-src 'unsafe-inline'",
    ),
    ("x-content-type-options", "nosniff"),
];
/// Pixels of an uploaded picture's longer edge at most.
const UPLOAD_EDGE: u32 = 4096;

/// The fetches of one name wait for each other.
static LOCKS: LazyLock<Mutex<HashMap<String, std::sync::Arc<tokio::sync::Mutex<()>>>>> =
    LazyLock::new(Mutex::default);

/// The file and media type of a cached picture.
fn find(directory: &Path, name: &str) -> Option<(PathBuf, &'static str)> {
    // In the order of the media types, the first of an extension's.
    let mut seen: Vec<&str> = Vec::new();
    for (media, extension) in TYPES {
        if seen.contains(&extension) {
            continue;
        }
        seen.push(extension);
        let path = directory.join(format!("{name}.{extension}"));
        if path.exists() {
            let media = TYPES
                .iter()
                .rev()
                .find(|(_, known)| *known == extension)
                .map_or(media, |(media, _)| *media);
            return Some((path, media));
        }
    }
    None
}

/// The bytes and media type of a picture, fetched into `directory` when it is not there yet;
/// none for a name never handed out or a picture that could not be had.
pub async fn fetch(directory: &Path, netrc: &str, name: &str) -> Option<(Vec<u8>, String)> {
    let (address, trusted) = address_of(name)?;
    let lock = LOCKS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .entry(name.to_owned())
        .or_default()
        .clone();
    let _held = lock.lock().await;
    if let Some((path, media)) = find(directory, name) {
        return std::fs::read(path)
            .ok()
            .map(|data| (data, media.to_owned()));
    }
    let answer = if trusted {
        match crate::fetch::get(
            &address,
            true,
            std::time::Duration::from_secs(15),
            netrc,
            &[],
            Some(MAX_BYTES),
        )
        .await
        {
            Ok(answer) => answer,
            Err(error) => {
                log::warn!("Logo {address} not fetched: {error}");
                return None;
            }
        }
    } else {
        match crate::fetch::public(&address, MAX_BYTES, std::time::Duration::from_secs(15)).await {
            Ok(answer) => answer,
            Err(refused) => {
                log::warn!("Logo {address} not fetched: {}", refused.0);
                return None;
            }
        }
    };
    if answer.status != 200 {
        log::warn!("Logo {address} answered {}", answer.status);
        return None;
    }
    let media = answer.media_type();
    let Some((_, extension)) = TYPES.iter().find(|(known, _)| *known == media) else {
        log::warn!(
            "Logo {address} is {}, not a picture",
            if media.is_empty() { "untyped" } else { &media }
        );
        return None;
    };
    let path = directory.join(format!("{name}.{extension}"));
    let part = directory.join(format!("{name}.{extension}.part"));
    let kept = std::fs::create_dir_all(directory)
        .and_then(|()| std::fs::write(&part, &answer.body))
        .and_then(|()| std::fs::rename(&part, &path));
    if let Err(error) = kept {
        log::warn!("Logo {address} not kept: {error}");
    }
    Some((answer.body, media))
}

/// Fetch every known picture that is not cached yet, and drop the files of addresses no longer
/// handed out.
pub async fn prefetch(directory: &Path, netrc: &str) {
    let names: Vec<String> = KNOWN
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .addresses
        .keys()
        .cloned()
        .collect();
    let missing: Vec<String> = names
        .iter()
        .filter(|name| find(directory, name).is_none())
        .cloned()
        .collect();
    if !missing.is_empty() {
        let gate = std::sync::Arc::new(tokio::sync::Semaphore::new(6));
        let mut fetches = tokio::task::JoinSet::new();
        for name in missing.clone() {
            let (gate, directory, netrc) =
                (gate.clone(), directory.to_path_buf(), netrc.to_owned());
            fetches.spawn(async move {
                let _permit = gate.acquire().await;
                fetch(&directory, &netrc, &name).await.is_some()
            });
        }
        let had = fetches
            .join_all()
            .await
            .into_iter()
            .filter(|had| *had)
            .count();
        log::info!("Fetched {had} of {} logos.", missing.len());
    }
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        let file = entry.file_name().to_string_lossy().into_owned();
        let stem = file.split('.').next().unwrap_or_default();
        if !names.iter().any(|name| name == stem) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// A picture uploaded for an application or a brand, as a PNG whose longer edge is at most
/// `edge` pixels.
///
/// # Errors
///
/// Anything but a PNG, JPEG, WebP, GIF, BMP, or ICO picture at most [`UPLOAD_EDGE`] pixels wide.
pub fn to_png(data: &[u8], edge: u32) -> Result<Vec<u8>, String> {
    const UNKNOWN: &str = "An icon is a PNG, JPEG, WebP, GIF, BMP, or ICO picture.";
    use image::ImageFormat;
    let format = image::guess_format(data).map_err(|_| UNKNOWN.to_owned())?;
    if !matches!(
        format,
        ImageFormat::Png
            | ImageFormat::Jpeg
            | ImageFormat::WebP
            | ImageFormat::Gif
            | ImageFormat::Bmp
            | ImageFormat::Ico
    ) {
        return Err(UNKNOWN.into());
    }
    let reader = || image::ImageReader::with_format(std::io::Cursor::new(data), format);
    let (width, height) = reader().into_dimensions().map_err(|_| UNKNOWN.to_owned())?;
    if width.max(height) > UPLOAD_EDGE {
        return Err(
            "An icon is a PNG, JPEG, WebP, GIF, BMP, or ICO picture, at most 4096 pixels wide."
                .into(),
        );
    }
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(UPLOAD_EDGE);
    limits.max_image_height = Some(UPLOAD_EDGE);
    let mut reader = reader();
    reader.limits(limits);
    let picture = reader.decode().map_err(|_| UNKNOWN.to_owned())?;
    let picture = image::DynamicImage::ImageRgba8(picture.to_rgba8());
    let picture = if width.max(height) > edge {
        picture.thumbnail(edge, edge)
    } else {
        picture
    };
    let mut out = std::io::Cursor::new(Vec::new());
    picture
        .write_to(&mut out, ImageFormat::Png)
        .map_err(|_| UNKNOWN.to_owned())?;
    Ok(out.into_inner())
}

/// Answer a client's request for a picture by name: 404 for one never handed out, 304 for one
/// the browser holds.
pub async fn serve(
    directory: &Path,
    netrc: &str,
    name: &str,
    if_none_match: Option<&str>,
) -> axum::response::Response {
    use axum::http::{HeaderValue, StatusCode, header};
    use axum::response::IntoResponse as _;
    let named = name.len() == 32
        && name
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
    if !named {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Some((data, media)) = fetch(directory, netrc, name).await else {
        return (
            StatusCode::NOT_FOUND,
            [(header::CACHE_CONTROL, HeaderValue::from_static("no-store"))],
        )
            .into_response();
    };
    let digest = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, &data);
    let tag: String = digest
        .as_ref()
        .iter()
        .take(8)
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let etag = format!("\"{tag}\"");
    let mut response = if if_none_match == Some(etag.as_str()) {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        let mut response = (StatusCode::OK, data).into_response();
        if let Ok(value) = HeaderValue::from_str(&media) {
            response.headers_mut().insert(header::CONTENT_TYPE, value);
        }
        response
    };
    for (name, value) in HEADERS {
        response
            .headers_mut()
            .insert(name, HeaderValue::from_static(value));
    }
    if let Ok(value) = HeaderValue::from_str(&etag) {
        response.headers_mut().insert(header::ETAG, value);
    }
    response
}
