// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::*;

const RSS: &[u8] = br#"<?xml version="1.0"?><!DOCTYPE rss [<!ENTITY x "boom">]>
<rss version="2.0"><channel><title>News</title>
<item><title>First &amp; foremost</title><link>https://example.org/1</link><pubDate>Mon, 02 Nov 2026 10:00:00 GMT</pubDate></item>
<item><title>Trap</title><link>javascript:alert(1)</link><pubDate>Tue, 03 Nov 2026 10:00:00 GMT</pubDate></item>
</channel></rss>"#;
const ATOM: &[u8] = br#"<feed xmlns="http://www.w3.org/2005/Atom"><title>Releases</title>
<entry><title>v2 <b>out</b></title><link rel="self" href="https://example.org/self"/><link href="https://example.org/v2"/><updated>2026-11-04T08:00:00Z</updated></entry></feed>"#;
const JSON_FEED: &[u8] = br#"{"title": "Blog", "items": [{"title": "Post", "url": "https://example.org/post", "date_published": "2026-11-01T00:00:00+00:00"}]}"#;
const ICS: &[u8] = b"BEGIN:VCALENDAR
BEGIN:VEVENT
SUMMARY:Stand-up\\, daily
DTSTART;TZID=Europe/Berlin:20260701T093000
DTEND;TZID=Europe/Berlin:20260701T094500
RRULE:FREQ=WEEKLY;BYDAY=MO,WE
END:VEVENT
BEGIN:VEVENT
SUMMARY:Maintenance
  window
DTSTART;VALUE=DATE:20261116
LOCATION:Rack 4
END:VEVENT
BEGIN:VEVENT
SUMMARY:Long gone
DTSTART:20200101T000000Z
END:VEVENT
END:VCALENDAR
";
/// 2026-11-14T12:00:00Z.
const NOW: f64 = 1_794_657_600.0;

#[test]
fn feeds_of_the_three_kinds_are_read_and_a_script_link_is_dropped() {
    let rss = parse_feed(RSS).expect("a feed");
    let shown: Vec<Value> = rss
        .iter()
        .map(|entry| json!([entry["title"], entry["link"], entry["source"]]))
        .collect();
    assert_eq!(
        shown,
        [
            json!(["First & foremost", "https://example.org/1", "News"]),
            json!(["Trap", "", "News"])
        ]
    );
    assert_eq!(rss[0]["published"], json!(1_793_613_600.0));
    let atom = parse_feed(ATOM).expect("a feed");
    assert_eq!(
        json!([atom[0]["title"], atom[0]["link"], atom[0]["source"]]),
        json!(["v2 out", "https://example.org/v2", "Releases"])
    );
    assert_eq!(
        parse_feed(JSON_FEED).expect("a feed")[0]["link"],
        "https://example.org/post"
    );
    assert!(matches!(
        parse_feed(b"<html><body>not a feed</body></html>"),
        Err(Failure::Widget(_))
    ));
    assert!(matches!(
        parse_feed(b"This is no feed."),
        Err(Failure::Widget(_))
    ));
}

#[test]
fn a_calendar_gives_the_coming_events_and_repeats_the_repeating() {
    let mut events = parse_calendar(ICS, 7, NOW).expect("a calendar");
    events.sort_by(|a, b| {
        a["start"]
            .as_f64()
            .unwrap_or(0.0)
            .total_cmp(&b["start"].as_f64().unwrap_or(0.0))
    });
    let shown: Vec<Value> = events
        .iter()
        .map(|event| {
            let start = Timestamp::from_second(event["start"].as_f64().unwrap_or(0.0) as i64)
                .expect("a time");
            json!([
                event["title"],
                start.strftime("%m-%d %H:%M").to_string(),
                event["all_day"]
            ])
        })
        .collect();
    assert_eq!(
        shown,
        [
            json!(["Maintenance window", "11-16 00:00", true]),
            json!(["Stand-up, daily", "11-16 08:30", false]),
            json!(["Stand-up, daily", "11-18 08:30", false]),
        ]
    );
    let located: Vec<&Value> = events
        .iter()
        .filter(|event| event["all_day"] == true)
        .map(|event| &event["location"])
        .collect();
    assert_eq!(located, [&json!("Rack 4")]);
    assert!(matches!(
        parse_calendar(b"hello", 7, NOW),
        Err(Failure::Widget(_))
    ));
}

#[test]
fn dates_are_read_as_email_and_datetime_read_them() {
    let seconds = |text: &str| stamp(Some(&json!(text)));
    assert_eq!(
        seconds("Mon, 01 Jun 2020 08:00:00 +0200"),
        Some(1_590_991_200.0)
    );
    assert_eq!(seconds("1 Jun 20 06:00 GMT"), Some(1_590_991_200.0));
    assert_eq!(
        seconds("Mon, 01 Jun 2020 02:00:00 EDT"),
        Some(1_590_991_200.0)
    );
    assert_eq!(seconds("2020-06-01T06:00:00Z"), Some(1_590_991_200.0));
    assert_eq!(seconds("2020-06-01T08:00+02:00"), Some(1_590_991_200.0));
    assert_eq!(seconds("someday"), None);
    assert_eq!(split_lines("a\r\nb\rc\u{2028}d\n"), ["a", "b", "c", "d"]);
}

#[test]
fn a_repeat_keeps_its_hour_across_a_change_of_the_clocks() {
    let calendar = b"BEGIN:VCALENDAR\nBEGIN:VEVENT\nSUMMARY:x\nDTSTART;TZID=Europe/Berlin:20261020T090000\nRRULE:FREQ=DAILY;COUNT=30\nEND:VEVENT\nEND:VCALENDAR\n";
    // 2026-10-24T12:00Z, the clocks change on the 25th.
    let events = parse_calendar(calendar, 2, 1_792_843_200.0).expect("a calendar");
    let starts: Vec<f64> = events
        .iter()
        .filter_map(|event| event["start"].as_f64())
        .collect();
    // 09:00 CET on the 25th and the 26th, as Python moves the wall clock.
    assert_eq!(starts, [1_792_915_200.0, 1_793_001_600.0]);
}

#[test]
fn a_broken_or_foreign_feed_is_read_as_lxml_recovers_it() {
    use base64::Engine as _;
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/feeds/recovered.json");
    let cases: Value =
        serde_json::from_str(&std::fs::read_to_string(path).expect("a fixture")).expect("JSON");
    let mut differing = Vec::new();
    let mut read = 0;
    for case in cases.as_array().expect("cases") {
        let name = case["name"].as_str().expect("a name");
        let content = base64::engine::general_purpose::STANDARD
            .decode(case["content"].as_str().expect("content"))
            .expect("base64");
        let ours = parse_feed(&content);
        let same = match (&ours, case.get("entries"), case.get("refused")) {
            (Ok(entries), Some(python), _) => {
                read += 1;
                &json!(entries) == python
            }
            (Err(Failure::Widget(why)), None, Some(python)) => python == why,
            (Err(_), None, None) => true,
            _ => false,
        };
        if !same {
            differing.push(format!("{name}: python {case}, here {ours:?}"));
        }
    }
    assert!(read > 100, "{read}");
    assert!(differing.is_empty(), "{}", differing.join("\n"));
}

#[test]
fn a_hostile_feed_is_read_in_near_linear_time() {
    let namespaces: String = (0..12)
        .map(|index| format!(" xmlns:p{index}=\"urn:p{index}\""))
        .collect();
    let references = "&nbsp;".repeat(100_000);
    let feed = format!(
        "<rss{namespaces}><channel><title>T</title><item><title>a{references}</title><link>https://x.example/</link></item></channel></rss>"
    );
    let started = std::time::Instant::now();
    let entries = parse_feed(feed.as_bytes()).expect("read, as lxml reads it");
    assert_eq!(entries[0]["link"], "https://x.example/");
    let attributes: String = (0..30_000)
        .map(|index| format!(" a{index}=\"{index}\" a{index}=\"x\""))
        .collect();
    let feed = format!("<rss><channel{attributes}><title>T</title></channel></rss>");
    assert_eq!(parse_feed(feed.as_bytes()).expect("read").len(), 0);
    // Entities expanding to a billion laughs, in text, in an attribute, and as parameter
    // entities; and a 2 KB entity referenced 3,000 times, which libxml2 halts at the 485th.
    let laughs: String = (1..10)
        .map(|level| {
            let previous = format!("&l{};", level - 1).repeat(10);
            format!("<!ENTITY l{level} \"{previous}\">")
        })
        .collect();
    let laughs = format!("<!DOCTYPE rss [<!ENTITY l0 \"lol\">{laughs}]>");
    let items = "<item><title>i</title><link>https://x.example/</link></item>";
    let feed = format!("{laughs}<rss><channel><title>T &l9;</title>{items}</channel></rss>");
    assert_eq!(parse_feed(feed.as_bytes()).expect("read").len(), 0);
    let feed = format!("{laughs}<rss v=\"&l9;\"><channel><title>T</title>{items}</channel></rss>");
    assert!(parse_feed(feed.as_bytes()).is_err());
    let parameters: String = (1..8)
        .map(|level| {
            let previous = format!("&#37;p{};", level - 1).repeat(10);
            format!("<!ENTITY % p{level} \"{previous}\">")
        })
        .collect();
    let feed = format!(
        "<!DOCTYPE rss [<!ENTITY % p0 \"&#60;!ENTITY d 'x'>\">{parameters} %p7;]><rss><channel><title>T</title>{items}</channel></rss>"
    );
    assert!(parse_feed(feed.as_bytes()).is_err());
    let big = "x".repeat(2048);
    let titles: String = (0..3000)
        .map(|index| format!("<item><title>&b;{index}</title></item>"))
        .collect();
    let feed = format!(
        "<!DOCTYPE rss [<!ENTITY b \"{big}\">]><rss><channel><title>T</title>{titles}</channel></rss>"
    );
    assert_eq!(parse_feed(feed.as_bytes()).expect("read").len(), 484);
    assert!(
        started.elapsed() < std::time::Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
}

#[test]
fn a_time_without_an_offset_is_taken_in_the_zone_given() {
    let zone = TimeZone::get("America/New_York").expect("a zone");
    assert_eq!(
        instant_in("2026-07-01T12:00:00", zone.clone()).map(|instant| instant.as_second()),
        Some(1_782_921_600)
    );
    assert_eq!(
        instant_in("2026-07-01T12:00:00+00:00", zone).map(|instant| instant.as_second()),
        Some(1_782_907_200)
    );
}

/// What `from_iso` reads `text` as: `N` and the wall's microseconds since the epoch for a naive
/// time, `A` and the instant's for an aware one, `-` for a refusal.
fn iso_reading(text: &str) -> String {
    match from_iso(text) {
        None => "-".into(),
        Some((wall, offset)) => {
            let micros = |instant: Timestamp| instant.as_microsecond().to_string();
            let utc = TimeZone::UTC
                .to_timestamp(wall)
                .expect("a wall time in range");
            match offset {
                None => format!("N {}", micros(utc)),
                Some(seconds) => format!(
                    "A {}",
                    micros(utc - SignedDuration::from_secs(i64::from(seconds)))
                ),
            }
        }
    }
}

const ISO_TIMES: &[(&str, &str)] = &[
    ("2024-W01", "N 1704067200000000"),
    ("2024W012", "N 1704153600000000"),
    ("2024-W01-2T10", "N 1704189600000000"),
    ("2024-032", "-"),
    ("2024-01-02T24:00", "N 1704240000000000"),
    ("2024-12-31T24:00:00Z", "A 1735689600000000"),
    ("2024-01-02T24:00:01", "-"),
    ("2024-01-02 10:30:00.5+0130", "A 1704186000500000"),
    ("2024-01-02T10:30:00+01:30:15.5", "A 1704185984500000"),
    ("2024-01-02T10:30:00,123456789", "N 1704191400123456"),
    ("20240102T103000Z", "A 1704191400000000"),
    ("2024-01-02é10:30", "N 1704191400000000"),
    ("2024-01-02T10:30:00+24:00", "-"),
    ("2024-01-02T10:30:00Z+01", "-"),
    ("2024-01-02T10:30:00.", "-"),
    ("2024-01-02T10:30:00.Z", "-"),
    ("20240102T103000,-0530", "-"),
    ("2024-01-02T10:30.Z", "-"),
    ("2024-01", "-"),
];

#[test]
fn iso_times_are_read_as_python_3_14_10_reads_them() {
    for (text, reading) in ISO_TIMES {
        assert_eq!(iso_reading(text), *reading, "{text}");
    }
}

/// Mutations of ISO times read as the `python3` the tests run reads them, where it is 3.14.10 or
/// later (the docker-sealskin image's Python).
#[test]
fn mutated_iso_times_are_read_as_python_reads_them() {
    const SEEDS: [&str; 8] = [
        "2024-01-02T10:30:00.123456+01:30",
        "20240102T103000,5-0530",
        "2024-W52-7 23:59:59Z",
        "2020W537T24:00",
        "2024-02-29T12:00:00+05:45:30.25",
        "2024-12-31T24:00:00Z",
        "1999-W01",
        "0001-01-01T00:00:00+00:00",
    ];
    const ALPHABET: &[char] = &[
        '0', '1', '2', '3', '5', '9', '-', ':', '+', '.', ',', 'T', 'W', 'Z', ' ', 'é',
    ];
    let mut state: u64 = 0x5EA1_5C1A;
    let mut next = |bound: usize| {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        usize::try_from(state >> 33).expect("31 bits") % bound
    };
    let mut cases: Vec<String> = ISO_TIMES
        .iter()
        .map(|(text, _)| (*text).to_owned())
        .collect();
    for round in 0..12_000 {
        let mut text: Vec<char> = SEEDS[round % SEEDS.len()].chars().collect();
        for _ in 0..=next(3) {
            let at = next(text.len() + 1);
            match next(3) {
                0 if at < text.len() => {
                    text.remove(at);
                }
                1 if at < text.len() => text[at] = ALPHABET[next(ALPHABET.len())],
                _ => text.insert(at, ALPHABET[next(ALPHABET.len())]),
            }
        }
        cases.push(text.into_iter().collect());
    }
    let script = "import datetime, json, sys\n\
        if sys.version_info < (3, 14, 10): sys.exit()\n\
        epoch = datetime.datetime(1970, 1, 1)\n\
        us = datetime.timedelta(microseconds=1)\n\
        for text in json.load(sys.stdin):\n\
        \x20   try: when = datetime.datetime.fromisoformat(text)\n\
        \x20   except ValueError: print('-'); continue\n\
        \x20   if when.tzinfo is None: print('N', (when - epoch) // us)\n\
        \x20   else: print('A', (when - epoch.replace(tzinfo=datetime.timezone.utc)) // us)\n";
    let python = std::env::var("SEALSKIN_TEST_PYTHON").unwrap_or_else(|_| "python3".into());
    let Ok(mut child) = std::process::Command::new(python)
        .args(["-c", script])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
    else {
        return;
    };
    if let Some(mut stdin) = child.stdin.take() {
        use std::io::Write as _;
        // An older Python exits before it reads them.
        let _ = stdin.write_all(json!(cases).to_string().as_bytes());
    }
    let output = child.wait_with_output().expect("python3 ran");
    let expected = String::from_utf8_lossy(&output.stdout);
    if expected.is_empty() {
        eprintln!("This python3 is older than 3.14.10; nothing compared.");
        return;
    }
    let differing: Vec<String> = cases
        .iter()
        .zip(expected.lines())
        .filter(|(text, python)| iso_reading(text) != *python)
        .map(|(text, python)| format!("{text:?}: python {python}, here {}", iso_reading(text)))
        .collect();
    assert_eq!(expected.lines().count(), cases.len());
    assert!(differing.is_empty(), "{}", differing.join("\n"));
}
