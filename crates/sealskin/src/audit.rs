// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! An append-only record of who did what on this node, as the Python server's `audit` keeps it:
//! each event one JSON line, keys sorted, in `<node_state_path>/audit/<day>.log`, in UTC. A log
//! that cannot be written never fails the request that caused it.

use std::io::Write as _;
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::path::Path;
use std::sync::Mutex;

use serde_json::{Map, Value};

use crate::quota::civil;

static LOCK: Mutex<()> = Mutex::new(());

/// A document as Python's `json.dumps(..., sort_keys=True)` writes it: `, ` and `: ` between,
/// anything beyond ASCII escaped.
#[must_use]
pub fn python_json(value: &Value) -> String {
    python_dumps(value, true)
}

/// A document as Python's `json.dumps` writes it, its keys sorted where `sort_keys`.
#[must_use]
pub fn python_dumps(value: &Value, sort_keys: bool) -> String {
    match value {
        Value::String(text) => {
            let mut written = String::from('"');
            for unit in text.encode_utf16() {
                match unit {
                    0x22 => written.push_str("\\\""),
                    0x5c => written.push_str("\\\\"),
                    0x0a => written.push_str("\\n"),
                    0x0d => written.push_str("\\r"),
                    0x09 => written.push_str("\\t"),
                    0x08 => written.push_str("\\b"),
                    0x0c => written.push_str("\\f"),
                    0x20..=0x7e => written.push(char::from(u8::try_from(unit).unwrap_or(b'?'))),
                    unit => written.push_str(&format!("\\u{unit:04x}")),
                }
            }
            written.push('"');
            written
        }
        Value::Array(items) => {
            let items: Vec<String> = items
                .iter()
                .map(|item| python_dumps(item, sort_keys))
                .collect();
            format!("[{}]", items.join(", "))
        }
        Value::Object(object) => {
            let mut keys: Vec<&String> = object.keys().collect();
            if sort_keys {
                keys.sort();
            }
            let items: Vec<String> = keys
                .into_iter()
                .map(|key| {
                    format!(
                        "{}: {}",
                        python_dumps(&Value::String(key.clone()), sort_keys),
                        python_dumps(&object[key], sort_keys)
                    )
                })
                .collect();
            format!("{{{}}}", items.join(", "))
        }
        Value::Number(number) if number.is_f64() => {
            crate::yaml::python_repr(number.as_f64().unwrap_or_default())
        }
        other => other.to_string(),
    }
}

/// Append an event: what happened, who did it, and what it was done to, empty values left out.
pub fn record(node_state_path: &str, event: &str, user: &str, fields: &[(&str, Value)]) {
    let elapsed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let seconds = i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX);
    let (year, month, day) = civil(seconds.div_euclid(86_400));
    let of_day = seconds.rem_euclid(86_400);
    let date = format!("{year:04}-{month:02}-{day:02}");
    let time = format!(
        "{date}T{:02}:{:02}:{:02}.{:03}+00:00",
        of_day / 3600,
        of_day % 3600 / 60,
        of_day % 60,
        elapsed.subsec_millis()
    );
    let mut entry = Map::new();
    entry.insert("time".into(), Value::String(time));
    entry.insert("event".into(), Value::String(event.into()));
    entry.insert("user".into(), Value::String(user.into()));
    for (key, value) in fields {
        if !value.is_null() && value.as_str() != Some("") {
            entry.insert((*key).into(), value.clone());
        }
    }
    let directory = Path::new(node_state_path).join("audit");
    let _held = LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let written = std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&directory)
        .and_then(|()| {
            std::fs::OpenOptions::new()
                .append(true)
                .create(true)
                .mode(0o600)
                .open(directory.join(format!("{date}.log")))
        })
        .and_then(|mut file| {
            file.write_all(format!("{}\n", python_json(&Value::Object(entry))).as_bytes())
        });
    if let Err(error) = written {
        log::warn!("Could not write the audit log: {error}");
    }
}

/// The days this node has a log for, newest first.
#[must_use]
pub fn days(node_state_path: &str) -> Vec<String> {
    let mut days: Vec<String> = std::fs::read_dir(Path::new(node_state_path).join("audit"))
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter_map(|name| name.strip_suffix(".log").map(str::to_owned))
        .collect();
    days.sort_unstable_by(|a, b| b.cmp(a));
    days
}

/// A date as `datetime.date.fromisoformat` reads one, `YYYY-MM-DD` or `YYYYMMDD`: days since the
/// epoch.
fn iso_date(text: &str) -> Option<i64> {
    fn digits(part: &str) -> Option<&str> {
        (!part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit())).then_some(part)
    }
    let (year, month, day) = match text.len() {
        10 if text.as_bytes()[4] == b'-' && text.as_bytes()[7] == b'-' => (
            digits(&text[..4])?,
            digits(&text[5..7])?,
            digits(&text[8..])?,
        ),
        8 => (
            digits(&text[..4])?,
            digits(&text[4..6])?,
            digits(&text[6..])?,
        ),
        _ => return None,
    };
    let date =
        jiff::civil::Date::new(year.parse().ok()?, month.parse().ok()?, day.parse().ok()?).ok()?;
    Some(i64::from(
        date.since(jiff::civil::date(1970, 1, 1)).ok()?.get_days(),
    ))
}

/// The events of a day, oldest first: `day` in UTC, today when empty, and with `last` the days
/// before today back to that one; those whose line holds every word of `query`, in any case.
#[must_use]
pub fn read(node_state_path: &str, day: &str, query: &str, last: &str) -> Vec<Value> {
    let elapsed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let today = i64::try_from(elapsed.as_secs())
        .unwrap_or(i64::MAX)
        .div_euclid(86_400);
    let first = if day.is_empty() {
        Some(today)
    } else {
        iso_date(day)
    };
    let since = if day.is_empty() && !last.is_empty() {
        iso_date(last)
    } else {
        first
    };
    let (Some(first), Some(since)) = (first, since) else {
        return Vec::new();
    };
    let lowered = query.to_lowercase();
    let words: Vec<&str> = lowered.split_whitespace().collect();
    let directory = Path::new(node_state_path).join("audit");
    let mut events = Vec::new();
    for current in since.min(first)..=since.max(first) {
        let (year, month, day) = civil(current);
        let text =
            std::fs::read_to_string(directory.join(format!("{year:04}-{month:02}-{day:02}.log")))
                .unwrap_or_default();
        for line in text.split_inclusive('\n') {
            let lowered = line.to_lowercase();
            if words.iter().any(|word| !lowered.contains(word)) {
                continue;
            }
            if let Ok(event) = serde_json::from_str::<Value>(line) {
                events.push(event);
            }
        }
    }
    events
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_event_is_a_line_of_json_as_python_writes_it() {
        assert_eq!(
            python_json(&json!({"user": "é\"", "a": [1, 2.5, true, null], "event": "x"})),
            "{\"a\": [1, 2.5, true, null], \"event\": \"x\", \"user\": \"\\u00e9\\\"\"}"
        );
        let state = tempfile::tempdir().expect("a directory");
        let path = state.path().to_string_lossy().into_owned();
        record(
            &path,
            "admin",
            "root",
            &[("method", json!("POST")), ("empty", json!(""))],
        );
        let logs = crate::persistence::list_names(&state.path().join("audit"));
        let text =
            std::fs::read_to_string(state.path().join("audit").join(&logs[0])).expect("a log");
        let line: Value = serde_json::from_str(text.trim()).expect("JSON");
        assert_eq!(
            (line["event"].as_str(), line["user"].as_str()),
            (Some("admin"), Some("root"))
        );
        assert!(line.get("empty").is_none());
        assert!(
            line["time"]
                .as_str()
                .is_some_and(|time| time.ends_with("+00:00"))
        );
    }
}
