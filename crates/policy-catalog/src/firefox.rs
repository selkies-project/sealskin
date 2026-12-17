// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Firefox's policies: one JSON Schema of every policy, and their descriptions in the
//! `policies-descriptions.ftl` of its localization repository.

use std::collections::{BTreeMap, HashSet};
use std::sync::LazyLock;

use regex::{Captures, Regex};
use serde_json::{Map, Value, json};

use crate::fetch::Fetcher;
use crate::python::{splitlines, strip, truthy};
use crate::{Catalog, Translation};

const SCHEMA: &str = "https://raw.githubusercontent.com/mozilla-firefox/firefox/{revision}/browser/components/enterprisepolicies/schemas/policies-schema.json";
const FTL: &str = "https://raw.githubusercontent.com/mozilla-l10n/firefox-l10n/{revision}/{locale}/browser/browser/policies/policies-descriptions.ftl";
const SOURCE: &str = "https://github.com/mozilla-firefox/firefox/blob/main/browser/components/enterprisepolicies/schemas/policies-schema.json";

static FTL_ENTRY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)^policy-([A-Za-z0-9]+) = (.*(?:\n[ \t]+.*)*)").expect("a pattern")
});
/// A term such as `{ -vendor-short-name }`.
static TERM: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\{[\s\x1c-\x1f]*-([a-z-]*)[\s\x1c-\x1f]*\}").expect("a pattern"));

/// `text` with each term naming the brand, such as `{ -brand-short-name }`, as `Firefox`.
fn branded(text: &str) -> String {
    TERM.replace_all(text, |term: &Captures<'_>| {
        if term[1].contains("brand") {
            "Firefox".to_owned()
        } else {
            term[0].to_owned()
        }
    })
    .into_owned()
}

/// A Firefox policy schema in the catalog's subset: a `$ref` to a URL definition becomes a string
/// of format `url`, a `oneOf` of constants an `enum` with labels, and a value of several types or
/// of free property names an empty or open schema.
fn schema(value: &Value, definitions: &Map<String, Value>) -> Value {
    let Value::Object(declared) = value else {
        return json!({});
    };
    if let Some(reference) = declared
        .get("$ref")
        .filter(|reference| !reference.is_null())
    {
        let name = reference.as_str().unwrap_or_default();
        let name = name.rsplit_once('/').map_or(name, |(_, last)| last);
        return if definitions.contains_key(name) {
            json!({"type": "string", "format": "url"})
        } else {
            json!({})
        };
    }
    let kind = declared.get("type").filter(|kind| !kind.is_null());
    if kind.is_some_and(Value::is_array) {
        return json!({});
    }
    let mut result = Map::new();
    if let Some(kind) = kind {
        result.insert("type".into(), kind.clone());
    }
    let constants = match declared.get("oneOf") {
        Some(Value::Array(choices))
            if !choices.is_empty()
                && choices
                    .iter()
                    .all(|choice| choice.get("const").is_some() && choice.is_object()) =>
        {
            Some(choices)
        }
        _ => None,
    };
    if let Some(choices) = constants {
        let values = choices
            .iter()
            .map(|choice| choice["const"].clone())
            .collect();
        let labels = choices
            .iter()
            .map(|choice| match choice.get("title") {
                title if truthy(title) => title.cloned().unwrap_or_default(),
                _ => Value::String(sealskin_yaml::python_str(&choice["const"])),
            })
            .collect();
        result.insert("enum".into(), Value::Array(values));
        result.insert("x-labels".into(), Value::Array(labels));
    } else if let Some(listed @ Value::Array(_)) = declared.get("enum") {
        result.insert("enum".into(), listed.clone());
    }
    let kind = kind.and_then(Value::as_str);
    if kind == Some("object") {
        let properties = declared.get("properties");
        if declared.contains_key("patternProperties") || !truthy(properties) {
            return json!({"type": "object"});
        }
        let properties = properties.and_then(Value::as_object).into_iter().flatten();
        result.insert(
            "properties".into(),
            Value::Object(
                properties
                    .map(|(name, sub)| (name.clone(), schema(sub, definitions)))
                    .collect(),
            ),
        );
        if let Some(required) = declared
            .get("required")
            .filter(|required| truthy(Some(required)))
        {
            result.insert("required".into(), required.clone());
        }
    }
    if kind == Some("array") {
        let empty = json!({});
        let items = declared
            .get("items")
            .filter(|items| truthy(Some(items)))
            .unwrap_or(&empty);
        result.insert("items".into(), schema(items, definitions));
    }
    for key in ["minimum", "maximum"] {
        if let Some(bound) = declared.get(key) {
            result.insert(key.into(), bound.clone());
        }
    }
    Value::Object(result)
}

/// Firefox's policy schema at `revision`, read into a catalog.
///
/// # Errors
///
/// A fetch that failed, or a schema not in the shape this reads.
pub fn catalog(fetcher: &Fetcher, revision: &str) -> Result<Catalog, String> {
    let document: Value =
        serde_json::from_slice(&fetcher.fetch(&SCHEMA.replace("{revision}", revision))?)
            .map_err(|error| format!("the Firefox policy schema: {error}"))?;
    let empty = Map::new();
    let definitions = document
        .get("definitions")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    let mut declared: Vec<(&String, &Value)> = document
        .get("properties")
        .and_then(Value::as_object)
        .ok_or("the Firefox policy schema has no properties")?
        .iter()
        .collect();
    declared.sort_by(|left, right| left.0.cmp(right.0));
    let mut policies = Vec::new();
    for (name, definition) in declared {
        let group = match definition.get("x-category") {
            Some(Value::String(group)) if !group.is_empty() => group.clone(),
            category if truthy(category) => return Err(format!("{name}: x-category is not text")),
            _ => "Miscellaneous".to_owned(),
        };
        let description = match definition.get("description") {
            Some(Value::String(text)) => strip(text).to_owned(),
            text if truthy(text) => return Err(format!("{name}: description is not text")),
            _ => String::new(),
        };
        let mut policy = Map::new();
        policy.insert("name".into(), Value::String(name.clone()));
        policy.insert("group".into(), Value::String(group));
        policy.insert("title".into(), Value::String(name.clone()));
        policy.insert("description".into(), Value::String(description));
        policy.insert("schema".into(), schema(definition, definitions));
        let since = ["x-compatibility", "firefox", "version_added"]
            .into_iter()
            .try_fold(definition, |value, key| {
                value.get(key).filter(|found| truthy(Some(found)))
            });
        if let Some(since) = since {
            policy.insert(
                "since".into(),
                Value::String(sealskin_yaml::python_str(since)),
            );
        }
        if let Some(Value::Array(examples)) = definition.get("examples")
            && let Some(example) = examples.last()
        {
            policy.insert("example".into(), example.clone());
        }
        if truthy(definition.get("x-restart-required")) {
            policy.insert("restart".into(), Value::Bool(true));
        }
        if truthy(definition.get("deprecated")) {
            policy.insert("deprecated".into(), Value::Bool(true));
        }
        policies.push(policy);
    }
    let groups: BTreeMap<String, String> = policies
        .iter()
        .filter_map(|policy| policy["group"].as_str())
        .map(|group| (group.to_owned(), group.to_owned()))
        .collect();
    Ok(Catalog {
        engine: "firefox",
        source: SOURCE,
        revision: revision.to_owned(),
        groups: groups.into_iter().collect(),
        policies,
        messages: crate::chromium::Messages::default(),
    })
}

/// The descriptions of a Firefox catalog that the localization of `locale` holds.
///
/// A message id is `policy-<name>` with a number after it once its text was rewritten; the highest
/// number is the current text.
///
/// # Errors
///
/// A fetch that failed, or a file that is not UTF-8.
pub fn translation(
    fetcher: &Fetcher,
    catalog: &Catalog,
    locale: &str,
    revision: &str,
) -> Result<Translation, String> {
    let raw = fetcher.fetch(
        &FTL.replace("{revision}", revision)
            .replace("{locale}", locale),
    )?;
    let raw = String::from_utf8(raw).map_err(|error| format!("{locale}: {error}"))?;
    let names: HashSet<&str> = catalog
        .policies
        .iter()
        .filter_map(|policy| policy["name"].as_str())
        .collect();
    let mut found: BTreeMap<&str, (u128, String)> = BTreeMap::new();
    for entry in FTL_ENTRY.captures_iter(&raw) {
        let key = entry.get(1).map_or("", |key| key.as_str());
        let text = splitlines(&entry[2])
            .into_iter()
            .map(strip)
            .collect::<Vec<_>>()
            .join(" ");
        let (name, version) = if names.contains(key) {
            (key, 0)
        } else {
            let stem = key.trim_end_matches(|ch: char| ch.is_ascii_digit());
            let digits = &key[stem.len()..];
            let version = if digits.is_empty() {
                0
            } else {
                digits
                    .parse()
                    .map_err(|_| format!("{locale}: {key} has too long a number"))?
            };
            (stem, version)
        };
        if names.contains(name) && found.get(name).is_none_or(|(held, _)| version >= *held) {
            found.insert(name, (version, branded(&text)));
        }
    }
    let policies = found
        .into_iter()
        .filter(|(_, (_, text))| !text.contains('{'))
        .map(|(name, (_, text))| (name.to_owned(), json!({"description": text})))
        .collect();
    Ok(Translation {
        revision: revision.to_owned(),
        locale: locale.to_owned(),
        groups: Map::new(),
        policies,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terms_naming_the_brand_become_firefox() {
        let replaced = branded;
        assert_eq!(
            replaced("{ -brand-short-name } and {-vendor-short-name}"),
            "Firefox and {-vendor-short-name}"
        );
        assert_eq!(
            replaced("{\u{1c}-x-brandy-\t}{ -Brand }"),
            "Firefox{ -Brand }"
        );
        assert_eq!(replaced("{ -brand-name x}"), "{ -brand-name x}");
    }
}
