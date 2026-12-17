// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Dashboard widgets: what each type is configured with, and the data the server reads for it,
//! as the Python server's `widgets` reads it.
//!
//! A widget is a tile of the home page that shows something live. Its type decides what it
//! reads: `clock` and `notes` nothing, `weather` a forecast from the Open-Meteo API at
//! `weather_url`, `feed` RSS, Atom, or JSON Feed documents and `calendar` iCalendar files
//! ([`documents`]), `api` a JSON API with values picked by `mappings` (Homepage's `customapi`
//! form), `stocks` the chart API at `stocks_url`, `monitor` whether addresses answer, `text` an
//! administrator's notice between its times, and `frame` and `embed` pages the browser shows in
//! a sandboxed frame.
//!
//! An administrator's widget may read any address the node can reach and write
//! `{{secret.NAME}}` where a credential belongs, filled from `SEALSKIN_WIDGET_SECRET_<NAME>` or
//! the file `<NAME>` under `widget_secrets_path`; a user's own addresses are fetched from the
//! public internet alone ([`fetch::typed`]). Answers are kept per configuration for the widget's
//! `refresh` seconds, a failure for at most [`ERROR_SECONDS`].

pub mod documents;

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use regex::Regex;
use serde_json::{Map, Value, json};

use crate::check::{self, Checked, Fault};
use crate::config_store::python_str;
use crate::fetch::{self, Typed};

/// Every widget type.
pub const TYPES: [&str; 11] = [
    "clock", "notes", "weather", "stocks", "feed", "calendar", "api", "monitor", "text", "frame",
    "embed",
];
/// The types a user may configure on their own page.
pub const USER_TYPES: [&str; 6] = ["clock", "notes", "weather", "stocks", "feed", "calendar"];
/// The user types that fetch an address the user gave, which `dashboard_feeds` allows.
pub const USER_FETCH_TYPES: [&str; 2] = ["feed", "calendar"];
const MIN_REFRESH: i64 = 15;
/// Seconds a failure is kept before the address is tried again.
pub const ERROR_SECONDS: f64 = 30.0;
const CACHE_ENTRIES: usize = 512;
const SECRET_ENV: &str = "SEALSKIN_WIDGET_SECRET_";
const FORMATS: &str = "^(text|number|float|percent|bytes|bitrate|size|date|relativeDate|duration)$";
const NOT_WEB: &str = "An address is http or https.";

// Python's `\s` takes the separators U+001C to U+001F for blanks too.
static SECRET: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\{\{[\s\x1c-\x1f]*secret\.([A-Za-z0-9_]{1,64})[\s\x1c-\x1f]*\}\}")
        .expect("a pattern")
});
static WEB: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^https?://[^\s\x1c-\x1f]+$").expect("a pattern"));
static WEBCAL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^webcals?://").expect("a pattern"));
static SYMBOL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Z0-9.^=-]{1,15}$").expect("a pattern"));

/// Seconds an answer is kept, by type, unless the widget says otherwise.
fn refresh_of(kind: &str) -> i64 {
    match kind {
        "weather" | "feed" | "calendar" => 900,
        "stocks" => 300,
        "api" | "monitor" | "frame" | "reach" | "text" => 60,
        _ => 3600,
    }
}

/// Python's `" ".join(str(value or "").split())[:limit]`: a stranger's text on one line.
#[must_use]
pub fn one_line(value: Option<&Value>, limit: usize) -> String {
    let text = value
        .filter(|value| crate::users::truthy(Some(value)))
        .map(python_str)
        .unwrap_or_default();
    crate::config_store::split(&text)
        .join(" ")
        .chars()
        .take(limit)
        .collect()
}

/// A link from a stranger's document when it is a web address, else nothing.
#[must_use]
pub fn web_link(value: Option<&Value>) -> String {
    let text = value
        .filter(|value| crate::users::truthy(Some(value)))
        .map(python_str)
        .unwrap_or_default();
    let text = crate::config_store::strip(&text);
    if WEB.is_match(text) && text.chars().count() <= 2000 {
        text.to_owned()
    } else {
        String::new()
    }
}

// --- Configurations ------------------------------------------------------------

/// An `http` or `https` address trimmed; a calendar's `webcal` address is its `https` one.
fn web(value: &str) -> Result<String, String> {
    let value = WEBCAL
        .replace(crate::config_store::strip(value), "https://")
        .into_owned();
    if !WEB.is_match(&value) || value.chars().count() > 2000 {
        return Err(NOT_WEB.into());
    }
    Ok(value)
}

fn valued(result: Result<String, String>, place: &str) -> Checked<String> {
    result.map_err(|why| Fault::value(&why).under(place))
}

fn clock(body: &Map<String, Value>) -> Checked<Map<String, Value>> {
    let timezone = check::text(body, "timezone", Some(""), 0, 64, None)?;
    if !timezone.is_empty() && !documents::known_zone(&timezone) {
        return Err(Fault::value("Unknown time zone.").under("timezone"));
    }
    let label = check::text(body, "label", Some(""), 0, 60, None)?;
    let seconds = check::switch(body, "seconds", false)?;
    Ok(object(
        json!({ "timezone": timezone, "label": label, "seconds": seconds }),
    ))
}

fn weather(body: &Map<String, Value>) -> Checked<Map<String, Value>> {
    let latitude = check::number(body, "latitude", (-90.0, "-90"), (90.0, "90"))?;
    let longitude = check::number(body, "longitude", (-180.0, "-180"), (180.0, "180"))?;
    let label = check::text(body, "label", Some(""), 0, 80, None)?;
    let units = check::text(
        body,
        "units",
        Some("metric"),
        0,
        usize::MAX,
        Some("^(metric|imperial)$"),
    )?;
    Ok(object(json!({
        "latitude": latitude, "longitude": longitude, "label": label, "units": units,
    })))
}

fn stocks(body: &Map<String, Value>) -> Checked<Map<String, Value>> {
    let given = check::list(body, "symbols", None, 1, 12, check::as_text)?;
    let mut symbols: Vec<String> = Vec::new();
    for symbol in given {
        let symbol = crate::config_store::strip(&symbol).to_uppercase();
        if !symbol.is_empty() && !symbols.contains(&symbol) {
            symbols.push(symbol);
        }
    }
    if symbols.is_empty() || !symbols.iter().all(|symbol| SYMBOL.is_match(symbol)) {
        return Err(Fault::value(
            "A symbol is letters, digits, and . ^ = - alone, such as AAPL or ^GSPC.",
        )
        .under("symbols"));
    }
    Ok(object(json!({ "symbols": symbols })))
}

fn addresses(body: &Map<String, Value>, most: usize) -> Checked<Vec<String>> {
    let urls = check::list(body, "urls", None, 1, most, check::as_text)?;
    urls.iter().map(|url| valued(web(url), "urls")).collect()
}

fn feed(body: &Map<String, Value>) -> Checked<Map<String, Value>> {
    let urls = addresses(body, 10)?;
    let limit = check::integer(body, "limit", Some(8), 1, 30)?;
    Ok(object(json!({ "urls": urls, "limit": limit })))
}

fn calendar(body: &Map<String, Value>) -> Checked<Map<String, Value>> {
    let urls = addresses(body, 5)?;
    let days = check::integer(body, "days", Some(14), 1, 90)?;
    let limit = check::integer(body, "limit", Some(8), 1, 30)?;
    Ok(object(
        json!({ "urls": urls, "days": days, "limit": limit }),
    ))
}

fn mapping(value: &Value) -> Checked<Map<String, Value>> {
    let body = check::as_model(value, "Mapping")?;
    let field = match body.get("field") {
        None => return Err(Fault::new("Field required").under("field")),
        Some(Value::String(_) | Value::Object(_)) => body["field"].clone(),
        Some(_) => {
            return Err(Fault::new("Input should be a valid string")
                .under("str")
                .under("field"));
        }
    };
    let label = check::text(body, "label", Some(""), 0, 60, None)?;
    let format = check::text(body, "format", Some("text"), 0, usize::MAX, Some(FORMATS))?;
    let scale = match body.get("scale") {
        None | Some(Value::Null) => None,
        Some(scale) => Some(check::as_number(scale).map_err(|fault| fault.under("scale"))?),
    };
    let prefix = check::text(body, "prefix", Some(""), 0, 20, None)?;
    let suffix = check::text(body, "suffix", Some(""), 0, 20, None)?;
    let remap = check::list(body, "remap", Some(Vec::new()), 0, 20, check::as_object)?;
    let mut taken = object(json!({ "field": field, "label": label, "format": format }));
    if let Some(scale) = scale {
        taken.insert("scale".into(), json!(scale));
    }
    taken.insert("prefix".into(), json!(prefix));
    taken.insert("suffix".into(), json!(suffix));
    taken.insert("remap".into(), json!(remap));
    Ok(taken)
}

fn list_mapping(value: &Value) -> Checked<Map<String, Value>> {
    let body = check::as_model(value, "ListMapping")?;
    Ok(object(json!({
        "items": check::text(body, "items", Some(""), 0, 200, None)?,
        "name": check::text(body, "name", None, 0, 200, None)?,
        "label": check::text(body, "label", Some(""), 0, 200, None)?,
        "limit": check::integer(body, "limit", Some(8), 1, 30)?,
        "format": check::text(body, "format", Some("text"), 0, usize::MAX, Some(FORMATS))?,
        "target": check::text(body, "target", Some(""), 0, 2000, None)?,
    })))
}

fn api(body: &Map<String, Value>) -> Checked<Map<String, Value>> {
    let url = check::text(body, "url", None, 0, 2000, None)?;
    let url = crate::config_store::strip(&url).to_owned();
    if !Regex::new(r"^https?://[^\s\x1c-\x1f]+$")
        .is_ok_and(|pattern| pattern.is_match(&SECRET.replace_all(&url, "x")))
    {
        return Err(Fault::value(NOT_WEB).under("url"));
    }
    let method = check::text(
        body,
        "method",
        Some("GET"),
        0,
        usize::MAX,
        Some("^(GET|POST)$"),
    )?;
    let headers = match body.get("headers") {
        None => Map::new(),
        Some(Value::Object(headers)) => {
            if headers.len() > 20 {
                return Err(Fault::new(
                    "Dictionary should have at most 20 items after validation, not more",
                )
                .under("headers"));
            }
            for (name, value) in headers {
                check::as_text(value).map_err(|fault| fault.under(name).under("headers"))?;
            }
            headers.clone()
        }
        Some(_) => return Err(Fault::new("Input should be a valid dictionary").under("headers")),
    };
    let given = body.get("requestBody").or_else(|| body.get("body"));
    let written = match given {
        None => None,
        Some(value @ (Value::Object(_) | Value::Array(_))) => {
            Some(json!(crate::audit::python_dumps(value, false)))
        }
        Some(value) => Some(value.clone()),
    };
    let mut bodied = Map::new();
    if let Some(written) = written {
        bodied.insert("body".into(), written);
    }
    let request_body =
        check::text(&bodied, "body", Some(""), 0, 10_000, None).map_err(|mut fault| {
            if given.is_some() && body.contains_key("requestBody") {
                fault.loc[0] = "requestBody".into();
            }
            fault
        })?;
    let display = check::text(
        body,
        "display",
        Some("block"),
        0,
        usize::MAX,
        Some("^(block|list|dynamic-list)$"),
    )?;
    let mappings = match body.get("mappings") {
        None => json!([]),
        Some(value) => match check::items(value, 0, usize::MAX, mapping) {
            Ok(list) => {
                if list.len() > 12 {
                    return Err(Fault::value("A widget shows at most 12 values.").under("mappings"));
                }
                json!(list)
            }
            Err(fault) => match list_mapping(value) {
                Ok(taken) => Value::Object(taken),
                Err(_) => return Err(fault.under("list[Mapping]").under("mappings")),
            },
        },
    };
    Ok(object(json!({
        "url": url, "method": method, "headers": headers, "body": request_body,
        "display": display, "mappings": mappings,
    })))
}

fn site(value: &Value) -> Checked<Map<String, Value>> {
    let body = check::as_model(value, "Site")?;
    let name = check::text(body, "name", None, 1, 60, None)?;
    let url = check::text(body, "url", None, 0, 2000, None)?;
    let url = valued(web(&url), "url")?;
    Ok(object(json!({ "name": name, "url": url })))
}

fn monitor(body: &Map<String, Value>) -> Checked<Map<String, Value>> {
    let sites = check::list(body, "sites", None, 1, 20, site)?;
    Ok(object(json!({ "sites": sites })))
}

fn notice(body: &Map<String, Value>) -> Checked<Map<String, Value>> {
    let text = check::text(body, "text", None, 1, 4000, None)?;
    let tone = check::text(
        body,
        "tone",
        Some("neutral"),
        0,
        usize::MAX,
        Some("^(neutral|info|success|warning|danger)$"),
    )?;
    let time = |name: &str| -> Checked<String> {
        let given = check::text(body, name, Some(""), 0, 40, None)?;
        let given = crate::config_store::strip(&given);
        if given.is_empty() {
            return Ok(String::new());
        }
        documents::instant(given)
            .map(|when| documents::iso_utc(&when))
            .ok_or_else(|| {
                Fault::value("A time is written as 2026-11-14T22:00 or with an offset.").under(name)
            })
    };
    let starts = time("starts")?;
    let ends = time("ends")?;
    Ok(object(
        json!({ "text": text, "tone": tone, "starts": starts, "ends": ends }),
    ))
}

fn frame(body: &Map<String, Value>) -> Checked<Map<String, Value>> {
    let html = check::text(body, "html", None, 1, 200_000, None)?;
    let mut taken = object(json!({ "html": html }));
    match body.get("source") {
        None | Some(Value::Null) => {}
        Some(source) => {
            let source =
                check::as_model(source, "ApiConfig").map_err(|fault| fault.under("source"))?;
            let source = api(source).map_err(|fault| fault.under("source"))?;
            taken.insert("source".into(), Value::Object(source));
        }
    }
    Ok(taken)
}

fn embed(body: &Map<String, Value>) -> Checked<Map<String, Value>> {
    let url = check::text(body, "url", None, 0, usize::MAX, None)?;
    Ok(object(json!({ "url": valued(web(&url), "url")? })))
}

fn object(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

/// A configuration model: its fields checked, in order.
type Model = fn(&Map<String, Value>) -> Checked<Map<String, Value>>;

/// A widget's configuration as its type keeps it.
///
/// # Errors
///
/// An unknown type, or a configuration the type does not take, in the words of its first fault.
pub fn validate(kind: &str, config: &Value) -> Result<Map<String, Value>, String> {
    let model: Model = match kind {
        "clock" => clock,
        "notes" => |_| Ok(Map::new()),
        "weather" => weather,
        "stocks" => stocks,
        "feed" => feed,
        "calendar" => calendar,
        "api" => api,
        "monitor" => monitor,
        "text" => notice,
        "frame" => frame,
        "embed" => embed,
        _ => return Err(format!("A widget is one of: {}.", TYPES.join(", "))),
    };
    let empty = Map::new();
    let body = if crate::users::truthy(Some(config)) {
        config.as_object().ok_or_else(|| {
            let name = match kind {
                "api" => "ApiConfig".to_owned(),
                other => {
                    let mut name = other[..1].to_uppercase();
                    name.push_str(&other[1..]);
                    format!("{name}Config")
                }
            };
            format!("Input should be a valid dictionary or instance of {name}")
        })?
    } else {
        &empty
    };
    model(body).map_err(|fault| fault.words())
}

/// An `api` widget from a Homepage `customapi` definition pasted as YAML: the first mapping with
/// a `url` and `mappings`, or of the type `customapi`, wherever it sits.
///
/// # Errors
///
/// Text that is not YAML, holds no such definition, or holds one the type does not take.
pub fn from_homepage(text: &str) -> Result<Value, String> {
    let document = crate::yaml::parse(text).map_err(|_| "The text is not YAML.".to_owned())?;
    fn find(node: &Value, depth: usize) -> Option<&Map<String, Value>> {
        if depth > 8 {
            return None;
        }
        let children: Vec<&Value> = match node {
            Value::Object(map) => {
                if crate::users::truthy(map.get("url"))
                    && (map.get("type").and_then(Value::as_str) == Some("customapi")
                        || map.contains_key("mappings"))
                {
                    return Some(map);
                }
                map.values().collect()
            }
            Value::Array(items) => items.iter().collect(),
            _ => return None,
        };
        children
            .into_iter()
            .find_map(|child| find(child, depth + 1))
    }
    let found = find(&document, 0).ok_or_else(|| {
        "The text holds no customapi widget: a mapping with a url and mappings.".to_owned()
    })?;
    let headers: Map<String, Value> = found
        .get("headers")
        .and_then(Value::as_object)
        .map(|headers| {
            headers
                .iter()
                .map(|(name, value)| (name.clone(), json!(python_str(value))))
                .collect()
        })
        .unwrap_or_default();
    let mut definition = found.clone();
    definition.insert("url".into(), json!(python_str(&found["url"])));
    definition.insert("headers".into(), Value::Object(headers));
    let config = validate("api", &Value::Object(definition))?;
    let interval = found
        .get("refreshInterval")
        .filter(|value| crate::users::truthy(Some(value)));
    let milliseconds = match interval {
        None => Some(0.0),
        Some(Value::Number(number)) => number.as_f64(),
        Some(Value::Bool(flag)) => Some(f64::from(u8::from(*flag))),
        Some(Value::String(text)) => check::as_number(&json!(text)).ok(),
        Some(_) => None,
    };
    let refresh = milliseconds
        .filter(|milliseconds| milliseconds.is_finite())
        .map_or(0, |milliseconds| {
            #[expect(clippy::cast_possible_truncation, reason = "Python's int() of a float")]
            let seconds = (milliseconds / 1000.0).trunc() as i64;
            seconds.clamp(0, 86_400)
        });
    Ok(json!({ "config": config, "refresh": refresh }))
}

// --- Secrets ------------------------------------------------------------------

/// The names of the secrets this node holds, never their values.
#[must_use]
pub fn secret_names(folder: &str) -> Vec<String> {
    secret_names_among(std::env::vars_os().map(|(name, _)| name), folder)
}

/// The names of the secrets among the environment's `variables` and `folder`'s files.
fn secret_names_among(
    variables: impl Iterator<Item = std::ffi::OsString>,
    folder: &str,
) -> Vec<String> {
    let mut names: Vec<String> = variables
        .filter_map(|name| name.into_string().ok())
        .filter_map(|name| name.strip_prefix(SECRET_ENV).map(str::to_owned))
        .filter(|name| !name.is_empty())
        .collect();
    let named = Regex::new(r"^[A-Za-z0-9_]{1,64}$").expect("a pattern");
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        if let Ok(name) = entry.file_name().into_string()
            && named.is_match(&name)
        {
            names.push(name);
        }
    }
    names.sort();
    names.dedup();
    names
}

/// Why a widget could not be read.
#[derive(Debug)]
pub enum Failure {
    /// What its tile shows.
    Widget(String),
    /// Anything else: a stranger's document of a shape the reader did not expect.
    Broken(String),
}

fn widget_error(why: impl Into<String>) -> Failure {
    Failure::Widget(why.into())
}

/// Where the widgets read from.
#[derive(Clone, Debug)]
pub struct Sources {
    /// The Open-Meteo forecast API.
    pub weather: String,
    /// The chart API, `{symbol}` standing for the symbol.
    pub stocks: String,
    /// The Open-Meteo geocoding API.
    pub geocoding: String,
    /// The folder of the node's secrets.
    pub secrets: String,
}

impl Sources {
    fn secret(&self, name: &str) -> Result<String, Failure> {
        if let Ok(value) = std::env::var(format!("{SECRET_ENV}{name}")) {
            return Ok(value);
        }
        std::fs::read(std::path::Path::new(&self.secrets).join(name))
            .ok()
            .and_then(|data| String::from_utf8(data).ok())
            .map(|text| crate::config_store::strip(&text).to_owned())
            .ok_or_else(|| widget_error(format!("This node holds no secret named {name}.")))
    }

    /// `text` with every `{{secret.NAME}}` replaced by the node's secret.
    ///
    /// # Errors
    ///
    /// A secret the node does not hold.
    pub fn fill(&self, text: &str) -> Result<String, Failure> {
        let mut filled = String::new();
        let mut last = 0;
        for found in SECRET.captures_iter(text) {
            let whole = found.get(0).expect("the match");
            filled.push_str(&text[last..whole.start()]);
            filled.push_str(&self.secret(&found[1])?);
            last = whole.end();
        }
        filled.push_str(&text[last..]);
        Ok(filled)
    }
}

// --- Reading ------------------------------------------------------------------

async fn get(url: &str, options: Typed) -> Result<fetch::Fetched, Failure> {
    fetch::typed(url, options)
        .await
        .map_err(|refused| widget_error(refused.0))
}

fn plain(public_only: bool) -> Typed {
    Typed::get(public_only, 2_000_000, Duration::from_secs(10))
}

/// The JSON an address answered.
fn answered_json(fetched: &fetch::Fetched) -> Result<Value, Failure> {
    if fetched.status >= 400 {
        return Err(widget_error(format!(
            "The address answered {}.",
            fetched.status
        )));
    }
    serde_json::from_slice(&fetched.body)
        .map_err(|_| widget_error("The address did not answer with JSON."))
}

/// Fetch and parse every address, returning what was read and how many failed.
async fn gather<F>(
    sources: &Sources,
    urls: &[Value],
    public_only: bool,
    parse: F,
) -> Result<(Vec<Map<String, Value>>, usize), Failure>
where
    F: Fn(&[u8]) -> Result<Vec<Map<String, Value>>, Failure>,
{
    let fetches = urls.iter().map(|url| async {
        let url = url.as_str().unwrap_or_default();
        let url = if public_only {
            url.to_owned()
        } else {
            sources.fill(url)?
        };
        let fetched = get(&url, plain(public_only)).await?;
        if fetched.status >= 400 {
            return Err(widget_error(format!(
                "The address answered {}.",
                fetched.status
            )));
        }
        parse(&fetched.body)
    });
    let results = futures_util::future::join_all(fetches).await;
    let mut read = Vec::new();
    let mut failed = Vec::new();
    for result in results {
        match result {
            Ok(found) => read.extend(found),
            Err(Failure::Widget(why)) => failed.push(why),
            Err(broken) => return Err(broken),
        }
    }
    if !failed.is_empty() && failed.len() == urls.len() {
        return Err(Failure::Widget(failed.swap_remove(0)));
    }
    Ok((read, failed.len()))
}

fn stamp(entry: &Map<String, Value>, key: &str) -> f64 {
    entry.get(key).and_then(Value::as_f64).unwrap_or(0.0)
}

async fn read_feed(
    sources: &Sources,
    config: &Map<String, Value>,
    public_only: bool,
) -> Result<Value, Failure> {
    let urls = config["urls"].as_array().cloned().unwrap_or_default();
    let (entries, failed) = gather(sources, &urls, public_only, documents::parse_feed).await?;
    let mut entries: Vec<Map<String, Value>> = entries
        .into_iter()
        .filter(|entry| entry["title"] != "")
        .collect();
    entries.sort_by(|a, b| stamp(b, "published").total_cmp(&stamp(a, "published")));
    let limit = usize::try_from(config["limit"].as_i64().unwrap_or(8)).unwrap_or(8);
    entries.truncate(limit);
    Ok(json!({ "items": entries, "failed": failed }))
}

async fn read_calendar(
    sources: &Sources,
    config: &Map<String, Value>,
    public_only: bool,
) -> Result<Value, Failure> {
    let urls = config["urls"].as_array().cloned().unwrap_or_default();
    let days = config["days"].as_i64().unwrap_or(14);
    let now = documents::now();
    let (mut events, failed) = gather(sources, &urls, public_only, |content| {
        documents::parse_calendar(content, days, now)
    })
    .await?;
    events.sort_by(|a, b| stamp(a, "start").total_cmp(&stamp(b, "start")));
    let limit = usize::try_from(config["limit"].as_i64().unwrap_or(8)).unwrap_or(8);
    events.truncate(limit);
    Ok(json!({ "events": events, "failed": failed }))
}

/// The rows of an Open-Meteo table of columns, each column under the name given for it.
fn columns(table: &Value, names: &[(&str, &str)]) -> Vec<Map<String, Value>> {
    let lists: Vec<(&str, Vec<Value>)> = names
        .iter()
        .map(|(name, column)| {
            let values = table
                .get(*column)
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            (*name, values)
        })
        .collect();
    let rows = lists.first().map_or(0, |(_, values)| values.len());
    (0..rows)
        .map(|row| {
            lists
                .iter()
                .map(|(name, values)| {
                    (
                        (*name).to_owned(),
                        values.get(row).cloned().unwrap_or(Value::Null),
                    )
                })
                .collect()
        })
        .collect()
}

fn table<'a>(answer: &'a Value, name: &str) -> &'a Value {
    static EMPTY: Value = Value::Null;
    answer
        .get(name)
        .filter(|value| value.is_object())
        .unwrap_or(&EMPTY)
}

async fn read_weather(sources: &Sources, config: &Map<String, Value>) -> Result<Value, Failure> {
    let imperial = config["units"] == "imperial";
    let query = format!(
        "?latitude={:.4}&longitude={:.4}&current=temperature_2m,apparent_temperature,relative_humidity_2m,weather_code,wind_speed_10m,is_day&hourly=temperature_2m,weather_code,precipitation_probability,is_day&forecast_hours=24&daily=weather_code,temperature_2m_max,temperature_2m_min,precipitation_probability_max,sunrise,sunset&timezone=auto&forecast_days=7{}",
        config["latitude"].as_f64().unwrap_or_default(),
        config["longitude"].as_f64().unwrap_or_default(),
        if imperial {
            "&temperature_unit=fahrenheit&wind_speed_unit=mph"
        } else {
            ""
        }
    );
    let answer = answered_json(&get(&format!("{}{query}", sources.weather), plain(false)).await?)?;
    if !answer.is_object() {
        return Err(Failure::Broken("The forecast is no object.".into()));
    }
    let current = table(&answer, "current");
    let days = columns(
        table(&answer, "daily"),
        &[
            ("date", "time"),
            ("code", "weather_code"),
            ("max", "temperature_2m_max"),
            ("min", "temperature_2m_min"),
            ("rain", "precipitation_probability_max"),
            ("sunrise", "sunrise"),
            ("sunset", "sunset"),
        ],
    );
    let hours = columns(
        table(&answer, "hourly"),
        &[
            ("time", "time"),
            ("temperature", "temperature_2m"),
            ("code", "weather_code"),
            ("rain", "precipitation_probability"),
            ("day", "is_day"),
        ],
    );
    let field = |name: &str| current.get(name).cloned().unwrap_or(Value::Null);
    let hours: Vec<Value> = hours
        .into_iter()
        .take(24)
        .map(|mut hour| {
            let time = one_line(hour.get("time"), 20);
            let day = match hour.get("day") {
                None | Some(Value::Null) => true,
                day => crate::users::truthy(day),
            };
            hour.insert("time".into(), json!(time));
            hour.insert("day".into(), json!(day));
            Value::Object(hour)
        })
        .collect();
    let days: Vec<Value> = days
        .into_iter()
        .take(7)
        .map(|mut day| {
            for name in ["date", "sunrise", "sunset"] {
                let text = one_line(day.get(name), 20);
                day.insert(name.into(), json!(text));
            }
            Value::Object(day)
        })
        .collect();
    let is_day = current
        .get("is_day")
        .is_none_or(|day| crate::users::truthy(Some(day)));
    Ok(json!({
        "label": config["label"],
        "units": config["units"],
        "temperature": field("temperature_2m"),
        "feels": field("apparent_temperature"),
        "humidity": field("relative_humidity_2m"),
        "wind": field("wind_speed_10m"),
        "code": field("weather_code"),
        "day": is_day,
        "hours": hours,
        "days": days,
    }))
}

/// A number as Python keeps it: a whole one exact, any other a float.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Number {
    Whole(i64),
    Float(f64),
}

impl Number {
    fn of(value: &Value) -> Option<Self> {
        match value {
            Value::Bool(flag) => Some(Self::Whole(i64::from(*flag))),
            Value::Number(number) => number
                .as_i64()
                .map(Self::Whole)
                .or_else(|| number.as_f64().map(Self::Float)),
            _ => None,
        }
    }

    #[expect(clippy::cast_precision_loss, reason = "Python's float() of an int")]
    const fn float(self) -> f64 {
        match self {
            Self::Whole(whole) => whole as f64,
            Self::Float(float) => float,
        }
    }

    fn minus(self, other: Self) -> Self {
        match (self, other) {
            (Self::Whole(a), Self::Whole(b)) => a
                .checked_sub(b)
                .map_or_else(|| Self::Float(self.float() - other.float()), Self::Whole),
            _ => Self::Float(self.float() - other.float()),
        }
    }

    fn value(self) -> Value {
        match self {
            Self::Whole(whole) => json!(whole),
            Self::Float(float) => json!(float),
        }
    }

    /// Python's `round(number, 4)`.
    fn rounded(self) -> Value {
        match self {
            Self::Whole(whole) => json!(whole),
            Self::Float(float) => json!(format!("{float:.4}").parse::<f64>().unwrap_or(float)),
        }
    }
}

/// Python's `math.isclose(a, b, rel_tol=1e-4)`.
fn is_close(a: f64, b: f64) -> bool {
    a == b || (a - b).abs() <= 1e-4 * a.abs().max(b.abs())
}

async fn read_quote(sources: &Sources, symbol: &str) -> Value {
    let refused = || json!({ "symbol": symbol, "ok": false });
    let quoted = percent_encoding::utf8_percent_encode(symbol, QUOTE_ALL).to_string();
    let address = format!(
        "{}?interval=1d&range=1mo",
        sources.stocks.replace("{symbol}", &quoted)
    );
    let Ok(fetched) = get(&address, plain(false)).await else {
        return refused();
    };
    let Ok(answer) = answered_json(&fetched) else {
        return refused();
    };
    let Some(result) = answer
        .get("chart")
        .and_then(|chart| chart.get("result"))
        .and_then(|result| result.get(0))
    else {
        return refused();
    };
    let (Some(meta), Some(closes)) = (
        result.get("meta").and_then(Value::as_object),
        result
            .get("indicators")
            .and_then(|indicators| indicators.get("quote"))
            .and_then(|quote| quote.get(0))
            .and_then(|quote| quote.get("close"))
            .and_then(Value::as_array),
    ) else {
        return refused();
    };
    let closes: Vec<Number> = closes.iter().filter_map(Number::of).collect();
    let price = match meta.get("regularMarketPrice") {
        Some(price) => Number::of(price),
        None => closes.last().copied(),
    };
    let Some(price) = price else {
        return refused();
    };
    // The last close is today's once the market has traded; the change is against the one before it.
    let before = match closes.last() {
        Some(last) if is_close(last.float(), price.float()) => &closes[..closes.len() - 1],
        _ => &closes[..],
    };
    let previous = before
        .last()
        .copied()
        .or_else(|| meta.get("chartPreviousClose").and_then(Number::of));
    let change = previous.map(|previous| price.minus(previous));
    let percent = match (change, previous) {
        (Some(change), Some(previous)) if previous.float() != 0.0 => {
            json!(change.float() / previous.float() * 100.0)
        }
        _ => Value::Null,
    };
    let name = ["shortName", "longName"]
        .iter()
        .find_map(|key| {
            meta.get(*key)
                .filter(|name| crate::users::truthy(Some(name)))
        })
        .cloned()
        .unwrap_or_else(|| json!(symbol));
    let points: Vec<Value> = closes
        .iter()
        .skip(closes.len().saturating_sub(30))
        .map(|close| close.rounded())
        .collect();
    json!({
        "symbol": symbol,
        "ok": true,
        "name": one_line(Some(&name), 60),
        "currency": one_line(meta.get("currency"), 8),
        "price": price.value(),
        "change": change.map_or(Value::Null, Number::value),
        "percent": percent,
        "points": points,
    })
}

/// What `quote(text, safe="")` leaves alone: letters, digits, and `_.-~`.
const QUOTE_ALL: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
    .remove(b'_')
    .remove(b'.')
    .remove(b'-')
    .remove(b'~');

async fn read_stocks(sources: &Sources, config: &Map<String, Value>) -> Value {
    let symbols: Vec<String> = config["symbols"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|symbol| symbol.as_str().map(str::to_owned))
        .collect();
    let quotes =
        futures_util::future::join_all(symbols.iter().map(|symbol| read_quote(sources, symbol)))
            .await;
    json!({ "quotes": quotes })
}

/// The places the geocoding API knows by `name`, for a weather widget's form.
///
/// # Errors
///
/// The API could not be read, or answered no list of places.
pub async fn places(sources: &Sources, name: &str) -> Result<Vec<Value>, Failure> {
    let name: String = crate::config_store::strip(name).chars().take(80).collect();
    if name.chars().count() < 2 {
        return Ok(Vec::new());
    }
    let mut address =
        url::Url::parse(&sources.geocoding).map_err(|error| Failure::Broken(error.to_string()))?;
    address
        .query_pairs_mut()
        .clear()
        .append_pair("name", &name)
        .append_pair("count", "6")
        .append_pair("format", "json");
    let answer = answered_json(&get(address.as_str(), plain(false)).await?)?;
    let Some(answer) = answer.as_object() else {
        return Err(Failure::Broken("The places are no object.".into()));
    };
    let results = answer
        .get("results")
        .filter(|results| crate::users::truthy(Some(results)))
        .cloned()
        .unwrap_or_else(|| json!([]));
    let Some(results) = results.as_array() else {
        return Err(Failure::Broken("The places are no list.".into()));
    };
    let mut found = Vec::new();
    for place in results {
        let place = place
            .as_object()
            .ok_or_else(|| Failure::Broken("A place is no object.".into()))?;
        let number = |key: &str| place.get(key).filter(|value| Number::of(value).is_some());
        let (Some(latitude), Some(longitude)) = (number("latitude"), number("longitude")) else {
            continue;
        };
        let label: Vec<String> = ["name", "admin1", "country"]
            .iter()
            .filter_map(|key| {
                place
                    .get(*key)
                    .filter(|part| crate::users::truthy(Some(part)))
            })
            .map(python_str)
            .collect();
        found.push(
            json!({ "label": label.join(", "), "latitude": latitude, "longitude": longitude }),
        );
    }
    Ok(found)
}

/// The value at `path` of a JSON document: dotted keys and list indexes, or the same as nested
/// objects.
#[must_use]
pub fn pick(document: &Value, path: &Value) -> Value {
    let mut document = document.clone();
    let mut path = path.clone();
    while let Value::Object(map) = &path {
        if map.len() != 1 {
            return Value::Null;
        }
        let (key, next) = map
            .iter()
            .next()
            .map(|(key, next)| (key.clone(), next.clone()))
            .unwrap_or_default();
        document = step(&document, &key);
        path = next;
    }
    if matches!(&path, Value::Null) || path == "" {
        return document;
    }
    for key in python_str(&path).split('.') {
        document = step(&document, key);
    }
    document
}

fn step(document: &Value, key: &str) -> Value {
    match document {
        Value::Object(map) => map.get(key).cloned().unwrap_or(Value::Null),
        Value::Array(items) => {
            let digits = key.trim_start_matches('-');
            if digits.is_empty() || !digits.chars().all(|ch| ch.is_ascii_digit()) {
                return Value::Null;
            }
            let Ok(index) = key.parse::<i64>() else {
                return Value::Null;
            };
            let length = i64::try_from(items.len()).unwrap_or(i64::MAX);
            if index < -length || index >= length {
                return Value::Null;
            }
            let at = if index < 0 { index + length } else { index };
            usize::try_from(at)
                .ok()
                .and_then(|at| items.get(at))
                .cloned()
                .unwrap_or(Value::Null)
        }
        _ => Value::Null,
    }
}

/// A picked value as the page is sent it: remapped, scaled, and never a structure.
fn shown_value(raw: &Value, mapping: &Map<String, Value>) -> Value {
    for entry in mapping
        .get("remap")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let any = crate::users::truthy(entry.get("any"));
        if any || python_str(entry.get("value").unwrap_or(&Value::Null)) == python_str(raw) {
            return json!(one_line(entry.get("to"), 200));
        }
    }
    if mapping.get("format").and_then(Value::as_str) == Some("size") {
        return json!(match raw {
            Value::Array(items) => items.len(),
            Value::Object(map) => map.len(),
            Value::String(text) => text.chars().count(),
            _ => 0,
        });
    }
    if raw.is_array() || raw.is_object() {
        return json!(one_line(
            Some(&json!(crate::audit::python_dumps(raw, false))),
            200
        ));
    }
    if let (Some(scale), Value::Number(_)) = (mapping.get("scale").and_then(Value::as_f64), raw) {
        return json!(Number::of(raw).map_or(0.0, Number::float) * scale);
    }
    match raw {
        Value::Number(_) | Value::Bool(_) | Value::Null => raw.clone(),
        other => json!(one_line(Some(other), 500)),
    }
}

/// The JSON an API widget's address answers.
async fn api_answer(sources: &Sources, config: &Map<String, Value>) -> Result<Value, Failure> {
    let mut headers = Vec::new();
    for (name, value) in config["headers"].as_object().into_iter().flatten() {
        headers.push((
            name.clone(),
            sources.fill(value.as_str().unwrap_or_default())?,
        ));
    }
    let body = config["body"].as_str().unwrap_or_default();
    let body = if body.is_empty() {
        None
    } else {
        Some(sources.fill(body)?)
    };
    if body.as_deref().is_some_and(|body| !body.is_empty())
        && !headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("content-type"))
    {
        headers.push(("Content-Type".into(), "application/json".into()));
    }
    let url = sources.fill(config["url"].as_str().unwrap_or_default())?;
    let options = Typed {
        method: config["method"].as_str().unwrap_or("GET").to_owned(),
        headers,
        body,
        ..plain(false)
    };
    answered_json(&get(&url, options).await?)
}

async fn read_api(sources: &Sources, config: &Map<String, Value>) -> Result<Value, Failure> {
    let answer = api_answer(sources, config).await?;
    if let Some(mappings) = config["mappings"].as_object() {
        let items = &mappings["items"];
        let rows = if items == "" {
            answer
        } else {
            pick(&answer, items)
        };
        let rows = match rows {
            Value::Object(map) => map.into_iter().map(|(_, value)| value).collect(),
            Value::Array(items) => items,
            _ => Vec::new(),
        };
        let limit = usize::try_from(mappings["limit"].as_i64().unwrap_or(8)).unwrap_or(8);
        let rows: Vec<Value> = rows
            .iter()
            .take(limit)
            .map(|row| {
                json!({
                    "name": one_line(Some(&pick(row, &mappings["name"])), 200),
                    "value": if mappings["label"] == "" {
                        Value::Null
                    } else {
                        shown_value(&pick(row, &mappings["label"]), mappings)
                    },
                    "link": if mappings["target"] == "" {
                        String::new()
                    } else {
                        web_link(Some(&pick(row, &mappings["target"])))
                    },
                })
            })
            .collect();
        return Ok(
            json!({ "display": "dynamic-list", "format": mappings["format"], "rows": rows }),
        );
    }
    let fields: Vec<Value> = config["mappings"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_object)
        .map(|mapping| {
            let field = &mapping["field"];
            let label = match mapping["label"].as_str() {
                Some("") | None => field.as_str().unwrap_or_default().to_owned(),
                Some(label) => label.to_owned(),
            };
            json!({
                "label": label,
                "value": shown_value(&pick(&answer, field), mapping),
                "format": mapping["format"],
                "prefix": mapping["prefix"],
                "suffix": mapping["suffix"],
            })
        })
        .collect();
    Ok(json!({ "display": config["display"], "fields": fields }))
}

/// Whether an address answers this node, and how fast; an answer below `up_below` is up.
async fn ask(url: &str, up_below: u16) -> Value {
    match fetch::typed(url, Typed::get(false, 5_000_000, Duration::from_secs(6))).await {
        Err(_) => json!({ "up": false, "status": 0, "ms": null }),
        Ok(fetched) => json!({
            "up": fetched.status < up_below,
            "status": fetched.status,
            "ms": python_round(fetched.seconds * 1000.0),
        }),
    }
}

/// Python's `round(number)`: to the nearest whole number, halves to the even one.
fn python_round(number: f64) -> i64 {
    #[expect(clippy::cast_possible_truncation, reason = "milliseconds")]
    let whole = number.round_ties_even() as i64;
    whole
}

async fn read_monitor(config: &Map<String, Value>) -> Value {
    let sites: Vec<Map<String, Value>> = config["sites"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_object)
        .cloned()
        .collect();
    let answers = futures_util::future::join_all(sites.iter().map(|site| async {
        let mut answer = ask(site["url"].as_str().unwrap_or_default(), 400).await;
        let mut shown = Map::new();
        shown.insert("name".into(), site["name"].clone());
        if let Some(answer) = answer.as_object_mut() {
            shown.append(answer);
        }
        Value::Object(shown)
    }))
    .await;
    json!({ "sites": answers })
}

async fn read(
    sources: &Sources,
    kind: &str,
    config: &Map<String, Value>,
    public_only: bool,
) -> Result<Value, Failure> {
    match kind {
        "weather" => read_weather(sources, config).await,
        "stocks" => Ok(read_stocks(sources, config).await),
        "feed" => read_feed(sources, config, public_only).await,
        "calendar" => read_calendar(sources, config, public_only).await,
        "api" => read_api(sources, config).await,
        "monitor" => Ok(read_monitor(config).await),
        "frame" => {
            let data = match config.get("source").and_then(Value::as_object) {
                Some(source) => api_answer(sources, source).await?,
                None => Value::Null,
            };
            Ok(json!({ "html": config["html"], "data": data }))
        }
        "reach" => Ok(ask(config["url"].as_str().unwrap_or_default(), 500).await),
        "text" => {
            // A notice outside its time is told to the page as such, which shows it to no one
            // but who edits the dashboard.
            let now = documents::now();
            let bound = |name: &str| {
                config
                    .get(name)
                    .and_then(Value::as_str)
                    .and_then(documents::instant)
                    .map(|when| documents::seconds_of(&when))
            };
            let early = bound("starts").is_some_and(|starts| now < starts);
            let late = bound("ends").is_some_and(|ends| now >= ends);
            let mut shown = config.clone();
            shown.insert("active".into(), json!(!(early || late)));
            Ok(Value::Object(shown))
        }
        // The rest is drawn from the configuration alone.
        _ => Ok(Value::Object(config.clone())),
    }
}

/// The answers kept, by configuration: when each stops being fresh, and the answer.
#[derive(Debug, Default)]
pub struct Cache {
    kept: Mutex<HashMap<String, (f64, Value)>>,
    locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl Cache {
    /// Forget every answer, after the library changed.
    pub fn reset(&self) {
        self.kept
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
        self.locks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }

    fn fresh(&self, key: &str) -> Option<Value> {
        self.kept
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(key)
            .filter(|(until, _)| *until > documents::now())
            .map(|(_, answer)| answer.clone())
    }

    /// What a widget shows, from the cache while it is fresh: `{ok: true, data, at}`, or
    /// `{ok: false, error, at}` where the widget could not be read.
    ///
    /// `refresh` is the seconds the answer is kept, the type's own for 0; `public_only` fetches
    /// nothing that is not of the public internet; `fresh` reads again whatever is kept.
    pub async fn data(
        &self,
        sources: &Sources,
        kind: &str,
        config: &Map<String, Value>,
        refresh: i64,
        public_only: bool,
        fresh: bool,
    ) -> Value {
        let refresh = if refresh == 0 {
            refresh_of(kind)
        } else {
            refresh
        };
        #[expect(clippy::cast_precision_loss, reason = "seconds")]
        let seconds = refresh.max(MIN_REFRESH) as f64;
        let key = crate::audit::python_json(&json!([kind, config, public_only]));
        if !fresh && let Some(answer) = self.fresh(&key) {
            return answer;
        }
        let lock = self
            .locks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(key.clone())
            .or_default()
            .clone();
        let _held = lock.lock().await;
        if !fresh && let Some(answer) = self.fresh(&key) {
            return answer;
        }
        let (answer, keep) = match read(sources, kind, config, public_only).await {
            Ok(data) => (
                json!({ "ok": true, "data": data, "at": documents::now() }),
                seconds,
            ),
            Err(Failure::Widget(why)) => (
                json!({ "ok": false, "error": why, "at": documents::now() }),
                seconds.min(ERROR_SECONDS),
            ),
            Err(Failure::Broken(why)) => {
                log::error!("Widget of type {kind} could not be read: {why}");
                (
                    json!({ "ok": false, "error": "The widget could not be read.", "at": documents::now() }),
                    seconds.min(ERROR_SECONDS),
                )
            }
        };
        let mut kept = self
            .kept
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if kept.len() >= CACHE_ENTRIES {
            let now = documents::now();
            let mut stale: Vec<String> = kept
                .iter()
                .filter(|(_, (until, _))| *until <= now)
                .map(|(name, _)| name.clone())
                .collect();
            if stale.is_empty() {
                stale = kept.keys().take(CACHE_ENTRIES / 4).cloned().collect();
            }
            let mut locks = self
                .locks
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for name in stale {
                kept.remove(&name);
                locks.remove(&name);
            }
        }
        kept.insert(key, (documents::now() + keep, answer.clone()));
        answer
    }
}

#[cfg(test)]
mod tests;
