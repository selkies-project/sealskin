// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::*;

#[test]
fn values_are_picked_by_path_and_never_sent_as_structures() {
    let answer = json!({"a": {"b": [{"c": 5}, {"c": 7}]}});
    assert_eq!(pick(&answer, &json!("a.b.1.c")), json!(7));
    assert_eq!(pick(&answer, &json!({"a": {"b": "0"}})), json!({"c": 5}));
    assert_eq!(pick(&answer, &json!("a.missing.c")), Value::Null);
    assert_eq!(pick(&answer, &json!("a.b.9")), Value::Null);
    assert_eq!(pick(&answer, &json!("a.b.-1.c")), json!(7));
    let mapping = |value: Value| value.as_object().cloned().unwrap_or_default();
    assert_eq!(
        shown_value(&json!(5), &mapping(json!({"scale": 0.5}))),
        json!(2.5)
    );
    let remap = mapping(
        json!({"remap": [{"value": "up", "to": "Online"}, {"any": true, "to": "Offline"}]}),
    );
    assert_eq!(shown_value(&json!("up"), &remap), json!("Online"));
    assert_eq!(shown_value(&json!("down"), &remap), json!("Offline"));
    assert_eq!(
        shown_value(&json!([1, 2, 3]), &mapping(json!({"format": "size"}))),
        json!(3)
    );
    assert_eq!(
        shown_value(&json!({"load": 0.42, "x": "é"}), &Map::new()),
        json!("{\"load\": 0.42, \"x\": \"\\u00e9\"}")
    );
}

#[test]
fn a_configuration_is_held_to_its_type() {
    assert_eq!(
        Value::Object(
            validate("feed", &json!({"urls": [" https://example.org/rss "]})).expect("taken")
        ),
        json!({"urls": ["https://example.org/rss"], "limit": 8})
    );
    assert_eq!(
        validate(
            "api",
            &json!({"url": "https://x/{{secret.KEY}}", "requestBody": {"a": 1}})
        )
        .expect("taken")["body"],
        "{\"a\": 1}"
    );
    assert_eq!(
        validate(
            "calendar",
            &json!({"urls": ["webcal://example.org/cal.ics"]})
        )
        .expect("taken")["urls"],
        json!(["https://example.org/cal.ics"])
    );
    assert_eq!(
        validate(
            "stocks",
            &json!({"symbols": ["aapl", " ^gspc", "AAPL", "nope"]})
        )
        .expect("taken")["symbols"],
        json!(["AAPL", "^GSPC", "NOPE"])
    );
    for (kind, config, why) in [
        (
            "api",
            json!({"url": "https://x", "mappings": {"items": "x"}}),
            "mappings.list[Mapping]: Input should be a valid list",
        ),
        (
            "clock",
            json!([1]),
            "Input should be a valid dictionary or instance of ClockConfig",
        ),
        (
            "frame",
            json!({"html": "x", "source": {"url": "ftp://x"}}),
            "source.url: Value error, An address is http or https.",
        ),
        (
            "weather",
            json!({"latitude": 91, "longitude": 0}),
            "latitude: Input should be less than or equal to 90",
        ),
        (
            "monitor",
            json!({"sites": [{"name": "a", "url": "ftp://x"}]}),
            "sites.0.url: Value error, An address is http or https.",
        ),
        (
            "api",
            json!({"url": "https://x", "mappings": [{"field": 5}]}),
            "mappings.list[Mapping].0.field.str: Input should be a valid string",
        ),
        (
            "usage",
            json!({}),
            "A widget is one of: clock, notes, weather, stocks, feed, calendar, api, monitor, text, frame, embed.",
        ),
    ] {
        assert_eq!(
            validate(kind, &config),
            Err(why.to_owned()),
            "{kind} {config}"
        );
    }
    assert_eq!(
        Value::Object(validate("clock", &Value::Null).expect("taken")),
        json!({"timezone": "", "label": "", "seconds": false})
    );
    assert!(validate("clock", &json!({"timezone": "Mars/Olympus"})).is_err());
    assert!(validate("clock", &json!({"timezone": "europe/berlin"})).is_err());
    assert!(validate("clock", &json!({"timezone": "Europe/Berlin"})).is_ok());
}

#[test]
fn a_notice_is_kept_in_utc_and_refused_without_a_time() {
    let config = validate(
        "text",
        &json!({"text": "x", "starts": "2026-11-14T22:00", "ends": "2026-11-14 22:00:01.5+05:30"}),
    )
    .expect("taken");
    assert_eq!(config["starts"], "2026-11-14T22:00:00+00:00");
    assert_eq!(config["ends"], "2026-11-14T16:30:01.500000+00:00");
    assert!(validate("text", &json!({"text": "x", "starts": "next tuesday"})).is_err());
}

#[test]
fn a_homepage_customapi_definition_becomes_an_api_widget() {
    let pasted = "
- Media:
    - Sonarr:
        href: http://sonarr.lan
        widget:
          type: customapi
          url: http://sonarr.lan/api/v3/queue
          refreshInterval: 30000
          headers:
            X-Api-Key: \"{{secret.SONARR}}\"
          mappings:
            - field: totalRecords
              label: Queue
              format: number
";
    let made = from_homepage(pasted).expect("a widget");
    assert_eq!(made["refresh"], 30);
    assert_eq!(
        made["config"]["headers"],
        json!({"X-Api-Key": "{{secret.SONARR}}"})
    );
    assert_eq!(
        made["config"]["mappings"][0],
        json!({"field": "totalRecords", "label": "Queue", "format": "number", "prefix": "", "suffix": "", "remap": []})
    );
    for text in [
        "- just: a list",
        ": not yaml :",
        "widget: {type: customapi, url: 'ftp://x', mappings: []}",
    ] {
        assert!(from_homepage(text).is_err(), "{text}");
    }
}

#[tokio::test]
async fn a_notice_shows_between_its_times_and_a_secret_is_filled_from_the_node() {
    let folder = tempfile::tempdir().expect("a directory");
    std::fs::write(folder.path().join("TOKEN"), "s3cret\n").expect("written");
    std::fs::write(folder.path().join("bad name"), "x").expect("written");
    let sources = Sources {
        weather: String::new(),
        stocks: String::new(),
        geocoding: String::new(),
        secrets: folder.path().to_string_lossy().into_owned(),
    };
    assert!(secret_names(&sources.secrets).contains(&"TOKEN".to_owned()));
    assert_eq!(
        sources.fill("Bearer {{ secret.TOKEN }}").ok(),
        Some("Bearer s3cret".into())
    );
    assert!(
        matches!(sources.fill("{{secret.ABSENT}}"), Err(Failure::Widget(why)) if why == "This node holds no secret named ABSENT.")
    );
    let cache = Cache::default();
    let config = validate(
        "text",
        &json!({"text": "Patch window", "starts": "2020-01-01T10:00+02:00"}),
    )
    .expect("taken");
    assert_eq!(config["starts"], "2020-01-01T08:00:00+00:00");
    assert_eq!(
        cache.data(&sources, "text", &config, 0, false, false).await["data"]["active"],
        true
    );
    for window in [
        json!({"starts": "2999-01-01T00:00"}),
        json!({"ends": "2020-01-01T00:00"}),
    ] {
        let mut body = window.as_object().cloned().unwrap_or_default();
        body.insert("text".into(), json!("x"));
        let config = validate("text", &Value::Object(body)).expect("taken");
        assert_eq!(
            cache.data(&sources, "text", &config, 0, false, false).await["data"]["active"],
            false
        );
    }
}
