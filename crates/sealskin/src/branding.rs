// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The brand the web app wears, as the Python server's `branding` keeps it: the record
//! `branding/branding.yml` (the `Branding` model, its `variants` brands of their own for some host
//! names or groups) beside the pictures an administrator uploads, `logo.<ext>` and
//! `wallpaper.<ext>`, a variant's as `logo.<id>.<ext>` and `wallpaper.<id>.<ext>`.
//!
//! [`Brand::choose`] picks the brand of a request, the first variant its host name or one of its
//! groups matches, and every other function takes the id it returns, empty for the brand itself.
//! Every page the server serves wears the brand in its head ([`Brand::page`]): the title, the
//! favicon, an `application-name` meta, a `sealskin-brand` meta holding the rest as JSON, and a
//! style block deriving the accent palette from the one color.

use std::path::{Path, PathBuf};

use indexmap::IndexMap;
use serde_json::{Map, Value, json};

use crate::form::{self, Fault, Field, Kind};
use crate::{logos, persistence};

/// Where the logo leads by default.
pub const PROJECT_URL: &str = "https://github.com/selkies-project/sealskin";
/// The record's file name in the brand's directory.
const YAML_NAME: &str = "branding.yml";
/// The companion apps' official stores, in their order.
const APP_STORE_URLS: [(&str, &str); 4] = [
    (
        "chrome",
        "https://chromewebstore.google.com/detail/sealskin-isolation/lclgfmnljgacfdpmmmjmfpdelndbbfhk",
    ),
    (
        "firefox",
        "https://addons.mozilla.org/en-US/firefox/addon/sealskin-isolation/",
    ),
    (
        "android",
        "https://play.google.com/store/apps/details?id=io.linuxserver.sealskin",
    ),
    ("ios", "https://apps.apple.com/us/app/sealskin/id6758210210"),
];
/// Bytes a picture of each kind may be at most.
const IMAGE_LIMITS: [(&str, usize); 2] = [("logo", 1_000_000), ("wallpaper", 8_000_000)];
/// The extensions and media types the pictures are kept under, by format.
const FORMATS: [(image::ImageFormat, &str, &str); 3] = [
    (image::ImageFormat::Png, "png", "image/png"),
    (image::ImageFormat::Jpeg, "jpg", "image/jpeg"),
    (image::ImageFormat::WebP, "webp", "image/webp"),
];
const NOT_A_PICTURE: &str = "The file is not a PNG, JPEG, or WebP picture.";

fn variant_id(text: &str) -> bool {
    (1..=32).contains(&text.len())
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

/// Why a brand's request or picture was refused: the status and what it says.
#[derive(Debug, PartialEq, Eq)]
pub struct Refused(pub u16, pub String);

fn refused(status: u16, why: &str) -> Refused {
    Refused(status, why.to_owned())
}

fn icon_shape(value: Value) -> Result<Value, Fault> {
    let text = value
        .as_str()
        .unwrap_or_default()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let classes =
        regex::Regex::new(r"^(fa[sbrl]? )?fa-[a-z0-9-]+$").is_ok_and(|re| re.is_match(&text));
    if !text.is_empty() && !classes && !text.starts_with("https://") {
        return Err(Fault::value(
            "An icon is a Font Awesome class or an https address.",
        ));
    }
    Ok(Value::String(text))
}

/// The distinct trimmed texts of a list that are not empty, in their order.
fn tidy(value: &Value, lower: bool) -> Vec<String> {
    let mut seen: Vec<String> = Vec::new();
    for item in value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        let mut text = item.trim().to_owned();
        if lower {
            text = text.to_lowercase();
        }
        if !text.is_empty() && !seen.contains(&text) {
            seen.push(text);
        }
    }
    seen
}

fn host_names(value: Value) -> Result<Value, Fault> {
    let hosts = tidy(&value, true);
    let shape = regex::Regex::new(r"^(\*\.)?[a-z0-9]([a-z0-9.-]{0,251}[a-z0-9])?$");
    if !hosts
        .iter()
        .all(|host| shape.as_ref().is_ok_and(|re| re.is_match(host)))
    {
        return Err(Fault::value(
            "A host name is written as portal.example.org or *.example.org, without a port.",
        ));
    }
    Ok(json!(hosts))
}

fn group_names(value: Value) -> Result<Value, Fault> {
    Ok(json!(tidy(&value, false)))
}

fn stripped(value: Value) -> Result<Value, Fault> {
    Ok(Value::String(
        value.as_str().unwrap_or_default().trim().to_owned(),
    ))
}

fn logo_link(value: Value) -> Result<Value, Fault> {
    let value = stripped(value)?;
    let text = value.as_str().unwrap_or_default();
    if !text.is_empty() && !regex::Regex::new(r"^https?://\S+$").is_ok_and(|re| re.is_match(text)) {
        return Err(Fault::value(
            "The logo's link is an http or https address, or empty.",
        ));
    }
    Ok(value)
}

/// One entry per client, in the stores' order, the official address standing in for an empty one.
fn every_app_once(value: Value) -> Result<Value, Fault> {
    let mut given: Map<String, Value> = Map::new();
    for app in value.as_array().into_iter().flatten() {
        if let Some(client) = app.get("client").and_then(Value::as_str) {
            given.insert(client.to_owned(), app.clone());
        }
    }
    Ok(Value::Array(
        APP_STORE_URLS
            .iter()
            .map(|(client, url)| match given.get(*client) {
                Some(app) => {
                    let own = app.get("url").and_then(Value::as_str).unwrap_or_default();
                    json!({
                        "client": client,
                        "url": if own.is_empty() { url } else { own },
                        "enabled": app.get("enabled").cloned().unwrap_or(Value::Bool(true)),
                    })
                }
                None => json!({ "client": client, "url": url, "enabled": true }),
            })
            .collect(),
    ))
}

fn every_variant_once(value: Value) -> Result<Value, Fault> {
    let ids: Vec<&str> = value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| item.get("id").and_then(Value::as_str))
        .collect();
    let mut distinct = ids.clone();
    distinct.sort_unstable();
    distinct.dedup();
    if distinct.len() != ids.len() {
        return Err(Fault::value("Every brand has its own id."));
    }
    Ok(value)
}

fn link_fields() -> Vec<Field> {
    vec![
        Field::required("name", Kind::Text).length(1, 60),
        Field::required("url", Kind::Text)
            .length(0, 2000)
            .matching(r"^https?://\S+$"),
        Field::with_default("icon", Kind::Text, json!(""))
            .length(0, 300)
            .checked(icon_shape),
        Field::with_default("open", Kind::Text, json!("tab")).matching("^(tab|isolated)$"),
    ]
}

fn app_fields() -> Vec<Field> {
    vec![
        Field::required("client", Kind::Text).matching("^(chrome|firefox|android|ios)$"),
        Field::with_default("url", Kind::Text, json!(""))
            .length(0, 2000)
            .matching(r"^(https?://\S+)?$"),
        Field::with_default("enabled", Kind::Bool, json!(true)),
    ]
}

/// The fields a brand and a variant share, after `name` and `logo_link`.
fn look_fields() -> [Field; 5] {
    [
        Field::with_default("accent", Kind::Text, json!("")).matching("^(#[0-9a-fA-F]{6})?$"),
        Field::with_default("wallpaper_fit", Kind::Text, json!("cover"))
            .matching("^(cover|contain|stretch|center)$"),
        Field::with_default("wallpaper_blur", Kind::Int, json!(0)).above(-1.0, 24.0),
        Field::with_default("wallpaper_dim", Kind::Int, json!(30)).above(-1.0, 90.0),
        Field::with_default("wallpaper_forced", Kind::Bool, json!(false)),
    ]
}

fn links_field() -> Field {
    Field::with_default("links", Kind::Models("BrandLink", link_fields), json!([])).length(0, 40)
}

fn variant_fields() -> Vec<Field> {
    let mut fields = vec![
        Field::required("id", Kind::Text).matching("^[A-Za-z0-9_-]{1,32}$"),
        Field::required("label", Kind::Text).length(1, 60),
        Field::with_default("hosts", Kind::Texts, json!([]))
            .length(0, 20)
            .checked(host_names),
        Field::with_default("groups", Kind::Texts, json!([]))
            .length(0, 50)
            .checked(group_names),
        Field::with_default("name", Kind::Text, json!("SealSkin")).length(1, 60),
        Field::with_default("logo_link", Kind::Text, json!(""))
            .length(0, 2000)
            .matching(r"^(https?://\S+)?$"),
    ];
    fields.extend(look_fields());
    fields.push(links_field());
    fields
}

fn default_apps() -> Value {
    every_app_once(json!([])).unwrap_or_default()
}

/// The `Branding` model's fields, in its order.
fn branding_fields() -> Vec<Field> {
    let [accent, fit, blur, dim, forced] = look_fields();
    vec![
        Field::with_default("name", Kind::Text, json!("SealSkin"))
            .length(1, 60)
            .checked(stripped),
        Field::with_default("logo_link", Kind::Text, json!(PROJECT_URL))
            .length(0, 2000)
            .checked(logo_link),
        accent,
        Field::with_default("apps", Kind::Models("BrandApp", app_fields), default_apps())
            .length(0, 4)
            .checked(every_app_once),
        fit,
        blur,
        dim,
        forced,
        links_field(),
        Field::with_default(
            "variants",
            Kind::Models("BrandVariant", variant_fields),
            json!([]),
        )
        .length(0, 20)
        .checked(every_variant_once),
    ]
}

/// A record as the `Branding` model takes it.
///
/// # Errors
///
/// What the model refuses, in pydantic's account.
pub fn validate(body: &Map<String, Value>) -> Result<Map<String, Value>, String> {
    form::validate("Branding", &branding_fields(), body)
}

fn defaults() -> Map<String, Value> {
    validate(&Map::new()).unwrap_or_default()
}

/// An uploaded picture, as the pages address it.
#[derive(Clone, Debug)]
struct Picture {
    data: Vec<u8>,
    media_type: &'static str,
    name: String,
    version: String,
    width: u32,
    height: u32,
}

/// The extension, media type, width, and height of a PNG, JPEG, or WebP picture, a PNG checked
/// through as Pillow's `verify` checks it ([`crate::pillow::png_verifies`]) and a JPEG's
/// markers walked as Pillow's `open` walks them ([`crate::pillow::jpeg::open`]).
fn inspect(data: &[u8]) -> Result<(&'static str, &'static str, u32, u32), Refused> {
    let not_one = || refused(400, NOT_A_PICTURE);
    let format = image::guess_format(data).map_err(|_| not_one())?;
    let (_, extension, media_type) = FORMATS
        .iter()
        .find(|(known, _, _)| *known == format)
        .ok_or_else(not_one)?;
    if format == image::ImageFormat::Png && !crate::pillow::png_verifies(data) {
        return Err(not_one());
    }
    let (width, height) = if format == image::ImageFormat::Jpeg {
        let header = crate::pillow::jpeg::open(data).ok_or_else(not_one)?;
        (header.width, header.height)
    } else {
        image::ImageReader::with_format(std::io::Cursor::new(data), format)
            .into_dimensions()
            .map_err(|_| not_one())?
    };
    // Where `Image.open` refuses a decompression bomb, Python's own answer is a 500.
    if crate::pillow::bomb(width, height) {
        return Err(not_one());
    }
    Ok((extension, media_type, width, height))
}

/// A picture as the pages and the record's views describe it.
fn described(kind: &str, picture: &Picture, variant: Option<&str>) -> Value {
    let mut url = format!("/api/branding/{kind}?v={}", picture.version);
    if let Some(variant) = variant {
        url.push_str(&format!("&b={variant}"));
    }
    json!({ "url": url, "width": picture.width, "height": picture.height, "type": picture.media_type })
}

/// The brand: its record and its pictures.
#[derive(Debug)]
pub struct Brand {
    directory: PathBuf,
    record: Map<String, Value>,
    images: IndexMap<String, Picture>,
}

fn text<'a>(record: &'a Map<String, Value>, name: &str) -> &'a str {
    record.get(name).and_then(Value::as_str).unwrap_or_default()
}

impl Brand {
    /// The brand kept in `directory`, the defaults standing in for what is missing or invalid.
    #[must_use]
    pub fn load(directory: &Path) -> Self {
        let mut brand = Self {
            directory: directory.to_path_buf(),
            record: defaults(),
            images: IndexMap::new(),
        };
        brand.reload();
        brand
    }

    fn yaml_path(&self) -> PathBuf {
        self.directory.join(YAML_NAME)
    }

    fn reload(&mut self) {
        let path = self.yaml_path();
        self.record = match persistence::read_yaml(&path) {
            Ok(Value::Object(record)) => validate(&record).unwrap_or_else(|why| {
                log::warn!("Ignoring {}: {why}", path.display());
                persistence::note_unread(&path);
                defaults()
            }),
            Ok(_) => defaults(),
            Err(error) => {
                log::warn!("Could not read {}: {error}", path.display());
                defaults()
            }
        };
        for link in self.all_links() {
            let icon = text(&link, "icon");
            if icon.starts_with("https://") {
                let _ = logos::local(icon, true);
            }
        }
        self.load_images();
    }

    /// The links the home page shows beside the applications, of the brand itself.
    #[must_use]
    pub fn links(&self) -> Vec<Map<String, Value>> {
        self.record
            .get("links")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|link| link.as_object().cloned())
            .collect()
    }

    fn all_links(&self) -> Vec<Map<String, Value>> {
        let links = |record: &Map<String, Value>| -> Vec<Map<String, Value>> {
            record
                .get("links")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|link| link.as_object().cloned())
                .collect()
        };
        let mut found = links(&self.record);
        for variant in self.variants() {
            found.extend(links(&variant));
        }
        found
    }

    fn variants(&self) -> Vec<Map<String, Value>> {
        self.record
            .get("variants")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|variant| variant.as_object().cloned())
            .collect()
    }

    fn load_images(&mut self) {
        self.images.clear();
        for name in persistence::list_names(&self.directory) {
            let Some((stem, extension)) = name.rsplit_once('.') else {
                continue;
            };
            let (kind, variant) = stem.split_once('.').unwrap_or((stem, ""));
            if !IMAGE_LIMITS.iter().any(|(known, _)| *known == kind)
                || !FORMATS.iter().any(|(_, known, _)| *known == extension)
                || self.images.contains_key(stem)
                || (!variant.is_empty() && !variant_id(variant))
            {
                continue;
            }
            let data = match persistence::read_bytes(&self.directory.join(&name)) {
                Ok(Some(data)) if !data.is_empty() => data,
                Ok(_) => continue,
                Err(error) => {
                    log::warn!("Could not read the brand's pictures: {error}");
                    return;
                }
            };
            let Ok((_, media_type, width, height)) = inspect(&data) else {
                log::warn!("The brand's {kind} at {name} is not a picture; ignoring it.");
                continue;
            };
            let version: String = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, &data)
                .as_ref()
                .iter()
                .take(6)
                .map(|byte| format!("{byte:02x}"))
                .collect();
            self.images.insert(
                stem.to_owned(),
                Picture {
                    data,
                    media_type,
                    name: name.clone(),
                    version,
                    width,
                    height,
                },
            );
        }
    }

    /// The variant of an id; none for the brand itself or an id no variant has.
    fn variant(&self, brand: &str) -> Option<Map<String, Value>> {
        if brand.is_empty() {
            return None;
        }
        self.variants()
            .into_iter()
            .find(|variant| text(variant, "id") == brand)
    }

    /// The id of the brand a request wears: the first variant its host name or one of its groups
    /// matches, `""` for the brand itself.
    #[must_use]
    pub fn choose(&self, host: &str, groups: &[String]) -> String {
        let lowered = host.trim().to_lowercase();
        let name = lowered.rsplit('@').next().unwrap_or_default();
        let name = match (name.strip_prefix('['), name.find(']')) {
            (Some(_), Some(end)) => &name[1..end],
            _ => name.split(':').next().unwrap_or_default(),
        };
        for variant in self.variants() {
            let listed = |field: &str| -> Vec<String> {
                variant
                    .get(field)
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|item| item.as_str().map(str::to_owned))
                    .collect()
            };
            let hosts = listed("hosts");
            if hosts.iter().any(|wanted| {
                name == wanted
                    || wanted
                        .strip_prefix('*')
                        .is_some_and(|tail| wanted.starts_with("*.") && name.ends_with(tail))
            }) {
                return text(&variant, "id").to_owned();
            }
            if listed("groups").iter().any(|group| groups.contains(group)) {
                return text(&variant, "id").to_owned();
            }
        }
        String::new()
    }

    /// Whether any variant is worn by the members of a group.
    #[must_use]
    pub fn any_group_variant(&self) -> bool {
        self.variants().iter().any(|variant| {
            variant
                .get("groups")
                .and_then(Value::as_array)
                .is_some_and(|groups| !groups.is_empty())
        })
    }

    /// The fields a brand is worn with: a variant's own, with the companion apps of the brand
    /// itself.
    fn record_of(&self, brand: &str) -> Map<String, Value> {
        let Some(variant) = self.variant(brand) else {
            return self.record.clone();
        };
        let mut body: Map<String, Value> = variant
            .into_iter()
            .filter(|(name, _)| !matches!(name.as_str(), "id" | "label" | "hosts" | "groups"))
            .collect();
        body.insert(
            "apps".into(),
            self.record.get("apps").cloned().unwrap_or_default(),
        );
        validate(&body).unwrap_or_else(|_| self.record.clone())
    }

    fn picture(&self, kind: &str, brand: &str) -> Option<(&Picture, bool)> {
        let own = (!brand.is_empty())
            .then(|| self.images.get(&format!("{kind}.{brand}")))
            .flatten();
        own.map(|picture| (picture, true))
            .or_else(|| self.images.get(kind).map(|picture| (picture, false)))
    }

    /// A brand's picture as the pages address it: a variant's own, else the brand's.
    #[must_use]
    pub fn image(&self, kind: &str, brand: &str) -> Value {
        self.picture(kind, brand)
            .map_or(Value::Null, |(picture, own)| {
                described(kind, picture, own.then_some(brand))
            })
    }

    /// A brand's picture to serve, its bytes and media type: a variant's own where `brand` names
    /// one with a picture, else the brand's.
    #[must_use]
    pub fn image_bytes(&self, kind: &str, brand: &str) -> Option<(Vec<u8>, &'static str)> {
        let brand = if variant_id(brand) { brand } else { "" };
        self.picture(kind, brand)
            .map(|(picture, _)| (picture.data.clone(), picture.media_type))
    }

    /// A brand with its pictures, as `GET /api/branding` answers it.
    #[must_use]
    pub fn view(&self, brand: &str) -> Value {
        let record = self.record_of(brand);
        let variant = self.variant(brand);
        let mut view = Map::new();
        for (name, value) in &record {
            match name.as_str() {
                "variants" => {
                    view.insert(name.clone(), json!([]));
                }
                "links" => {
                    let links: Vec<Value> = value
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|link| {
                            let mut link = link.as_object().cloned().unwrap_or_default();
                            let icon = text(&link, "icon").to_owned();
                            let image = if icon.starts_with("https://") {
                                logos::local(&icon, true)
                            } else {
                                String::new()
                            };
                            link.insert("image".into(), json!(image));
                            Value::Object(link)
                        })
                        .collect();
                    view.insert(name.clone(), json!(links));
                }
                _ => {
                    view.insert(name.clone(), value.clone());
                }
            }
        }
        let own = |field: &str, fallback: Value| {
            variant
                .as_ref()
                .and_then(|variant| variant.get(field).cloned())
                .unwrap_or(fallback)
        };
        view.insert("id".into(), own("id", json!("")));
        view.insert("label".into(), own("label", json!("")));
        view.insert("hosts".into(), own("hosts", json!([])));
        view.insert("groups".into(), own("groups", json!([])));
        view.insert("logo".into(), self.image("logo", brand));
        view.insert("wallpaper".into(), self.image("wallpaper", brand));
        view.insert(
            "is_default".into(),
            json!(self.record == defaults() && self.images.is_empty()),
        );
        Value::Object(view)
    }

    /// The brand itself and then every variant, each with its pictures.
    #[must_use]
    pub fn views(&self) -> Value {
        let mut views = vec![self.view("")];
        views.extend(
            self.variants()
                .iter()
                .map(|variant| self.view(text(variant, "id"))),
        );
        Value::Array(views)
    }

    /// The name a brand is worn under.
    #[must_use]
    pub fn name(&self, brand: &str) -> String {
        text(&self.record_of(brand), "name").to_owned()
    }

    /// Write the record and take it up, letting go of the pictures of variants it no longer has.
    ///
    /// # Errors
    ///
    /// The record cannot be written.
    pub fn save(&mut self, record: Map<String, Value>) -> std::io::Result<()> {
        persistence::write_yaml(&self.yaml_path(), &Value::Object(record))?;
        self.reload();
        let known: Vec<String> = self
            .variants()
            .iter()
            .map(|variant| text(variant, "id").to_owned())
            .collect();
        let orphans: Vec<String> = self
            .images
            .iter()
            .filter(|(stem, _)| {
                stem.split_once('.').is_some_and(|(_, owner)| {
                    !owner.is_empty() && !known.iter().any(|id| id == owner)
                })
            })
            .map(|(stem, _)| stem.clone())
            .collect();
        for stem in orphans {
            if let Some(picture) = self.images.shift_remove(&stem) {
                persistence::remove(&self.directory.join(&picture.name))?;
            }
        }
        Ok(())
    }

    /// Remove the record and the pictures, leaving the defaults.
    ///
    /// # Errors
    ///
    /// A file cannot be removed.
    pub fn reset(&mut self) -> std::io::Result<()> {
        for name in persistence::list_names(&self.directory) {
            persistence::remove(&self.directory.join(name))?;
        }
        self.reload();
        Ok(())
    }

    /// The file stem of a brand's picture.
    fn stem(&self, kind: &str, brand: &str) -> Result<String, Refused> {
        let Some((kind, _)) = IMAGE_LIMITS.iter().find(|(known, _)| *known == kind) else {
            return Err(refused(400, "The picture is a logo or a wallpaper."));
        };
        if brand.is_empty() {
            return Ok((*kind).to_owned());
        }
        let variant = self
            .variant(brand)
            .ok_or_else(|| refused(404, "No such brand."))?;
        Ok(format!("{kind}.{}", text(&variant, "id")))
    }

    fn remove_stem(&self, stem: &str) -> std::io::Result<()> {
        for (_, extension, _) in FORMATS {
            persistence::remove(&self.directory.join(format!("{stem}.{extension}")))?;
        }
        Ok(())
    }

    /// Keep an uploaded picture, base64 encoded, as a brand's logo or wallpaper.
    ///
    /// # Errors
    ///
    /// 400 for an unknown kind, bad encoding, a file that is no picture, or one too large; 404 for
    /// an unknown variant; 500 where it cannot be written.
    pub fn save_image(&mut self, kind: &str, encoded: &str, brand: &str) -> Result<(), Refused> {
        use base64::Engine as _;
        let stem = self.stem(kind, brand)?;
        let payload = encoded.split_once(',').map_or(encoded, |(_, rest)| rest);
        let data = crate::api::STRICT
            .decode(payload)
            .map_err(|_| refused(400, "The picture is not base64 encoded."))?;
        let limit = IMAGE_LIMITS
            .iter()
            .find(|(known, _)| *known == kind)
            .map_or(0, |(_, limit)| *limit);
        if data.is_empty() || data.len() > limit {
            return Err(Refused(
                400,
                format!("A {kind} is at most {} MB.", limit / 1_000_000),
            ));
        }
        let (extension, _, _, _) = inspect(&data)?;
        let failed = |error: std::io::Error| Refused(500, error.to_string());
        self.remove_stem(&stem).map_err(failed)?;
        persistence::write_bytes(&self.directory.join(format!("{stem}.{extension}")), &data)
            .map_err(failed)?;
        self.reload();
        Ok(())
    }

    /// Delete a brand's logo or wallpaper, whatever its format.
    ///
    /// # Errors
    ///
    /// 400 for an unknown kind; 404 for an unknown variant; 500 where it cannot be removed.
    pub fn remove_image(&mut self, kind: &str, brand: &str) -> Result<(), Refused> {
        let stem = self.stem(kind, brand)?;
        self.remove_stem(&stem)
            .map_err(|error| Refused(500, error.to_string()))?;
        self.reload();
        Ok(())
    }

    /// What every page reads from its `sealskin-brand` meta.
    fn client_brand(&self, brand: &str) -> Value {
        let record = self.record_of(brand);
        let logo = self
            .image("logo", brand)
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let apps: Vec<Value> = record
            .get("apps")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|app| app.get("enabled").and_then(Value::as_bool) == Some(true))
            .map(|app| json!({ "client": app["client"], "url": app["url"] }))
            .collect();
        json!({
            "name": text(&record, "name"),
            "logo": logo,
            "logoLink": text(&record, "logo_link"),
            "projectLink": text(&record, "logo_link") == PROJECT_URL,
            "accent": text(&record, "accent").to_lowercase(),
            "apps": apps,
        })
    }

    /// A served page wearing a brand: the title and wordmarks say its name, the favicon and the
    /// default pictures become its logo where one was uploaded, and the head gains its metas and
    /// accent style.
    #[must_use]
    pub fn page(&self, page: &str, brand: &str) -> String {
        let record = self.record_of(brand);
        let shown = self.client_brand(brand);
        let name = text(&record, "name");
        let mut head = format!(
            "<meta name=\"application-name\" content=\"{}\"><meta name=\"sealskin-brand\" content='{}'>",
            html_escape(name),
            html_escape(&ascii_json(&shown))
        );
        let accent = text(&record, "accent");
        if !accent.is_empty() {
            head.push_str(&format!("<style>{}</style>", accent_css(accent)));
        }
        let mut page = page.to_owned();
        if name != "SealSkin" {
            if let Ok(title) = regex::Regex::new("<title>([^<]*)</title>") {
                page = title
                    .replacen(&page, 1, |found: &regex::Captures<'_>| {
                        format!(
                            "<title>{}</title>",
                            html_escape(&found[1].replace("SealSkin", name))
                        )
                    })
                    .into_owned();
            }
            if let Ok(wordmark) = regex::Regex::new(r"(<(?:span|h1)\b[^>]*>)SealSkin(</)") {
                page = wordmark
                    .replace_all(&page, |found: &regex::Captures<'_>| {
                        format!("{}{}{}", &found[1], html_escape(name), &found[2])
                    })
                    .into_owned();
            }
            page = page.replace(
                "alt=\"SealSkin\"",
                &format!("alt=\"{}\"", html_escape(name)),
            );
        }
        let logo = shown["logo"].as_str().unwrap_or_default();
        if !logo.is_empty() {
            let logo = html_escape(logo);
            if let Ok(icon) = regex::Regex::new(r#"<link rel="icon" href="[^"]*">"#) {
                page = icon
                    .replacen(
                        &page,
                        1,
                        regex::NoExpand(&format!("<link rel=\"icon\" href=\"{logo}\">")),
                    )
                    .into_owned();
            }
            if let Ok(default_icon) = regex::Regex::new(r#"(src=")(?:/ui/)?icons/icon128\.png(")"#)
            {
                page = default_icon
                    .replace_all(&page, |found: &regex::Captures<'_>| {
                        format!("{}{logo}{}", &found[1], &found[2])
                    })
                    .into_owned();
            }
        }
        match page.find("</head>") {
            Some(at) => format!("{}{head}{}", &page[..at], &page[at..]),
            None => format!("{head}{page}"),
        }
    }
}

/// Python's `html.escape(text, quote=True)`.
#[must_use]
pub fn html_escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#x27;"),
            _ => escaped.push(ch),
        }
    }
    escaped
}

/// Python's `json.dumps(value, separators=(",", ":"))`: compact, anything but printable ASCII
/// escaped.
#[must_use]
pub fn ascii_json(value: &Value) -> String {
    let compact = serde_json::to_string(value).unwrap_or_default();
    let mut escaped = String::with_capacity(compact.len());
    for ch in compact.chars() {
        if (' '..='~').contains(&ch) || matches!(ch, '\n' | '\t' | '\r') {
            escaped.push(ch);
        } else {
            let mut units = [0u16; 2];
            for unit in ch.encode_utf16(&mut units) {
                escaped.push_str(&format!("\\u{unit:04x}"));
            }
        }
    }
    escaped
}

fn rgb(color: &str) -> [f64; 3] {
    let channel = |at: usize| {
        f64::from(u8::from_str_radix(color.get(at..at + 2).unwrap_or("00"), 16).unwrap_or(0))
    };
    [channel(1), channel(3), channel(5)]
}

fn hex(channels: [f64; 3]) -> String {
    let mut text = String::from("#");
    for channel in channels {
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "clamped to 0..=255"
        )]
        let byte = channel.round_ties_even().clamp(0.0, 255.0) as u8;
        text.push_str(&format!("{byte:02x}"));
    }
    text
}

fn mix(color: &str, other: &str, amount: f64) -> String {
    let (a, b) = (rgb(color), rgb(other));
    hex([0, 1, 2].map(|index| a[index] + (b[index] - a[index]) * amount))
}

fn luminance(color: &str) -> f64 {
    let [r, g, b] = rgb(color).map(|channel| {
        let c = channel / 255.0;
        if c <= 0.039_28 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    });
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

/// The stylesheets' accent palette derived from one color, as a rule on `:root`.
#[must_use]
pub fn accent_css(accent: &str) -> String {
    let color = accent.to_lowercase();
    let [r, g, b] = rgb(&color);
    let light = luminance(&color) > 0.45;
    let pairs = [
        ("--accent-primary", color.clone()),
        ("--accent-primary-hover", mix(&color, "#ffffff", 0.1)),
        ("--accent-text", mix(&color, "#ffffff", 0.35)),
        ("--accent-text-strong", mix(&color, "#ffffff", 0.5)),
        (
            "--accent-contrast",
            if light { "#0d1117" } else { "#ffffff" }.to_owned(),
        ),
        ("--accent-soft", format!("rgba({r}, {g}, {b}, 0.14)")),
        ("--accent-border", format!("rgba({r}, {g}, {b}, 0.5)")),
        ("--accent-glow", format!("rgba({r}, {g}, {b}, 0.35)")),
        (
            "--accent-gradient",
            format!(
                "linear-gradient(135deg, {color} 0%, {} 100%)",
                mix(&color, "#000000", 0.18)
            ),
        ),
        ("--brand-from", mix(&color, "#ffffff", 0.25)),
        ("--brand-to", color.clone()),
    ];
    let rules: Vec<String> = pairs
        .iter()
        .map(|(name, value)| format!("{name}:{value}"))
        .collect();
    format!(":root{{{}}}", rules.join(";"))
}

#[cfg(test)]
mod tests;
