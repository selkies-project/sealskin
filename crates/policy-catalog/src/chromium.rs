// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Chromium's policies: one YAML file per policy under `components/policy/resources/templates`,
//! and their translations in the `policy_templates_<locale>.xtb` beside them, where a message is
//! found by the fingerprint of its English text.

use std::collections::{BTreeMap, HashMap};
use std::io::Read as _;
use std::sync::LazyLock;

use base64::Engine as _;
use regex::{Captures, Regex};
use serde_json::{Map, Value, json};

use crate::fetch::Fetcher;
use crate::python::{splitlines, strip, truthy, unescape};
use crate::{Catalog, Translation};

const ARCHIVE: &str = "https://chromium.googlesource.com/chromium/src/+archive/{revision}/components/policy/resources/templates.tar.gz";
const XTB: &str = "https://chromium.googlesource.com/chromium/src/+/{revision}/components/policy/resources/policy_templates_{locale}.xtb?format=TEXT";
const SOURCE: &str =
    "https://chromium.googlesource.com/chromium/src/+/main/components/policy/resources/templates";
const SCHEMA_KEYS: [&str; 8] = [
    "type",
    "enum",
    "items",
    "properties",
    "required",
    "minimum",
    "maximum",
    "description",
];

/// A `<ph>` placeholder: its name and what it holds.
static PLACEHOLDER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?s)<ph\b[^>]*?name="([^"]*)"[^>]*>(.*?)</ph>"#).expect("a pattern")
});
static EXAMPLE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)<ex>(.*?)</ex>").expect("a pattern"));
static ARGUMENT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\A\$\d+\z").expect("a pattern"));
static TRANSLATION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?s)<translation id="(\d+)">(.*?)</translation>"#).expect("a pattern")
});
static TRANSLATED_PLACEHOLDER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"<ph name="([^"]*)"[\s\x1c-\x1f]*/>"#).expect("a pattern"));
static BLANK_LINES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\n{3,}").expect("a pattern"));

/// The English messages of a catalog's texts, which its translations are found by.
#[derive(Default)]
pub struct Messages {
    policies: HashMap<String, PolicyMessages>,
    /// By group, in the order of their ids.
    groups: BTreeMap<String, String>,
}

struct PolicyMessages {
    title: Option<String>,
    description: Option<String>,
    labels: Vec<Option<String>>,
}

/// A Chromium message as plain text: a `<ph>` placeholder becomes the text it holds, or its `<ex>`
/// example where it holds only a `$1` argument.
pub fn plain(text: Option<&str>) -> String {
    let text = text.unwrap_or_default();
    tidy(&PLACEHOLDER.replace_all(text, |found: &Captures<'_>| shown(&found[2])))
}

/// What a placeholder shows: its text, or its example where the text is an argument.
fn shown(inner: &str) -> String {
    let example = EXAMPLE.captures(inner);
    let text = EXAMPLE.replace_all(inner, "");
    let text = strip(&text);
    match example {
        Some(example) if ARGUMENT.is_match(text) => example[1].to_owned(),
        _ => text.to_owned(),
    }
}

fn tidy(text: &str) -> String {
    let unescaped = unescape(text);
    let lines: Vec<&str> = splitlines(strip(&unescaped))
        .into_iter()
        .map(strip)
        .collect();
    BLANK_LINES
        .replace_all(&lines.join("\n"), "\n\n")
        .into_owned()
}

/// The id a translation bundle files a Chromium message under: the fingerprint grit takes of the
/// message with each placeholder as its name, the first 64 bits of the MD5 with the sign bit
/// cleared.
pub fn message_id(text: &str) -> String {
    let presented = unescape(&PLACEHOLDER.replace_all(text, "${1}"));
    let digest = md5::compute(presented.as_bytes());
    let mut first = [0; 8];
    first.copy_from_slice(&digest[..8]);
    (u64::from_be_bytes(first) & 0x7FFF_FFFF_FFFF_FFFF).to_string()
}

/// A Chromium message in a bundle's language as plain text, or none when the bundle holds none.
fn translated(text: Option<&str>, bundle: &HashMap<String, String>) -> Option<String> {
    let text = text.filter(|text| !text.is_empty())?;
    let found = bundle.get(&message_id(text))?;
    let shown: HashMap<&str, String> = PLACEHOLDER
        .captures_iter(text)
        .map(|found| {
            (
                found.get(1).map_or("", |name| name.as_str()),
                shown(&found[2]),
            )
        })
        .collect();
    let filled = TRANSLATED_PLACEHOLDER.replace_all(found, |placeholder: &Captures<'_>| {
        shown.get(&placeholder[1]).cloned().unwrap_or_default()
    });
    Some(tidy(&filled))
}

/// A Chromium policy schema with its `$ref`s inlined and only the catalog's keys; a schema that
/// refers to itself ends in an empty schema at the second level.
fn schema(value: &Value, shared: &Map<String, Value>, open: &[&str]) -> Value {
    match value {
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| schema(item, shared, open))
                .collect(),
        ),
        Value::Object(map) => {
            if let Some(reference) = map.get("$ref").filter(|reference| !reference.is_null()) {
                return match reference
                    .as_str()
                    .and_then(|name| Some((name, shared.get(name)?)))
                {
                    Some((name, target)) if !open.contains(&name) => {
                        schema(target, shared, &[open, &[name]].concat())
                    }
                    _ => json!({}),
                };
            }
            let mut result = Map::new();
            for key in SCHEMA_KEYS {
                let Some(value) = map.get(key) else { continue };
                let kept = match (key, value) {
                    ("properties", Value::Object(properties)) => Value::Object(
                        properties
                            .iter()
                            .map(|(name, sub)| (name.clone(), schema(sub, shared, open)))
                            .collect(),
                    ),
                    ("items", _) => schema(value, shared, open),
                    _ => value.clone(),
                };
                result.insert(key.to_owned(), kept);
            }
            Value::Object(result)
        }
        other => other.clone(),
    }
}

/// The version a policy reached Linux desktop in, or none when it is not read there.
fn linux_since(supported_on: &[Value]) -> Result<Option<String>, String> {
    for entry in supported_on {
        let entry = entry.as_str().ok_or("a supported_on entry is not text")?;
        let (platform, versions) = entry.split_once(':').unwrap_or((entry, ""));
        if platform != "chrome.*" && platform != "chrome.linux" {
            continue;
        }
        let (since, until) = versions.split_once('-').unwrap_or((versions, ""));
        if until.is_empty() {
            return Ok(Some(since.to_owned()));
        }
    }
    Ok(None)
}

/// A field that Python reads as text where it is true: none where it is false.
fn text<'a>(value: Option<&'a Value>, what: &str) -> Result<Option<&'a str>, String> {
    match value {
        Some(Value::String(text)) => Ok(Some(text)),
        _ if !truthy(value) => Ok(None),
        _ => Err(format!("{what} is not text")),
    }
}

/// The Chromium policy definitions at `revision`, read into a catalog.
///
/// # Errors
///
/// A fetch that failed, or definitions not in the shape this reads.
pub fn catalog(fetcher: &Fetcher, revision: &str) -> Result<Catalog, String> {
    let archive = fetcher.fetch(&ARCHIVE.replace("{revision}", revision))?;
    let mut files = BTreeMap::new();
    let mut entries = tar::Archive::new(flate2::read::GzDecoder::new(archive.as_slice()));
    for entry in entries.entries().map_err(|error| error.to_string())? {
        let mut entry = entry.map_err(|error| error.to_string())?;
        let kind = entry.header().entry_type();
        if !kind.is_file() && !kind.is_contiguous() {
            continue;
        }
        let name = String::from_utf8_lossy(&entry.path_bytes()).into_owned();
        let name = name
            .strip_prefix("./")
            .map_or_else(|| name.clone(), str::to_owned);
        let mut data = Vec::new();
        entry
            .read_to_end(&mut data)
            .map_err(|error| error.to_string())?;
        files.insert(name, data);
    }
    let load = |name: &str| -> Result<Value, String> {
        let data = files
            .get(name)
            .ok_or_else(|| format!("{name} is not in the archive"))?;
        let text = std::str::from_utf8(data).map_err(|error| format!("{name}: {error}"))?;
        sealskin_yaml::parse(text).map_err(|error| format!("{name}: {error}"))
    };
    let shared = match load("common_schemas.yaml")? {
        Value::Object(shared) => shared,
        _ => Map::new(),
    };
    let mut groups: HashMap<String, String> = HashMap::new();
    let mut messages = Messages::default();
    let mut group_messages: HashMap<String, String> = HashMap::new();
    let mut policies = Vec::new();
    for path in files.keys() {
        let parts: Vec<&str> = path.split('/').collect();
        let [folder, group, filename] = parts[..] else {
            continue;
        };
        if folder != "policy_definitions" || !filename.ends_with(".yaml") {
            continue;
        }
        if filename == ".group.details.yaml" {
            let details = load(path)?;
            let caption = text(details.get("caption"), "a group caption")?.unwrap_or_default();
            let title = plain(Some(caption));
            groups.insert(
                group.to_owned(),
                if title.is_empty() {
                    group.to_owned()
                } else {
                    title
                },
            );
            group_messages.insert(group.to_owned(), caption.to_owned());
            continue;
        }
        if filename.starts_with('.') || filename == "policy_atomic_groups.yaml" {
            continue;
        }
        let definition = load(path)?;
        let definition = definition
            .as_object()
            .ok_or_else(|| format!("{path} is not a mapping"))?;
        let supported_on = match definition.get("supported_on") {
            Some(Value::Array(entries)) => entries.as_slice(),
            _ => &[],
        };
        let Some(since) = linux_since(supported_on)? else {
            continue;
        };
        if truthy(definition.get("device_only")) {
            continue;
        }
        let empty = json!({});
        let declared = definition
            .get("schema")
            .filter(|schema| truthy(Some(schema)))
            .unwrap_or(&empty);
        let mut policy_schema = schema(declared, &shared, &[]);
        let items: Vec<&Map<String, Value>> = match definition.get("items") {
            Some(Value::Array(items)) => items
                .iter()
                .filter_map(Value::as_object)
                .filter(|item| item.get("value").is_some_and(|value| !value.is_null()))
                .collect(),
            _ => Vec::new(),
        };
        let kind = definition
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let labelled =
            !items.is_empty() && ["int-enum", "string-enum", "string-enum-list"].contains(&kind);
        let name = filename
            .strip_suffix(".yaml")
            .unwrap_or(filename)
            .to_owned();
        let mut labels = Vec::new();
        if labelled {
            let mut values = Vec::new();
            let mut shown = Vec::new();
            for item in &items {
                let value = &item["value"];
                let caption = text(item.get("caption"), "an item caption")?;
                let label = plain(caption);
                shown.push(Value::String(if label.is_empty() {
                    sealskin_yaml::python_str(value)
                } else {
                    label
                }));
                values.push(value.clone());
                labels.push(caption.map(str::to_owned));
            }
            let target = if kind == "string-enum-list" && policy_schema.get("items").is_some() {
                policy_schema.get_mut("items")
            } else {
                Some(&mut policy_schema)
            };
            let target = target
                .and_then(Value::as_object_mut)
                .ok_or_else(|| format!("{path}: no schema to label"))?;
            target.insert("enum".into(), Value::Array(values));
            target.insert("x-labels".into(), Value::Array(shown));
        }
        let title = text(definition.get("caption"), "a caption")?;
        let description = text(definition.get("desc"), "a description")?;
        messages.policies.insert(
            name.clone(),
            PolicyMessages {
                title: title.map(str::to_owned),
                description: description.map(str::to_owned),
                labels,
            },
        );
        let mut policy = Map::new();
        policy.insert("name".into(), Value::String(name));
        policy.insert("group".into(), Value::String(group.to_owned()));
        policy.insert("title".into(), Value::String(plain(title)));
        policy.insert("description".into(), Value::String(plain(description)));
        policy.insert("schema".into(), policy_schema);
        policy.insert("since".into(), Value::String(since));
        if let Some(example) = definition
            .get("example_value")
            .filter(|example| !example.is_null())
        {
            policy.insert("example".into(), example.clone());
        }
        if truthy(
            definition
                .get("features")
                .and_then(|features| features.get("can_be_recommended")),
        ) {
            policy.insert("recommended".into(), Value::Bool(true));
        }
        if truthy(definition.get("deprecated")) {
            policy.insert("deprecated".into(), Value::Bool(true));
        }
        policies.push(policy);
    }
    let used: BTreeMap<String, String> = policies
        .iter()
        .filter_map(|policy| policy["group"].as_str())
        .map(|group| {
            (
                group.to_owned(),
                groups
                    .get(group)
                    .cloned()
                    .unwrap_or_else(|| group.to_owned()),
            )
        })
        .collect();
    messages.groups = used
        .keys()
        .map(|group| {
            (
                group.clone(),
                group_messages.get(group).cloned().unwrap_or_default(),
            )
        })
        .collect();
    Ok(Catalog {
        engine: "chromium",
        source: SOURCE,
        revision: revision.to_owned(),
        groups: used.into_iter().collect(),
        policies,
        messages,
    })
}

/// The texts of a Chromium catalog that the bundle of `locale` translates.
///
/// # Errors
///
/// A fetch that failed, or a bundle that is not Base64 of UTF-8.
pub fn translation(
    fetcher: &Fetcher,
    catalog: &Catalog,
    locale: &str,
) -> Result<Translation, String> {
    let encoded = fetcher.fetch(
        &XTB.replace("{revision}", &catalog.revision)
            .replace("{locale}", locale),
    )?;
    // `base64.b64decode` passes over what is not of its alphabet.
    let encoded: Vec<u8> = encoded
        .into_iter()
        .filter(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/' | b'='))
        .collect();
    let raw = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|error| format!("{locale}: {error}"))?;
    let raw = String::from_utf8(raw).map_err(|error| format!("{locale}: {error}"))?;
    let bundle: HashMap<String, String> = TRANSLATION
        .captures_iter(&raw)
        .map(|found| (found[1].to_owned(), found[2].to_owned()))
        .collect();
    let mut policies = Map::new();
    for policy in &catalog.policies {
        let name = policy["name"].as_str().unwrap_or_default();
        let Some(source) = catalog.messages.policies.get(name) else {
            continue;
        };
        let mut entry = Map::new();
        for (key, text) in [
            ("title", &source.title),
            ("description", &source.description),
        ] {
            if let Some(text) = translated(text.as_deref(), &bundle).filter(|text| !text.is_empty())
            {
                entry.insert(key.into(), Value::String(text));
            }
        }
        let labels: Vec<Option<String>> = source
            .labels
            .iter()
            .map(|label| translated(label.as_deref(), &bundle).filter(|label| !label.is_empty()))
            .collect();
        if labels.iter().any(Option::is_some) {
            let schema = &policy["schema"];
            let english = schema
                .get("items")
                .unwrap_or(schema)
                .get("x-labels")
                .filter(|labels| truthy(Some(labels)))
                .or_else(|| schema.get("x-labels"))
                .and_then(Value::as_array)
                .ok_or_else(|| format!("{name} has no labels"))?;
            let shown = labels
                .into_iter()
                .zip(english)
                .map(|(label, english)| label.map_or_else(|| english.clone(), Value::String))
                .collect();
            entry.insert("labels".into(), Value::Array(shown));
        }
        if !entry.is_empty() {
            policies.insert(name.to_owned(), Value::Object(entry));
        }
    }
    let groups = catalog
        .messages
        .groups
        .iter()
        .filter_map(|(group, source)| {
            let text = translated(Some(source), &bundle).filter(|text| !text.is_empty())?;
            Some((group.clone(), Value::String(text)))
        })
        .collect();
    Ok(Translation {
        revision: catalog.revision.clone(),
        locale: locale.to_owned(),
        groups,
        policies,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placeholders_show_their_text_or_example() {
        assert_eq!(
            plain(Some(
                "Go to <ph name=\"URL\">$1<ex>https://example.com</ex></ph> now"
            )),
            "Go to https://example.com now"
        );
        assert_eq!(
            plain(Some(
                "<ph name=\"PRODUCT_NAME\">$2<ex>Google Chrome</ex></ph> and <ph name=\"A\">kept<ex>x</ex></ph>"
            )),
            "Google Chrome and kept"
        );
        // The name is the first `name="` before the tag closes, wherever other attributes are.
        assert_eq!(plain(Some("<ph nname=\"x\" name=\"y\">a</ph>")), "a");
        assert_eq!(plain(Some("<ph id=\"n\" name=\"N\">\n  b \n</ph>")), "b");
        // `<ph>` alone, or a tag that closes before any name, is no placeholder.
        assert_eq!(
            plain(Some("<phx name=\"a\">b</ph>")),
            "<phx name=\"a\">b</ph>"
        );
        assert_eq!(
            plain(Some("<ph > name=\"a\">b</ph>")),
            "<ph > name=\"a\">b</ph>"
        );
        assert_eq!(plain(None), "");
    }

    #[test]
    fn tidies_lines_and_entities() {
        assert_eq!(
            plain(Some("  a &amp; b  \r\n\n\n\n  c\u{2028}d\x1c\n&lt;e&gt;  ")),
            "a & b\n\nc\nd\n\n<e>"
        );
    }

    #[test]
    fn fingerprints_as_grit() {
        // Ids of CPython's `message_id`; the first is that of a message of `policy_templates_de.xtb`
        // at the pinned revision.
        assert_eq!(
            message_id("Startup, Home page and New Tab page"),
            "6833988859168635883"
        );
        assert_eq!(message_id(""), "6061155539545534980");
        let english = "Enable <ph name=\"PRODUCT_NAME\">$1<ex>Google Chrome</ex></ph> &amp; more";
        assert_eq!(message_id(english), "1326919867401422097");
        assert_eq!(
            message_id(english),
            message_id("Enable PRODUCT_NAME & more")
        );
    }

    #[test]
    fn translations_fill_their_placeholders() {
        let english =
            "Open <ph name=\"URL\">$1<ex>chrome://x</ex></ph> in <ph name=\"P\">Chrome</ph>";
        let bundle = HashMap::from([(
            message_id(english),
            "In <ph name=\"P\"/> \u{1c}<ph name=\"URL\" \x1f/> öffnen <ph name=\"GONE\"/>"
                .to_owned(),
        )]);
        assert_eq!(
            translated(Some(english), &bundle).as_deref(),
            Some("In Chrome\nchrome://x öffnen")
        );
        assert_eq!(translated(Some("other"), &bundle), None);
        assert_eq!(translated(Some(""), &bundle), None);
    }
}
