// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What feeds and calendars hold, and the times they and the widgets' configurations write, read
//! as the Python server reads them: RSS, Atom, and JSON Feed entries; iCalendar events and their
//! repeats; RFC 2822 dates as `email.utils.parsedate_to_datetime` and ISO 8601 times as
//! `datetime.fromisoformat` read them.
//!
//! A time is a wall clock in a zone, as Python's aware `datetime`: arithmetic moves the wall
//! clock, two times of one zone compare and subtract by their walls, and times of two zones by
//! their instants; a wall time a change of the clocks skips or repeats is the instant before the
//! change (`fold=0`). XML is read whole and well formed (lxml's recovering parser takes some
//! documents this one refuses).

use std::cmp::Ordering;

use jiff::civil::DateTime;
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use serde_json::{Map, Value, json};

use super::{Failure, one_line, web_link};

mod recover;

/// The time now, in seconds since the epoch.
#[must_use]
pub fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_secs_f64())
}

/// Whether the server knows a time zone by this exact name, as `zoneinfo.ZoneInfo` does.
#[must_use]
pub fn known_zone(name: &str) -> bool {
    zone(name).is_some()
}

fn zone(name: &str) -> Option<TimeZone> {
    if name.starts_with('/') || name.split('/').any(|part| part == ".." || part.is_empty()) {
        return None;
    }
    TimeZone::get(name)
        .ok()
        .filter(|zone| zone.iana_name() == Some(name))
}

/// The zone of a time: `datetime.UTC`, or a `ZoneInfo` by its key.
#[derive(Clone, Debug)]
enum Zone {
    Utc,
    Named(String, TimeZone),
    Fixed(i32),
}

impl Zone {
    fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Utc, Self::Utc) => true,
            (Self::Named(a, _), Self::Named(b, _)) => a == b,
            (Self::Fixed(a), Self::Fixed(b)) => a == b,
            _ => false,
        }
    }
}

/// An aware time: a wall clock and its zone.
#[derive(Clone, Debug)]
pub struct Moment {
    wall: DateTime,
    zone: Zone,
}

impl Moment {
    fn instant(&self) -> Option<Timestamp> {
        match &self.zone {
            Zone::Utc => TimeZone::UTC.to_timestamp(self.wall).ok(),
            Zone::Named(_, zone) => zone.to_timestamp(self.wall).ok(),
            Zone::Fixed(seconds) => {
                let wall = TimeZone::UTC.to_timestamp(self.wall).ok()?;
                wall.checked_sub(SignedDuration::from_secs(i64::from(*seconds)))
                    .ok()
            }
        }
    }

    fn compare(&self, other: &Self) -> Ordering {
        if self.zone.same(&other.zone) {
            self.wall.cmp(&other.wall)
        } else {
            self.instant().cmp(&other.instant())
        }
    }

    fn plus(&self, by: SignedDuration) -> Option<Self> {
        Some(Self {
            wall: self.wall.checked_add(by).ok()?,
            zone: self.zone.clone(),
        })
    }

    fn minus(&self, other: &Self) -> Option<SignedDuration> {
        if self.zone.same(&other.zone) {
            Some(self.wall.duration_since(other.wall))
        } else {
            Some(self.instant()?.duration_since(other.instant()?))
        }
    }

    fn seconds(&self) -> Option<f64> {
        self.instant().map(|instant| seconds_of(&instant))
    }
}

/// Seconds since the epoch of an instant, as Python's `timestamp()`.
#[must_use]
pub fn seconds_of(instant: &Timestamp) -> f64 {
    #[expect(clippy::cast_precision_loss, reason = "microseconds within 2^53")]
    let micros = instant.as_microsecond() as f64;
    micros / 1e6
}

/// The wall time and offset in seconds CPython 3.14.10's `datetime.fromisoformat` reads (the
/// docker-sealskin image's Python), following its C parser over the UTF-8 text and the NUL after
/// it; no offset for a naive time. A week date names its day, `24:00` the next day's midnight, and
/// an offset's fraction of a second moves the wall time instead.
fn from_iso(text: &str) -> Option<(DateTime, Option<i32>)> {
    if text.chars().count() < 7 {
        return None;
    }
    let bytes = text.as_bytes();
    let split = iso_separator(bytes)?;
    let (mut year, mut month, mut day) = iso_date(bytes, split)?;
    let mut clock = [0; 4];
    let mut zone = None;
    if bytes.len() > split {
        let width = match byte_at(bytes, split) {
            lead if lead & 0x80 == 0 => 1,
            lead if lead & 0xf0 == 0xe0 => 3,
            lead if lead & 0xf0 == 0xf0 => 4,
            _ => 2,
        };
        (clock, zone) = iso_time(bytes, split + width)?;
    }
    if clock[0] == 24 && (1..=12).contains(&month) {
        let last = jiff::civil::Date::new(i16::try_from(year).ok()?, i8::try_from(month).ok()?, 1)
            .ok()?
            .days_in_month();
        if day <= i64::from(last) {
            if clock[1..].iter().any(|part| *part != 0) {
                return None;
            }
            clock[0] = 0;
            day += 1;
            if day > i64::from(last) {
                day = 1;
                month += 1;
                if month > 12 {
                    month = 1;
                    year += 1;
                }
            }
        }
    }
    if !(1..=9999).contains(&year) {
        return None;
    }
    let wall = DateTime::new(
        i16::try_from(year).ok()?,
        i8::try_from(month).ok()?,
        i8::try_from(day).ok()?,
        i8::try_from(clock[0]).ok()?,
        i8::try_from(clock[1]).ok()?,
        i8::try_from(clock[2]).ok()?,
        i32::try_from(clock[3] * 1000).ok()?,
    )
    .ok()?;
    let Some((sign, offset)) = zone else {
        return Some((wall, None));
    };
    let seconds = offset[0] * 3600 + offset[1] * 60 + offset[2];
    if seconds >= 86_400 {
        return None;
    }
    let wall = wall
        .checked_sub(SignedDuration::from_micros(sign * offset[3]))
        .ok()?;
    Some((wall, Some(i32::try_from(sign * seconds).ok()?)))
}

/// A number of exactly `count` ASCII digits.
fn digits(text: &str, count: usize) -> Option<i64> {
    (text.len() == count && text.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| text.parse().ok())
        .flatten()
}

/// The byte at `at`, the NUL that ends a C string past the end.
fn byte_at(bytes: &[u8], at: usize) -> u8 {
    bytes.get(at).copied().unwrap_or(0)
}

/// The number of `count` ASCII digits at `at`, and where it ends.
fn digits_at(bytes: &[u8], at: usize, count: usize) -> Option<(usize, i64)> {
    let mut value = 0;
    for index in at..at + count {
        let byte = byte_at(bytes, index);
        if !byte.is_ascii_digit() {
            return None;
        }
        value = value * 10 + i64::from(byte - b'0');
    }
    Some((at + count, value))
}

/// Where the date of an ISO time ends, as `_find_isoformat_datetime_separator` finds it.
fn iso_separator(bytes: &[u8]) -> Option<usize> {
    let length = bytes.len();
    if length == 7 {
        return Some(7);
    }
    if bytes[4] == b'-' {
        if bytes[5] != b'W' {
            return Some(10);
        }
        if length > 8 && bytes[8] == b'-' {
            if length == 9 {
                return None;
            }
            return Some(if length > 10 && bytes[10].is_ascii_digit() {
                8
            } else {
                10
            });
        }
        return Some(8);
    }
    if bytes[4] != b'W' {
        return Some(8);
    }
    let digits = 7 + bytes[7..]
        .iter()
        .take_while(|byte| byte.is_ascii_digit())
        .count();
    Some(if digits < 9 {
        digits
    } else if digits % 2 == 0 {
        7
    } else {
        8
    })
}

/// Year, month, and day of the date before `split`: `YYYY-MM-DD`, `YYYYMMDD`, `YYYY-Www[-D]`,
/// or `YYYYWww[D]`.
fn iso_date(bytes: &[u8], split: usize) -> Option<(i64, i64, i64)> {
    let (mut at, year) = digits_at(bytes, 0, 4)?;
    let dashed = byte_at(bytes, at) == b'-';
    at += usize::from(dashed);
    if byte_at(bytes, at) == b'W' {
        let (mut at, week) = digits_at(bytes, at + 1, 2)?;
        let mut weekday = 1;
        if at < split {
            if dashed {
                if byte_at(bytes, at) != b'-' {
                    return None;
                }
                at += 1;
            }
            weekday = digits_at(bytes, at, 1)?.1;
        }
        if !(1..=9999).contains(&year) {
            return None;
        }
        let date = jiff::civil::ISOWeekDate::new(
            i16::try_from(year).ok()?,
            i8::try_from(week).ok()?,
            jiff::civil::Weekday::from_monday_one_offset(i8::try_from(weekday).ok()?).ok()?,
        )
        .ok()?
        .date();
        return Some((date.year().into(), date.month().into(), date.day().into()));
    }
    let (mut at, month) = digits_at(bytes, at, 2)?;
    if dashed {
        if byte_at(bytes, at) != b'-' {
            return None;
        }
        at += 1;
    }
    let (_, day) = digits_at(bytes, at, 2)?;
    Some((year, month, day))
}

/// A clock, then the sign and parts of its offset.
type IsoTime = ([i64; 4], Option<(i64, [i64; 4])>);

/// The time from `start` to the end, as `parse_isoformat_time` reads it.
fn iso_time(bytes: &[u8], start: usize) -> Option<IsoTime> {
    let end = bytes.len();
    let mut zone = start;
    loop {
        if matches!(byte_at(bytes, zone), b'Z' | b'+' | b'-') {
            break;
        }
        zone += 1;
        if zone >= end {
            break;
        }
    }
    let (clock, trailing) = clock_of(bytes, start, zone)?;
    if zone == end {
        return (!trailing).then_some((clock, None));
    }
    if byte_at(bytes, zone) == b'Z' {
        return (byte_at(bytes, zone + 1) == 0).then_some((clock, Some((1, [0; 4]))));
    }
    let sign = if byte_at(bytes, zone) == b'-' { -1 } else { 1 };
    let (offset, trailing) = clock_of(bytes, zone + 1, end)?;
    (!trailing).then_some((clock, Some((sign, offset))))
}

/// Hours, minutes, seconds, and microseconds of `HH[:?MM[:?SS[{.,}f+]]]` from `start` to `end`,
/// and whether anything but the NUL follows, as `parse_hh_mm_ss_ff` reads them.
fn clock_of(bytes: &[u8], start: usize, end: usize) -> Option<([i64; 4], bool)> {
    let mut parts = [0; 4];
    let mut at = start;
    let mut colons = true;
    for (index, part) in parts.iter_mut().take(3).enumerate() {
        (at, *part) = digits_at(bytes, at, 2)?;
        let next = byte_at(bytes, at);
        at += 1;
        if index == 0 {
            colons = next == b':';
        }
        // Python 3.14.10 on: a decimal mark needs a digit after it, whatever follows.
        if matches!(next, b'.' | b',') {
            if index < 2 || at >= end {
                return None;
            }
            break;
        } else if at >= end {
            return Some((parts, next != 0));
        } else if colons && next == b':' {
            if index == 2 {
                return None;
            }
        } else if !colons {
            at -= 1;
        } else {
            return None;
        }
    }
    let count = (end - at).min(6);
    let (mut at, fraction) = digits_at(bytes, at, count)?;
    parts[3] = fraction * 10_i64.pow(u32::try_from(6 - count).ok()?);
    while byte_at(bytes, at).is_ascii_digit() {
        at += 1;
    }
    Some((parts, byte_at(bytes, at) != 0))
}

/// The instant an ISO 8601 time names; one without an offset is taken as UTC.
#[must_use]
pub fn instant(text: &str) -> Option<Timestamp> {
    let (wall, offset) = from_iso(text)?;
    Moment {
        wall,
        zone: Zone::Fixed(offset.unwrap_or(0)),
    }
    .instant()
}

/// The instant an ISO 8601 time names; one without an offset is taken in the host's time zone,
/// as a naive `datetime`'s `timestamp()` takes it.
#[must_use]
pub fn local_instant(text: &str) -> Option<Timestamp> {
    instant_in(text, TimeZone::system())
}

/// The instant an ISO 8601 time names, one without an offset taken in `zone`.
fn instant_in(text: &str, zone: TimeZone) -> Option<Timestamp> {
    let (wall, offset) = from_iso(text)?;
    Moment {
        wall,
        zone: offset.map_or_else(|| Zone::Named(String::new(), zone), Zone::Fixed),
    }
    .instant()
}

/// An instant as Python's `isoformat()` writes it in UTC.
#[must_use]
pub fn iso_utc(instant: &Timestamp) -> String {
    let wall = TimeZone::UTC.to_datetime(*instant);
    let micros = wall.subsec_nanosecond() / 1000;
    let fraction = if micros == 0 {
        String::new()
    } else {
        format!(".{micros:06}")
    };
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}{fraction}+00:00",
        wall.year(),
        wall.month(),
        wall.day(),
        wall.hour(),
        wall.minute(),
        wall.second()
    )
}

/// Python's `int()` of text: digits with an optional sign, around blanks.
fn python_int(text: &str) -> Option<i64> {
    let text = text.trim();
    let unsigned = text.strip_prefix(['+', '-']).unwrap_or(text);
    if unsigned.is_empty() || !unsigned.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.strip_prefix('+').unwrap_or(text).parse().ok()
}

const MONTHS: [&str; 24] = [
    "jan",
    "feb",
    "mar",
    "apr",
    "may",
    "jun",
    "jul",
    "aug",
    "sep",
    "oct",
    "nov",
    "dec",
    "january",
    "february",
    "march",
    "april",
    "may",
    "june",
    "july",
    "august",
    "september",
    "october",
    "november",
    "december",
];
const DAYS: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];

/// `email.utils._parsedate_tz`: the date and time of an RFC 2822 date, and its offset in seconds
/// (none for `-0000`).
fn parsedate_tz(data: &str) -> Option<([i64; 6], Option<i64>)> {
    let mut data: Vec<String> = crate::config_store::split(data)
        .into_iter()
        .map(str::to_owned)
        .collect();
    if data.is_empty() {
        return None;
    }
    if data[0].ends_with(',') || DAYS.contains(&data[0].to_lowercase().as_str()) {
        data.remove(0);
    } else if let Some(at) = data[0].rfind(',') {
        data[0].replace_range(..=at, "");
    }
    if data.len() == 3 {
        let stuff: Vec<String> = data[0].split('-').map(str::to_owned).collect();
        if stuff.len() == 3 {
            data = stuff.into_iter().chain(data[1..].iter().cloned()).collect();
        }
    }
    if data.len() == 4 {
        let s = data[3].clone();
        let at = s.find('+').or_else(|| s.find('-'));
        match at {
            Some(at) if at > 0 => {
                data.truncate(3);
                data.push(s[..at].to_owned());
                data.push(s[at..].to_owned());
            }
            _ => data.push(String::new()),
        }
    }
    if data.len() < 5 {
        return None;
    }
    let (mut dd, mut mm, mut yy, mut tm, mut tz) = (
        data[0].clone(),
        data[1].clone(),
        data[2].clone(),
        data[3].clone(),
        data[4].clone(),
    );
    if dd.is_empty() || mm.is_empty() || yy.is_empty() {
        return None;
    }
    mm = mm.to_lowercase();
    if !MONTHS.contains(&mm.as_str()) {
        (dd, mm) = (mm, dd.to_lowercase());
        if !MONTHS.contains(&mm.as_str()) {
            return None;
        }
    }
    let mut month = i64::try_from(MONTHS.iter().position(|name| *name == mm)? + 1).ok()?;
    if month > 12 {
        month -= 12;
    }
    if dd.ends_with(',') {
        dd.pop();
    }
    if yy.find(':').is_some_and(|at| at > 0) {
        (yy, tm) = (tm, yy);
    }
    if yy.ends_with(',') {
        yy.pop();
        if yy.is_empty() {
            return None;
        }
    }
    if !yy.chars().next().is_some_and(|ch| ch.is_ascii_digit()) {
        (yy, tz) = (tz, yy);
    }
    if tm.ends_with(',') {
        tm.pop();
    }
    let mut clock: Vec<String> = tm.split(':').map(str::to_owned).collect();
    if clock.len() == 1 && clock[0].contains('.') {
        clock = clock[0].split('.').map(str::to_owned).collect();
        if !(2..=3).contains(&clock.len()) {
            return None;
        }
    } else if !(2..=3).contains(&clock.len()) {
        return None;
    }
    if clock.len() == 2 {
        clock.push("0".into());
    }
    let year = python_int(&yy)?;
    let day = python_int(&dd)?;
    let (hour, minute, second) = (
        python_int(&clock[0])?,
        python_int(&clock[1])?,
        python_int(&clock[2])?,
    );
    let year = match year {
        0..=68 => year + 2000,
        69..=99 => year + 1900,
        _ => year,
    };
    let tz = tz.to_uppercase();
    let named = match tz.as_str() {
        "UT" | "UTC" | "GMT" | "Z" => Some(0),
        "AST" => Some(-400),
        "ADT" | "EDT" => Some(-300 - i64::from(tz == "EDT") * 100),
        "EST" | "CDT" => Some(-500),
        "CST" | "MDT" => Some(-600),
        "MST" | "PDT" => Some(-700),
        "PST" => Some(-800),
        _ => None,
    };
    let mut offset = named.or_else(|| python_int(&tz));
    if offset == Some(0) && tz.starts_with('-') {
        offset = None;
    }
    let offset = offset.map(|offset| {
        if offset == 0 {
            0
        } else {
            let sign = offset.signum();
            let offset = offset.abs();
            sign * ((offset / 100) * 3600 + (offset % 100) * 60)
        }
    });
    Some(([year, month, day, hour, minute, second], offset))
}

/// The Unix time a feed's date names, in the RFC 822 or the ISO 8601 form.
fn stamp(value: Option<&Value>) -> Option<f64> {
    let text = value
        .filter(|value| crate::users::truthy(Some(value)))
        .map(crate::config_store::python_str)
        .unwrap_or_default();
    let text = crate::config_store::strip(&text);
    if text.is_empty() {
        return None;
    }
    let rfc = parsedate_tz(text).and_then(|(fields, offset)| {
        let offset = offset.unwrap_or(0);
        if offset.abs() >= 86_400 {
            return None;
        }
        let part = |index: usize| i8::try_from(fields[index]).ok();
        let wall = DateTime::new(
            i16::try_from(fields[0]).ok()?,
            part(1)?,
            part(2)?,
            part(3)?,
            part(4)?,
            part(5)?,
            0,
        )
        .ok()?;
        Some((wall, Some(i32::try_from(offset).ok()?)))
    });
    let (wall, offset) = rfc.or_else(|| from_iso(text))?;
    Moment {
        wall,
        zone: Zone::Fixed(offset.unwrap_or(0)),
    }
    .seconds()
}

/// An element's lowercased name without its namespace; empty for anything else, an entity
/// reference lxml keeps as a node among them.
///
/// # Errors
///
/// An element whose name has an unbound prefix ([`recover::INVALID`]) or whose namespace holds
/// a character XML does not allow, whose name Python's `etree.QName` refuses.
fn local_name(node: roxmltree::Node<'_, '_>) -> Result<String, Failure> {
    if !node.is_element() {
        return Ok(String::new());
    }
    if !node.tag_name().namespace().is_none_or(recover::compatible) {
        return Err(Failure::Broken("Invalid namespace".into()));
    }
    match node.tag_name().namespace() {
        Some(recover::ENTITY) if node.tag_name().name() == recover::INVALID => {
            Err(Failure::Broken("Invalid tag name".into()))
        }
        Some(recover::ENTITY) => Ok(String::new()),
        _ => Ok(node.tag_name().name().to_lowercase()),
    }
}

/// The first child named one of `names`, every child before it named on the way.
fn child<'a, 'input>(
    node: roxmltree::Node<'a, 'input>,
    names: &[&str],
) -> Result<Option<roxmltree::Node<'a, 'input>>, Failure> {
    for child in node.children() {
        if names.contains(&local_name(child)?.as_str()) {
            return Ok(Some(child));
        }
    }
    Ok(None)
}

/// The children of `parents` named `name`, every child named on the way.
fn children_named<'a, 'input>(
    parents: &[roxmltree::Node<'a, 'input>],
    name: &str,
) -> Result<Vec<roxmltree::Node<'a, 'input>>, Failure> {
    let mut found = Vec::new();
    for child in parents.iter().flat_map(|parent| parent.children()) {
        if local_name(child)? == name {
            found.push(child);
        }
    }
    Ok(found)
}

/// A text lxml gives Python: what [`recover::ESCAPE`] stands for read back, an error where lxml
/// cannot make a string of it.
fn python_text(text: &str) -> Result<String, Failure> {
    recover::unmasked(text)
        .map(std::borrow::Cow::into_owned)
        .ok_or_else(|| Failure::Broken("The text is not UTF-8.".into()))
}

/// The text of an element before its first child, as lxml's `.text`.
fn own_text(node: Option<roxmltree::Node<'_, '_>>) -> Result<Value, Failure> {
    let text = node
        .and_then(|node| node.first_child())
        .filter(roxmltree::Node::is_text)
        .and_then(|text| text.text())
        .unwrap_or_default();
    Ok(json!(python_text(text)?))
}

/// Every text of an element and its descendants, as lxml's `itertext()`.
fn all_text(node: Option<roxmltree::Node<'_, '_>>) -> Result<Value, Failure> {
    let text: String = node
        .map(|node| {
            node.descendants()
                .filter(roxmltree::Node::is_text)
                .filter_map(|text| text.text())
                .collect()
        })
        .unwrap_or_default();
    Ok(json!(python_text(&text)?))
}

/// An attribute of an element, as lxml's `.get`.
fn attribute(node: roxmltree::Node<'_, '_>, name: &str) -> Result<Option<String>, Failure> {
    node.attribute(name).map(python_text).transpose()
}

fn entry(title: &Value, link: &Value, published: Option<f64>, source: &str) -> Map<String, Value> {
    let Value::Object(entry) = json!({
        "title": one_line(Some(title), 300),
        "link": web_link(Some(link)),
        "published": published,
        "source": source,
    }) else {
        unreachable!("an object literal")
    };
    entry
}

/// The entries of an RSS, Atom, or JSON Feed document as `{title, link, published, source}`, an
/// XML one decoded and recovered as lxml's recovering parser reads it ([`recover`]).
///
/// # Errors
///
/// A document that is none of the three.
pub fn parse_feed(content: &[u8]) -> Result<Vec<Map<String, Value>>, Failure> {
    let refused = || Failure::Widget("The feed is not RSS, Atom, or JSON Feed.".into());
    if content.trim_ascii_start().first() == Some(&b'{') {
        let feed: Value = serde_json::from_slice(content)
            .map_err(|_| Failure::Widget("The feed is not valid JSON.".into()))?;
        let feed = feed
            .as_object()
            .ok_or_else(|| Failure::Broken("The feed is no object.".into()))?;
        let source = one_line(feed.get("title"), 80);
        let items = feed
            .get("items")
            .filter(|items| crate::users::truthy(Some(items)))
            .cloned()
            .unwrap_or_else(|| json!([]));
        let items = items
            .as_array()
            .ok_or_else(|| Failure::Broken("The items are no list.".into()))?;
        let first = |item: &Map<String, Value>, keys: [&str; 2]| {
            keys.iter()
                .find_map(|key| {
                    item.get(*key)
                        .filter(|value| crate::users::truthy(Some(value)))
                })
                .cloned()
                .unwrap_or(Value::Null)
        };
        return Ok(items
            .iter()
            .filter_map(Value::as_object)
            .map(|item| {
                entry(
                    &first(item, ["title", "content_text"]),
                    &first(item, ["url", "external_url"]),
                    stamp(item.get("date_published")),
                    &source,
                )
            })
            .collect());
    }
    let text = recover::recovered(&recover::decoded(content)).ok_or_else(refused)?;
    let document = roxmltree::Document::parse_with_options(&text, crate::xml::options(false))
        .map_err(|_| refused())?;
    let root = document.root_element();
    let mut entries = Vec::new();
    if local_name(root)? == "feed" {
        let source = one_line(Some(&own_text(child(root, &["title"])?)?), 80);
        for item in children_named(&[root], "entry")? {
            let links = children_named(&[item], "link")?;
            let mut chosen = None;
            for link in &links {
                if attribute(*link, "rel")?.as_deref().unwrap_or("alternate") == "alternate" {
                    chosen = Some(*link);
                    break;
                }
            }
            let chosen = chosen.or_else(|| links.first().copied());
            let (title, when) = (
                child(item, &["title"])?,
                child(item, &["published", "updated"])?,
            );
            let title = all_text(title)?;
            let href = match chosen {
                Some(link) => attribute(link, "href")?.unwrap_or_default(),
                None => String::new(),
            };
            entries.push(entry(
                &title,
                &json!(href),
                stamp(Some(&own_text(when)?)),
                &source,
            ));
        }
        return Ok(entries);
    }
    let channel = child(root, &["channel"])?.ok_or_else(refused)?;
    let source = one_line(Some(&own_text(child(channel, &["title"])?)?), 80);
    // RSS 1.0 keeps its items beside the channel, RSS 2.0 inside it.
    for item in children_named(&[channel, root], "item")? {
        let (title, link) = (child(item, &["title"])?, child(item, &["link"])?);
        let when = child(item, &["pubdate", "date"])?;
        entries.push(entry(
            &all_text(title)?,
            &own_text(link)?,
            stamp(Some(&own_text(when)?)),
            &source,
        ));
    }
    Ok(entries)
}

/// Python's `str.splitlines()`.
pub fn split_lines(text: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut start = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((at, ch)) = chars.next() {
        if matches!(
            ch,
            '\n' | '\r'
                | '\u{0b}'
                | '\u{0c}'
                | '\u{1c}'
                | '\u{1d}'
                | '\u{1e}'
                | '\u{85}'
                | '\u{2028}'
                | '\u{2029}'
        ) {
            lines.push(&text[start..at]);
            let mut end = at + ch.len_utf8();
            if ch == '\r'
                && let Some((next, '\n')) = chars.peek().copied()
            {
                chars.next();
                end = next + 1;
            }
            start = end;
        }
    }
    if start < text.len() {
        lines.push(&text[start..]);
    }
    lines
}

/// The time an iCalendar value names, in its own zone, and whether it is a whole day.
fn moment(value: &str, tzid: Option<&str>) -> Option<(Moment, bool)> {
    let value = crate::config_store::strip(value);
    if value.chars().count() == 8 {
        let wall = DateTime::new(
            i16::try_from(digits(value.get(..4)?, 4)?).ok()?,
            i8::try_from(digits(value.get(4..6)?, 2)?).ok()?,
            i8::try_from(digits(value.get(6..8)?, 2)?).ok()?,
            0,
            0,
            0,
            0,
        )
        .ok()?;
        return Some((
            Moment {
                wall,
                zone: Zone::Utc,
            },
            true,
        ));
    }
    let stripped = value.trim_end_matches('Z');
    if stripped.len() != 15 || stripped.as_bytes().get(8) != Some(&b'T') {
        return None;
    }
    let number = |range: std::ops::Range<usize>| {
        stripped
            .get(range)
            .and_then(|part| digits(part, part.len()))
    };
    let wall = DateTime::new(
        i16::try_from(number(0..4)?).ok()?,
        i8::try_from(number(4..6)?).ok()?,
        i8::try_from(number(6..8)?).ok()?,
        i8::try_from(number(9..11)?).ok()?,
        i8::try_from(number(11..13)?).ok()?,
        i8::try_from(number(13..15)?).ok()?,
        0,
    )
    .ok()?;
    let zone = match tzid.filter(|tzid| !tzid.is_empty() && !value.ends_with('Z')) {
        Some(tzid) => zone(tzid).map_or(Zone::Utc, |zone| Zone::Named(tzid.to_owned(), zone)),
        None => Zone::Utc,
    };
    Some((Moment { wall, zone }, false))
}

/// `when` moved by whole months, or none where that month has no such day.
fn add_months(when: &Moment, months: i64) -> Option<Moment> {
    let index = i64::from(when.wall.year()) * 12 + i64::from(when.wall.month()) - 1 + months;
    let year = i16::try_from(index.div_euclid(12)).ok()?;
    let month = i8::try_from(index.rem_euclid(12) + 1).ok()?;
    if !(1..=9999).contains(&year) {
        return None;
    }
    let wall = DateTime::new(
        year,
        month,
        when.wall.day(),
        when.wall.hour(),
        when.wall.minute(),
        when.wall.second(),
        when.wall.subsec_nanosecond(),
    )
    .ok()?;
    Some(Moment {
        wall,
        zone: when.zone.clone(),
    })
}

/// Occurrences of one repeating event looked at before giving up.
const MAX_STEPS: i64 = 2000;
const WEEKDAYS: [&str; 7] = ["MO", "TU", "WE", "TH", "FR", "SA", "SU"];

fn overflow() -> Failure {
    Failure::Broken("A date out of range.".into())
}

/// The starts of a repeating event between `first` and `last`: `FREQ` with `INTERVAL`, `COUNT`,
/// `UNTIL`, and, for a weekly event, `BYDAY`; the rest of the rule is ignored.
fn occurrences(
    start: &Moment,
    rule: &str,
    first: &Moment,
    last: &Moment,
) -> Result<Vec<Moment>, Failure> {
    let parts: std::collections::HashMap<&str, &str> = rule
        .split(';')
        .filter_map(|part| part.split_once('='))
        .collect();
    let freq = parts.get("FREQ").copied().unwrap_or_default();
    let Some(interval) = python_int(parts.get("INTERVAL").copied().unwrap_or("1")) else {
        return Ok(Vec::new());
    };
    let interval = interval.max(1);
    let count = match parts.get("COUNT") {
        Some(count) => match python_int(count) {
            Some(count) => Some(count),
            None => return Ok(Vec::new()),
        },
        None => None,
    };
    let stop = match parts.get("UNTIL").and_then(|until| moment(until, None)) {
        Some((until, whole_day)) => {
            let until = until
                .plus(SignedDuration::from_hours(if whole_day { 24 } else { 0 }))
                .ok_or_else(overflow)?;
            if until.compare(last) == Ordering::Less {
                until
            } else {
                last.clone()
            }
        }
        None => last.clone(),
    };
    let days: Vec<i64> = parts
        .get("BYDAY")
        .copied()
        .unwrap_or_default()
        .split(',')
        .filter_map(|day| {
            let tail = day.get(day.len().saturating_sub(2)..).unwrap_or(day);
            WEEKDAYS.iter().position(|name| *name == tail)
        })
        .filter_map(|day| i64::try_from(day).ok())
        .collect();
    let mut found = Vec::new();
    let mut seen = 0;
    for step in 0..MAX_STEPS {
        let base = match freq {
            "DAILY" | "WEEKLY" => {
                let days = if freq == "DAILY" { 1 } else { 7 } * interval * step;
                Some(
                    start
                        .plus(SignedDuration::from_hours(
                            days.checked_mul(24).ok_or_else(overflow)?,
                        ))
                        .ok_or_else(overflow)?,
                )
            }
            "MONTHLY" | "YEARLY" => add_months(
                start,
                step * interval * if freq == "YEARLY" { 12 } else { 1 },
            ),
            _ => return Ok(found),
        };
        let Some(base) = base else {
            continue;
        };
        let moments = if freq == "WEEKLY" && !days.is_empty() {
            let monday = i64::from(base.wall.weekday().to_monday_zero_offset());
            let week = base
                .plus(SignedDuration::from_hours(-24 * monday))
                .ok_or_else(overflow)?;
            let mut moments = days
                .iter()
                .map(|day| {
                    week.plus(SignedDuration::from_hours(24 * day))
                        .ok_or_else(overflow)
                })
                .collect::<Result<Vec<_>, _>>()?;
            moments.sort_by_key(|moment| moment.wall);
            moments.retain(|moment| moment.compare(start) != Ordering::Less);
            moments
        } else {
            vec![base.clone()]
        };
        for moment in moments {
            seen += 1;
            if moment.compare(&stop) == Ordering::Greater || count.is_some_and(|count| seen > count)
            {
                return Ok(found);
            }
            if moment.compare(first) != Ordering::Less {
                found.push(moment);
            }
        }
        if base.compare(&stop) == Ordering::Greater {
            return Ok(found);
        }
    }
    Ok(found)
}

/// The events of an iCalendar file that start, or still run, within the `days` after `now`, each
/// `{title, start, end, all_day, location}` with Unix times.
///
/// # Errors
///
/// A file that is not an iCalendar.
pub fn parse_calendar(
    content: &[u8],
    days: i64,
    now: f64,
) -> Result<Vec<Map<String, Value>>, Failure> {
    let text = String::from_utf8_lossy(content);
    if !text.contains("BEGIN:VCALENDAR") {
        return Err(Failure::Widget(
            "The calendar is not an iCalendar file.".into(),
        ));
    }
    let mut lines: Vec<String> = Vec::new();
    for raw in split_lines(&text) {
        if (raw.starts_with(' ') || raw.starts_with('\t'))
            && let Some(last) = lines.last_mut()
        {
            last.push_str(&raw[1..]);
        } else {
            lines.push(raw.to_owned());
        }
    }
    #[expect(clippy::cast_possible_truncation, reason = "microseconds of now")]
    let micros = (now * 1e6) as i64;
    let first = Timestamp::from_microsecond(micros)
        .map(|instant| Moment {
            wall: TimeZone::UTC.to_datetime(instant),
            zone: Zone::Utc,
        })
        .map_err(|_| overflow())?;
    let last = first
        .plus(SignedDuration::from_hours(days * 24))
        .ok_or_else(overflow)?;
    let mut events = Vec::new();
    let mut event: Option<std::collections::HashMap<String, Option<String>>> = None;
    let mut moments: std::collections::HashMap<String, Option<(Moment, bool)>> =
        std::collections::HashMap::new();
    for line in &lines {
        if line == "BEGIN:VEVENT" {
            event = Some(std::collections::HashMap::new());
            moments.clear();
        } else if line == "END:VEVENT" && event.is_some() {
            let fields = event.take().unwrap_or_default();
            if let Some(Some((start, whole_day))) = moments.get("DTSTART") {
                let length = match moments.get("DTEND") {
                    Some(Some((end, _))) => end.minus(start).ok_or_else(overflow)?,
                    _ => SignedDuration::from_hours(if *whole_day { 24 } else { 0 }),
                };
                let rule = fields.get("RRULE").cloned().flatten().unwrap_or_default();
                let starts = if rule.is_empty() {
                    vec![start.clone()]
                } else {
                    let from = first.plus(-length).ok_or_else(overflow)?;
                    occurrences(start, &rule, &from, &last)?
                };
                let text = |name: &str| fields.get(name).cloned().flatten().map(Value::String);
                for begin in starts {
                    let end = begin.plus(length).ok_or_else(overflow)?;
                    if begin.compare(&last) != Ordering::Greater
                        && end.compare(&first) != Ordering::Less
                    {
                        let Value::Object(found) = json!({
                            "title": one_line(text("SUMMARY").as_ref(), 200),
                            "start": begin.seconds().ok_or_else(overflow)?,
                            "end": end.seconds().ok_or_else(overflow)?,
                            "all_day": whole_day,
                            "location": one_line(text("LOCATION").as_ref(), 120),
                        }) else {
                            unreachable!("an object literal")
                        };
                        events.push(found);
                    }
                }
            }
        } else if let Some(fields) = event.as_mut()
            && let Some((head, value)) = line.split_once(':')
        {
            let mut head = head.split(';');
            let name = head.next().unwrap_or_default().to_uppercase();
            let params: std::collections::HashMap<&str, &str> =
                head.filter_map(|part| part.split_once('=')).collect();
            match name.as_str() {
                "DTSTART" | "DTEND" => {
                    moments.insert(name, moment(value, params.get("TZID").copied()));
                }
                "RRULE" => {
                    fields.insert(name, Some(value.to_owned()));
                }
                "SUMMARY" | "LOCATION" => {
                    let unescaped = value
                        .replace("\\,", ",")
                        .replace("\\;", ";")
                        .replace("\\n", " ")
                        .replace("\\N", " ")
                        .replace("\\\\", "\\");
                    fields.insert(name, Some(unescaped));
                }
                _ => {}
            }
        }
    }
    Ok(events)
}

#[cfg(test)]
mod tests;
