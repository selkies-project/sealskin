// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Limits on how long a session runs and on what a user may spend, and the record of what they
//! ran, as the Python server's `quota` keeps them.
//!
//! * **Session length.** `session_hours` ends a session that old.
//! * **Time alone.** `session_idle_minutes` ends a session no page has been connected to for that
//!   long, as [`crate::api`]'s presence check tells it.
//! * **A template's limits.** Where the template of the application a session shows sets
//!   `session_hours` or `session_idle_minutes`, the value its container started with
//!   (`template_limits` of its `container_registry` entry) is the session's limit in place of its
//!   user's, a negative one lifting the user's.
//! * **Allowance.** `allowance_hours` per `allowance_period` (`day`, `week` from Monday, or
//!   `month`, in UTC) is spent by session time, weighted by the `cost` of the pool the session
//!   runs in (`gpu_cost` for a GPU session). A user out of allowance starts nothing new; a pool
//!   with `stop_when_spent` also ends what runs.
//!
//! Each node adds up the time of its own sessions ([`Usage::tick`]) and writes it to
//! `cluster/usage/<day>/<node id>.yml` every `usage_flush_seconds` ([`Usage::flush`]), an object no
//! other node writes. What is spent is the sum over the nodes as last read ([`Usage::load`]), this
//! node's own time counted as it stands.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Mutex, PoisonError};

use serde_json::{Map, Value, json};

use crate::config_store::TEMPLATE_LIMITS;
use crate::persistence;
use crate::server::App;
use crate::users::truthy;

const SECONDS_PER_DAY: i64 = 86_400;

/// The civil date of a day counted from 1970-01-01 (Howard Hinnant's `civil_from_days`).
pub(crate) fn civil(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// The dates, in UTC, of the day, week (from Monday), or month running on day `today`.
fn period_days(period: &str, today: i64) -> Vec<String> {
    let first = match period {
        "day" => today,
        // 1970-01-01 was a Thursday.
        "week" => today - (today + 3).rem_euclid(7),
        _ => today - (civil(today).2 - 1),
    };
    (first..=today)
        .map(|day| {
            let (year, month, day) = civil(day);
            format!("{year:04}-{month:02}-{day:02}")
        })
        .collect()
}

fn today() -> i64 {
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    i64::try_from(seconds).unwrap_or(i64::MAX) / SECONDS_PER_DAY
}

/// Weighted seconds by user.
type Spent = BTreeMap<String, f64>;

#[derive(Default)]
struct Kept {
    /// What each node wrote, by day and node, as last read.
    read: BTreeMap<String, BTreeMap<String, Spent>>,
    /// This node's own time by day, ahead of what it wrote.
    own: BTreeMap<String, Spent>,
    /// The days of `own` not written yet.
    dirty: BTreeSet<String>,
    last_tick: f64,
}

/// The usage records of the running week and month, and this node's own time.
#[derive(Default)]
pub struct Usage(Mutex<Kept>);

fn usage_dir(cluster: &Path, day: &str) -> std::path::PathBuf {
    cluster.join("usage").join(day)
}

fn day_name(day: i64) -> String {
    let (year, month, day) = civil(day);
    format!("{year:04}-{month:02}-{day:02}")
}

/// A number as Python's `float()` takes a setting: a number, or text that spells one.
fn number(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.trim().parse().ok(),
        Value::Bool(flag) => Some(f64::from(u8::from(*flag))),
        _ => None,
    }
}

impl Usage {
    fn kept(&self) -> std::sync::MutexGuard<'_, Kept> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Read the usage records of the running week and month; a day gone by is read once.
    pub fn load(&self, cluster: &Path, node_id: &str) {
        self.load_on(cluster, node_id, today());
    }

    fn load_on(&self, cluster: &Path, node_id: &str, today: i64) {
        let today_name = day_name(today);
        let wanted: BTreeSet<String> = period_days("month", today)
            .into_iter()
            .chain(period_days("week", today))
            .collect();
        let known: BTreeSet<String> = {
            let mut kept = self.kept();
            kept.read.retain(|day, _| wanted.contains(day));
            kept.read.keys().cloned().collect()
        };
        let mut fresh = BTreeMap::new();
        for day in &wanted {
            if known.contains(day) && *day != today_name {
                continue;
            }
            let directory = usage_dir(cluster, day);
            let mut nodes = BTreeMap::new();
            for name in persistence::list_names(&directory) {
                match persistence::read_yaml(&directory.join(&name)) {
                    Ok(record) => {
                        let spent: Spent = record
                            .as_object()
                            .into_iter()
                            .flatten()
                            .filter_map(|(user, seconds)| {
                                Some((user.clone(), number(Some(seconds))?))
                            })
                            .collect();
                        let node = name.strip_suffix(".yml").unwrap_or(&name).to_owned();
                        nodes.insert(node, spent);
                    }
                    Err(error) => log::warn!("Could not read usage record {day}/{name}: {error}"),
                }
            }
            fresh.insert(day.clone(), nodes);
        }
        let mut kept = self.kept();
        kept.read.extend(fresh);
        if kept.own.is_empty() {
            let own = kept
                .read
                .get(&today_name)
                .and_then(|nodes| nodes.get(node_id))
                .cloned()
                .unwrap_or_default();
            kept.own.insert(today_name, own);
        }
    }

    /// Count the next tick from `at`.
    #[cfg(test)]
    pub(crate) fn last_ticked_at(&self, at: f64) {
        self.kept().last_tick = at;
    }

    /// Add the time since the last tick to the user of every session running here.
    pub fn tick(&self, app: &App) {
        let pool = app.cluster.pool_record(&app.cluster.pool_of(&app.node_id));
        let truthy_number = |name: &str| number(pool.get(name).filter(|value| truthy(Some(value))));
        let cost = truthy_number("cost").unwrap_or(1.0);
        let gpu_cost = truthy_number("gpu_cost").unwrap_or(cost);
        let sessions: Vec<(String, bool)> = app
            .sessions
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .filter_map(|data| {
                let username = data.get("username").and_then(Value::as_str)?;
                (!username.is_empty())
                    .then(|| (username.to_owned(), truthy(data.get("gpu_config"))))
            })
            .collect();
        self.tick_at(
            crate::running::now(),
            today(),
            &app.node_id,
            (cost, gpu_cost),
            &sessions,
        );
    }

    fn tick_at(
        &self,
        now: f64,
        today: i64,
        node_id: &str,
        (cost, gpu_cost): (f64, f64),
        sessions: &[(String, bool)],
    ) {
        let mut kept = self.kept();
        let elapsed = if kept.last_tick > 0.0 {
            (now - kept.last_tick).min(300.0)
        } else {
            0.0
        };
        kept.last_tick = now;
        if elapsed <= 0.0 || sessions.is_empty() {
            return;
        }
        let day = day_name(today);
        let earlier = kept
            .read
            .get(&day)
            .and_then(|nodes| nodes.get(node_id))
            .cloned()
            .unwrap_or_default();
        let totals = kept.own.entry(day.clone()).or_insert(earlier);
        for (username, gpu) in sessions {
            *totals.entry(username.clone()).or_default() +=
                elapsed * if *gpu { gpu_cost } else { cost };
        }
        kept.dirty.insert(day);
    }

    /// Write this node's usage of the days it changed; a day that cannot be written is kept for
    /// the next flush.
    pub fn flush(&self, cluster: &Path, node_id: &str) {
        let today_name = day_name(today());
        let dirty: Vec<(String, Map<String, Value>)> = {
            let kept = self.kept();
            kept.dirty
                .iter()
                .map(|day| {
                    let record = kept
                        .own
                        .get(day)
                        .into_iter()
                        .flatten()
                        .map(|(user, seconds)| (user.clone(), json!(round(*seconds, 1))))
                        .collect();
                    (day.clone(), record)
                })
                .collect()
        };
        for (day, record) in dirty {
            let path = usage_dir(cluster, &day).join(format!("{node_id}.yml"));
            let written = persistence::read_bytes(&path)
                .and_then(|_| persistence::write_yaml(&path, &Value::Object(record.clone())));
            if let Err(error) = written {
                log::warn!("Could not write usage for {day}: {error}");
                continue;
            }
            let mut kept = self.kept();
            kept.dirty.remove(&day);
            let spent = record
                .iter()
                .filter_map(|(user, seconds)| Some((user.clone(), seconds.as_f64()?)))
                .collect();
            kept.read
                .entry(day)
                .or_default()
                .insert(node_id.to_owned(), spent);
        }
        let mut kept = self.kept();
        let Kept { own, dirty, .. } = &mut *kept;
        own.retain(|day, _| *day == today_name || dirty.contains(day));
    }

    /// The weighted hours a user spent in the running period, on every node.
    #[must_use]
    pub fn used_hours(&self, node_id: &str, username: &str, period: &str) -> f64 {
        self.used_hours_on(node_id, username, period, today())
    }

    fn used_hours_on(&self, node_id: &str, username: &str, period: &str, today: i64) -> f64 {
        let kept = self.kept();
        let mut seconds = 0.0;
        for day in period_days(period, today) {
            for (node, spent) in kept.read.get(&day).into_iter().flatten() {
                if node != node_id || !kept.own.contains_key(&day) {
                    seconds += spent.get(username).copied().unwrap_or(0.0);
                }
            }
            seconds += kept
                .own
                .get(&day)
                .and_then(|spent| spent.get(username))
                .copied()
                .unwrap_or(0.0);
        }
        seconds / 3600.0
    }

    /// The weighted hours every user the records name spent in the running day, week, or month.
    #[must_use]
    pub fn hours_by_user(&self, node_id: &str, period: &str) -> Map<String, Value> {
        let names: BTreeSet<String> = {
            let kept = self.kept();
            period_days(period, today())
                .iter()
                .filter_map(|day| kept.read.get(day))
                .flat_map(BTreeMap::values)
                .flat_map(BTreeMap::keys)
                .cloned()
                .collect()
        };
        names
            .into_iter()
            .map(|username| {
                let used = round(self.used_hours(node_id, &username, period), 2);
                (username, json!(used))
            })
            .collect()
    }
}

/// Python's `round(number, digits)`: the nearest decimal, a tie to the even digit.
fn round(number: f64, digits: usize) -> f64 {
    format!("{number:.digits$}").parse().unwrap_or(number)
}

/// A user's allowance and what is spent of it; none for an administrator or a user with none.
#[must_use]
pub fn allowance(
    app: &App,
    username: &str,
    is_admin: bool,
    effective: &Map<String, Value>,
) -> Value {
    let hours = effective
        .get("allowance_hours")
        .cloned()
        .unwrap_or(json!(-1));
    if is_admin || hours.as_f64().is_none_or(|hours| hours < 0.0) {
        return Value::Null;
    }
    let period = effective
        .get("allowance_period")
        .and_then(Value::as_str)
        .filter(|period| !period.is_empty())
        .unwrap_or("month");
    let used = round(app.usage.used_hours(&app.node_id, username, period), 2);
    json!({ "hours": hours, "period": period, "used": used })
}

/// The `container_registry` entry of the application a session shows.
#[must_use]
pub fn shown_entry(data: &Map<String, Value>) -> Option<&Value> {
    let app_id = data.get("provider_app_id")?.as_str()?;
    data.get("container_registry")?.get(app_id)
}

/// The settings a session is held to: its user's, with the limits of the template of the
/// application it shows in their place.
#[must_use]
pub fn session_settings(
    data: &Map<String, Value>,
    effective: &Map<String, Value>,
) -> Map<String, Value> {
    let shown = shown_entry(data)
        .and_then(|entry| entry.get("template_limits"))
        .and_then(Value::as_object);
    let mut held = effective.clone();
    for name in TEMPLATE_LIMITS {
        if let Some(value) = shown
            .and_then(|own| own.get(name))
            .filter(|value| !value.is_null())
        {
            held.insert(name.to_owned(), value.clone());
        }
    }
    held
}

/// A session of this node under limits: its id, its record, and the settings it is held to.
type Bound = (String, Map<String, Value>, Map<String, Value>);

/// This node's sessions whose user is under limits.
fn bound(app: &App) -> Vec<Bound> {
    let sessions = app
        .sessions
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    let users = app.users.read().unwrap_or_else(PoisonError::into_inner);
    sessions
        .into_iter()
        .filter_map(|(session_id, data)| {
            let Value::Object(data) = data else {
                return None;
            };
            let username = data
                .get("username")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if users.get(username).is_none_or(|user| user.is_admin) {
                return None;
            }
            let groups: Vec<Value> = data
                .get("provider_groups")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let effective = users.effective_settings(username, Some(&groups));
            if truthy(effective.get("admin")) {
                return None;
            }
            let held = session_settings(&data, &effective);
            Some((session_id, data, held))
        })
        .collect()
}

/// A limit of a session's settings; none where it sets none.
fn limit(settings: &Map<String, Value>, name: &str) -> Option<f64> {
    settings
        .get(name)
        .and_then(Value::as_f64)
        .filter(|value| *value >= 0.0)
}

/// The sessions on this node held to a `session_idle_minutes`, which presence watches.
#[must_use]
pub fn watched(app: &App) -> Vec<String> {
    bound(app)
        .into_iter()
        .filter(|(_, _, held)| limit(held, "session_idle_minutes").is_some())
        .map(|(session_id, _, _)| session_id)
        .collect()
}

/// The sessions on this node to end now, each with the reason: one older than its
/// `session_hours`, one no page was connected to for its `session_idle_minutes` (`alone` tells
/// how long), and, in a pool with `stop_when_spent`, one whose user is out of allowance.
#[must_use]
pub fn overdue(app: &App, alone: impl Fn(&str) -> f64) -> Vec<(String, String)> {
    let pool = app.cluster.pool_record(&app.cluster.pool_of(&app.node_id));
    let now = crate::running::now();
    let mut ending = Vec::new();
    for (session_id, data, held) in bound(app) {
        if let Some(hours) = limit(&held, "session_hours") {
            let created = number(data.get("created_at")).unwrap_or(now);
            if now - created >= hours * 3600.0 {
                let shown = crate::yaml::python_str(&held["session_hours"]);
                ending.push((
                    session_id,
                    format!("it reached the session length of {shown} hour(s)"),
                ));
                continue;
            }
        }
        if let Some(minutes) = limit(&held, "session_idle_minutes")
            && alone(&session_id) >= minutes * 60.0
        {
            let shown = crate::yaml::python_str(&held["session_idle_minutes"]);
            ending.push((
                session_id,
                format!("nobody was connected to it for {shown} minute(s)"),
            ));
            continue;
        }
        if truthy(pool.get("stop_when_spent")) {
            let username = data
                .get("username")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let spent = allowance(app, username, false, &held);
            if let (Some(used), Some(hours)) = (spent["used"].as_f64(), spent["hours"].as_f64())
                && used >= hours
            {
                ending.push((session_id, "its user's allowance is spent".to_owned()));
            }
        }
    }
    ending
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_period_runs_from_its_first_day_to_today() {
        // 2026-12-15, a Tuesday.
        let today = 20_802;
        assert_eq!(civil(today), (2026, 12, 15));
        assert_eq!(period_days("day", today), ["2026-12-15"]);
        assert_eq!(period_days("week", today), ["2026-12-14", "2026-12-15"]);
        let month = period_days("month", today);
        assert_eq!((month.len(), month[0].as_str()), (15, "2026-12-01"));
        assert_eq!(civil(-1), (1969, 12, 31));
        assert_eq!(civil(11_016), (2000, 2, 29));
    }

    #[test]
    fn what_is_spent_adds_up_every_node_of_the_period() {
        let cluster = tempfile::tempdir().expect("a directory");
        let today = 20_802;
        for (day, node, seconds) in [
            ("2026-12-15", "east", 3600.0),
            ("2026-12-15", "west", 1800.0),
            ("2026-12-14", "east", 7200.0),
            ("2026-12-01", "east", 3600.0),
            ("2026-11-30", "east", 3600.0),
        ] {
            persistence::write_yaml(
                &cluster.path().join(format!("usage/{day}/{node}.yml")),
                &json!({ "alice": seconds, "bob": 1.0 }),
            )
            .expect("written");
        }
        let usage = Usage::default();
        usage.load_on(cluster.path(), "here", today);
        let used = |period| usage.used_hours_on("here", "alice", period, today);
        assert!((used("day") - 1.5).abs() < 1e-9);
        assert!((used("week") - 3.5).abs() < 1e-9);
        assert!((used("month") - 4.5).abs() < 1e-9);
        assert!(usage.used_hours_on("here", "carol", "month", today).abs() < 1e-9);
    }

    #[test]
    fn this_nodes_time_counts_by_its_pools_cost_and_is_written_as_its_record() {
        let cluster = tempfile::tempdir().expect("a directory");
        let today = 20_802;
        persistence::write_yaml(
            &cluster.path().join("usage/2026-12-15/here.yml"),
            &json!({ "alice": 3600.0 }),
        )
        .expect("written");
        let usage = Usage::default();
        usage.load_on(cluster.path(), "here", today);
        let sessions = [("alice".to_owned(), false), ("alice".to_owned(), true)];
        usage.tick_at(1000.0, today, "here", (2.0, 8.0), &sessions);
        assert!((usage.used_hours_on("here", "alice", "day", today) - 1.0).abs() < 1e-9);
        // The first tick only starts the clock; a long pause counts five minutes at most.
        usage.tick_at(1180.0, today, "here", (2.0, 8.0), &sessions);
        let spent = 3600.0 + 180.0 * 10.0;
        assert!((usage.used_hours_on("here", "alice", "day", today) - spent / 3600.0).abs() < 1e-9);
        usage.tick_at(
            9000.0,
            today,
            "here",
            (2.0, 8.0),
            &[("bob".to_owned(), false)],
        );
        assert!((usage.used_hours_on("here", "bob", "day", today) - 600.0 / 3600.0).abs() < 1e-9);
        usage.flush(cluster.path(), "here");
        assert_eq!(
            std::fs::read_to_string(cluster.path().join("usage/2026-12-15/here.yml"))
                .expect("written"),
            "alice: 5400.0\nbob: 600.0\n"
        );
        assert!((usage.used_hours_on("here", "alice", "day", today) - 1.5).abs() < 1e-9);
        assert!((round(2.675, 2) - 2.67).abs() < 1e-9 && (round(0.25, 1) - 0.2).abs() < 1e-9);
    }
}
