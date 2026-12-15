// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A user's allowance and what is spent of it, as the Python server's `quota` reports them.
//!
//! `allowance_hours` per `allowance_period` (`day`, `week` from Monday, or `month`, in UTC) is
//! spent by weighted session time, which each node writes per day to
//! `cluster/usage/<day>/<node id>.yml`, a user's seconds by name; what is spent is the sum over
//! the days of the running period and the nodes. This node runs no sessions, so the records hold
//! all there is.

use std::path::Path;

use serde_json::{Map, Value, json};

use crate::persistence;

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

/// The weighted hours a user spent in the running period, on every node.
#[must_use]
pub fn used_hours(cluster: &Path, username: &str, period: &str) -> f64 {
    used_hours_on(cluster, username, period, today())
}

fn used_hours_on(cluster: &Path, username: &str, period: &str, today: i64) -> f64 {
    let mut seconds = 0.0;
    for day in period_days(period, today) {
        let directory = cluster.join("usage").join(&day);
        for name in persistence::list_names(&directory) {
            match persistence::read_yaml(&directory.join(&name)) {
                Ok(record) => {
                    seconds += record.get(username).and_then(Value::as_f64).unwrap_or(0.0);
                }
                Err(error) => log::warn!("Could not read usage record {day}/{name}: {error}"),
            }
        }
    }
    seconds / 3600.0
}

/// The weighted hours every user spent in the running day, week, or month, by name.
#[must_use]
pub fn hours_by_user(cluster: &Path, period: &str) -> Map<String, Value> {
    let mut names = std::collections::BTreeSet::new();
    for day in period_days(period, today()) {
        let directory = cluster.join("usage").join(&day);
        for name in persistence::list_names(&directory) {
            if let Ok(Value::Object(record)) = persistence::read_yaml(&directory.join(&name)) {
                names.extend(record.keys().cloned());
            }
        }
    }
    names
        .into_iter()
        .map(|username| {
            let used = (used_hours(cluster, &username, period) * 100.0).round() / 100.0;
            (username, json!(used))
        })
        .collect()
}

/// A user's allowance and what is spent of it; none for an administrator or a user with none.
#[must_use]
pub fn allowance(
    cluster: &Path,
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
    let used = (used_hours(cluster, username, period) * 100.0).round() / 100.0;
    json!({ "hours": hours, "period": period, "used": used })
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
        let used = |period| used_hours_on(cluster.path(), "alice", period, today);
        assert!((used("day") - 1.5).abs() < 1e-9);
        assert!((used("week") - 3.5).abs() < 1e-9);
        assert!((used("month") - 4.5).abs() < 1e-9);
        assert!(used_hours_on(cluster.path(), "carol", "month", today).abs() < 1e-9);
    }
}
