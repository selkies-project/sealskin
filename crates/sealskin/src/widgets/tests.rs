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
    for (kind, config) in [
        ("feed", json!({"urls": ["file:///etc/passwd"]})),
        ("embed", json!({"url": "javascript:alert(1)"})),
        ("weather", json!({"latitude": 200, "longitude": 0})),
        ("nope", json!({})),
        ("clock", json!({"timezone": "Mars/Base"})),
    ] {
        assert!(validate(kind, &config).is_err(), "{kind} {config}");
    }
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

/// The head of every request a stand-in got.
type Heads = Arc<Mutex<Vec<String>>>;

/// A stand-in on a loopback port answering each request's path with `answer`.
async fn stand(answer: impl Fn(&str) -> (u16, Value) + Send + Sync + 'static) -> (u16, Heads) {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a port");
    let port = socket.local_addr().expect("an address").port();
    let heads: Heads = Arc::default();
    let noted = Arc::clone(&heads);
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = socket.accept().await {
            let mut request = vec![0u8; 8192];
            let read = stream.read(&mut request).await.unwrap_or_default();
            let head = String::from_utf8_lossy(&request[..read]).into_owned();
            let path = head
                .split_whitespace()
                .nth(1)
                .unwrap_or_default()
                .to_owned();
            noted.lock().expect("the heads").push(head);
            let (status, body) = answer(&path);
            let body = body.to_string();
            let reply = format!(
                "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(reply.as_bytes()).await;
        }
    });
    (port, heads)
}

fn sources_at(weather: String, stocks: String, secrets: String) -> Sources {
    Sources {
        weather,
        stocks,
        geocoding: String::new(),
        secrets,
    }
}

#[tokio::test]
async fn an_api_widget_fills_its_secret_on_the_node_and_shows_mapped_values() {
    let folder = tempfile::tempdir().expect("a directory");
    std::fs::write(folder.path().join("TOKEN"), "s3cret\n").expect("written");
    let secrets = folder.path().to_string_lossy().into_owned();
    let environment = ["SEALSKIN_WIDGET_SECRET_OTHER", "PATH"].map(std::ffi::OsString::from);
    assert_eq!(
        secret_names_among(environment.into_iter(), &secrets),
        ["OTHER", "TOKEN"]
    );
    let (port, heads) = stand(|_| {
        (
            200,
            json!({"queue": {"size": 3}, "state": "ok", "items": [{"n": "a", "v": 1}, {"n": "b", "v": 2}]}),
        )
    })
    .await;
    let sources = sources_at(String::new(), String::new(), secrets);
    let cache = Cache::default();
    let url = format!("http://127.0.0.1:{port}/api");
    let config = validate(
        "api",
        &json!({"url": url, "headers": {"X-Api-Key": "{{secret.TOKEN}}"}, "mappings": [
            {"field": "queue.size", "label": "Queued", "format": "number"}, {"field": "state"},
        ]}),
    )
    .expect("taken");
    let answer = cache.data(&sources, "api", &config, 0, false, false).await;
    let head = heads.lock().expect("the heads")[0].to_lowercase();
    assert!(head.contains("x-api-key: s3cret\r\n"), "{head}");
    assert!(!answer.to_string().contains("s3cret"));
    let fields: Vec<Value> = answer["data"]["fields"]
        .as_array()
        .expect("fields")
        .iter()
        .map(|field| json!([field["label"], field["value"]]))
        .collect();
    assert_eq!(fields, [json!(["Queued", 3]), json!(["state", "ok"])]);
    cache.data(&sources, "api", &config, 0, false, false).await;
    assert_eq!(heads.lock().expect("the heads").len(), 1);
    let rows = validate(
        "api",
        &json!({"url": url, "display": "dynamic-list", "mappings": {"items": "items", "name": "n", "label": "v", "limit": 1}}),
    )
    .expect("taken");
    assert_eq!(
        cache.data(&sources, "api", &rows, 0, false, false).await["data"]["rows"],
        json!([{"name": "a", "value": 1, "link": ""}])
    );
    let missing = validate(
        "api",
        &json!({"url": format!("http://127.0.0.1:{port}/{{{{secret.ABSENT}}}}")}),
    )
    .expect("taken");
    let failed = cache.data(&sources, "api", &missing, 0, false, false).await;
    assert_eq!(failed["ok"], false);
    assert!(
        failed["error"]
            .as_str()
            .is_some_and(|error| error.contains("ABSENT")),
        "{failed}"
    );
}

#[tokio::test]
async fn stocks_give_each_symbols_price_change_and_closes() {
    let (port, heads) = stand(|path| {
        if path.contains("NOPE") {
            return (404, json!({"chart": {"result": null}}));
        }
        (
            200,
            json!({"chart": {"result": [{"meta": {"shortName": "Apple <b>", "currency": "USD", "regularMarketPrice": 110.0}, "indicators": {"quote": [{"close": [90.0, null, 100.0, 109.999_992_37]}]}}]}}),
        )
    })
    .await;
    let config = validate(
        "stocks",
        &json!({"symbols": [" aapl ", "^gspc", "AAPL", "nope"]}),
    )
    .expect("taken");
    assert_eq!(
        Value::Object(config.clone()),
        json!({"symbols": ["AAPL", "^GSPC", "NOPE"]})
    );
    let sources = sources_at(
        String::new(),
        format!("http://127.0.0.1:{port}/{{symbol}}"),
        String::new(),
    );
    let quotes = Cache::default()
        .data(&sources, "stocks", &config, 0, false, false)
        .await["data"]["quotes"]
        .clone();
    let mut first = quotes[0].clone();
    first["points"] = json!(0);
    assert_eq!(
        first,
        json!({"symbol": "AAPL", "ok": true, "name": "Apple <b>", "currency": "USD", "price": 110.0, "change": 10.0, "percent": 10.0, "points": 0})
    );
    // The source's closes are single precision.
    assert_eq!(quotes[0]["points"], json!([90.0, 100.0, 110.0]));
    assert_eq!(quotes[2], json!({"symbol": "NOPE", "ok": false}));
    for head in heads.lock().expect("the heads").iter() {
        let path = head.split_whitespace().nth(1).unwrap_or_default();
        if !path.contains("NOPE") {
            assert!(
                (path.starts_with("/AAPL?") || path.starts_with("/%5EGSPC?"))
                    && path.contains("range=1mo"),
                "{path}"
            );
        }
    }
    for symbols in [
        json!([]),
        json!(["AAPL/../x"]),
        json!(["a b"]),
        json!(["x".repeat(20)]),
    ] {
        assert!(
            validate("stocks", &json!({"symbols": symbols})).is_err(),
            "{symbols}"
        );
    }
    assert_eq!(
        validate(
            "calendar",
            &json!({"urls": ["webcal://example.org/cal.ics"]})
        )
        .expect("taken")["urls"],
        json!(["https://example.org/cal.ics"])
    );
}

#[tokio::test]
async fn weather_gives_now_the_coming_hours_and_the_coming_days() {
    let (port, heads) = stand(|_| {
        (
            200,
            json!({
                "current": {"temperature_2m": 11.8, "apparent_temperature": 9.3, "relative_humidity_2m": 80, "weather_code": 61, "wind_speed_10m": 14.4, "is_day": 0},
                "hourly": {"time": ["2026-11-14T11:00", "2026-11-14T12:00"], "temperature_2m": [11.5, 12.0], "weather_code": [61, 3], "precipitation_probability": [13, null], "is_day": [1, 0]},
                "daily": {"time": ["2026-11-14"], "weather_code": [61], "temperature_2m_max": [12.7], "temperature_2m_min": [8.1], "precipitation_probability_max": [91], "sunrise": ["2026-11-14T07:13"], "sunset": ["2026-11-14T16:33"]},
            }),
        )
    })
    .await;
    let sources = sources_at(
        format!("http://127.0.0.1:{port}/v1/forecast"),
        String::new(),
        String::new(),
    );
    let config = validate(
        "weather",
        &json!({"latitude": 47.6, "longitude": -122.33, "label": "Seattle", "units": "imperial"}),
    )
    .expect("taken");
    let shown = Cache::default()
        .data(&sources, "weather", &config, 0, false, false)
        .await["data"]
        .clone();
    let head = heads.lock().expect("the heads")[0].clone();
    let target = head.split_whitespace().nth(1).unwrap_or_default();
    assert!(
        target.starts_with("/v1/forecast?")
            && target.contains("forecast_hours=24")
            && target.contains("temperature_unit=fahrenheit"),
        "{target}"
    );
    assert!(
        crate::settings::Settings::read(|_| None)
            .weather_url
            .starts_with("https://api.open-meteo.com/")
    );
    assert_eq!(
        json!([shown["temperature"], shown["day"], shown["label"]]),
        json!([11.8, false, "Seattle"])
    );
    assert_eq!(
        shown["hours"],
        json!([
            {"time": "2026-11-14T11:00", "temperature": 11.5, "code": 61, "rain": 13, "day": true},
            {"time": "2026-11-14T12:00", "temperature": 12.0, "code": 3, "rain": null, "day": false},
        ])
    );
    assert_eq!(
        shown["days"],
        json!([{"date": "2026-11-14", "code": 61, "max": 12.7, "min": 8.1, "rain": 91, "sunrise": "2026-11-14T07:13", "sunset": "2026-11-14T16:33"}])
    );
    let (port, _) = stand(|_| (200, json!({"current": "?", "hourly": [], "daily": null}))).await;
    let broken = sources_at(
        format!("http://127.0.0.1:{port}/v1/forecast"),
        String::new(),
        String::new(),
    );
    let plain = validate("weather", &json!({"latitude": 1, "longitude": 1})).expect("taken");
    assert_eq!(
        Cache::default()
            .data(&broken, "weather", &plain, 0, false, false)
            .await["data"]["hours"],
        json!([])
    );
}
