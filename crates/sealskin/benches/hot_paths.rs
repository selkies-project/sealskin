// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What the server does on every API call and every file it names, on the inputs of the Python
//! server's `server/benchmarks/test_hot_paths.py`: a request envelope opened, an answer sealed,
//! a credential compared in constant time, a home's path joined under the storage, a user
//! record read from its file, and a legacy app template brought to the current settings. Each
//! path is checked to succeed once before it is timed.

use criterion::{Criterion, criterion_group, criterion_main};
use sealskin::{config_store, e2ee, fsutil, users};
use serde_json::{Map, Value, json};
use std::hint::black_box;

const KEY: [u8; 32] = {
    let mut key = [0; 32];
    let mut index = 0;
    while index < 32 {
        #[expect(clippy::cast_possible_truncation, reason = "below 32")]
        {
            key[index] = index as u8;
        }
        index += 1;
    }
    key
};

/// A launch request as the web UI sends it, about the size of the common ones.
fn launch() -> Value {
    let env: Map<String, Value> = (0..16)
        .map(|index| (format!("VAR_{index}"), json!("x".repeat(24))))
        .collect();
    json!({
        "application_id": "firefox",
        "home_name": "work",
        "language": "en_US.UTF-8",
        "launch_in_background": false,
        "selected_gpu": null,
        "env": env,
        "url": format!("https://example.com/{}", "a".repeat(120)),
    })
}

/// An answer of an app list's size: forty applications with their settings.
fn apps() -> Vec<u8> {
    let apps: Vec<Value> = (0..40)
        .map(|index| {
            json!({
                "id": format!("app-{index}"),
                "name": format!("Application {index}"),
                "image": format!("ghcr.io/example/app-{index}:latest"),
                "logo": format!("/logos/app-{index}.png"),
                "settings": { "gpu": true, "persistent": index % 2 == 0, "env": { "A": "1", "B": "2" } },
            })
        })
        .collect();
    serde_json::to_vec(&apps).expect("JSON")
}

fn open_envelope(body: &[u8]) -> Value {
    let envelope: e2ee::Envelope = serde_json::from_slice(body).expect("an envelope");
    let plain = e2ee::open(&KEY, &envelope).expect("opened");
    serde_json::from_slice(&plain).expect("JSON")
}

fn bench(criterion: &mut Criterion) {
    let request = launch();
    let sealed = e2ee::seal(&KEY, &serde_json::to_vec(&request).expect("JSON")).expect("sealed");
    let body = serde_json::to_vec(&sealed).expect("JSON");
    assert_eq!(open_envelope(&body), request);
    criterion.bench_function("open a request envelope", |bencher| {
        bencher.iter(|| open_envelope(black_box(&body)));
    });

    let answer = apps();
    let first = e2ee::seal(&KEY, &answer).expect("sealed");
    assert_eq!(e2ee::open(&KEY, &first).expect("opened"), answer);
    criterion.bench_function("seal an answer", |bencher| {
        bencher.iter(|| {
            let envelope = e2ee::seal(&KEY, black_box(&answer)).expect("sealed");
            serde_json::to_vec(&envelope).expect("JSON")
        });
    });

    let token = "t".repeat(43);
    let matches = |given: &str, expected: &str| {
        aws_lc_rs::constant_time::verify_slices_are_equal(given.as_bytes(), expected.as_bytes())
            .is_ok()
    };
    assert!(matches(&token, &token));
    criterion.bench_function("compare a credential", |bencher| {
        bencher.iter(|| matches(black_box(&token), black_box(&token)));
    });

    let root = std::env::temp_dir().join(format!("sealskin-bench-{}", std::process::id()));
    let storage = root.join("storage");
    std::fs::create_dir_all(&storage).expect("a directory");
    let real = storage.canonicalize().expect("the storage");
    assert_eq!(
        fsutil::safe_join(&storage, &["alice", "work"]),
        Some(real.join("alice").join("work"))
    );
    criterion.bench_function("join a home path", |bencher| {
        bencher.iter(|| fsutil::safe_join(black_box(&storage), &["alice", "work"]));
    });

    let settings = json!({ "active": true, "groups": ["staff", "gpu"], "persistent_storage": true, "storage_limit": 50 });
    let pem = format!(
        "-----BEGIN PUBLIC KEY-----\n{}\n-----END PUBLIC KEY-----",
        "A".repeat(64)
    );
    let file = root.join("alice");
    std::fs::write(
        &file,
        users::render_user_file(&pem, settings.as_object().expect("a map")),
    )
    .expect("written");
    let read = |path: &std::path::Path| {
        users::parse_user_file(&std::fs::read_to_string(path).expect("read")).expect("parsed")
    };
    let (parsed, key) = read(&file);
    assert!(parsed["groups"] == json!(["staff", "gpu"]) && key.starts_with("-----BEGIN"));
    criterion.bench_function("read a user record", |bencher| {
        bencher.iter(|| read(black_box(&file)));
    });

    let mut legacy: Map<String, Value> = [
        ("SELKIES_IS_MANUAL_RESOLUTION_MODE", "true"),
        ("SELKIES_H264_CRF", "25"),
        ("SELKIES_H264_FULLCOLOR", "false"),
        ("SELKIES_H264_STREAMING_MODE", "true"),
        ("SELKIES_H264_PAINTOVER_CRF", "18"),
        ("SELKIES_CLIPBOARD_ENABLED", "true"),
        ("SELKIES_CLIPBOARD_IN_ENABLED", "true"),
        ("SELKIES_CLIPBOARD_OUT_ENABLED", "false"),
        ("DASHBOARD", "selkies-dashboard-wish"),
        ("SELKIES_ENCODER", "x264enc,x264enc-striped,jpeg"),
    ]
    .into_iter()
    .map(|(name, value)| (name.to_owned(), json!(value)))
    .collect();
    for index in 0..12 {
        legacy.insert(format!("SELKIES_OTHER_{index}"), json!(index.to_string()));
    }
    let migrated = config_store::migrate_legacy_template_settings(&legacy);
    assert!(migrated["SELKIES_VIDEO_CRF"] == "25" && migrated["SELKIES_ENABLE_CLIPBOARD"] == "in");
    assert!(
        migrated.contains_key("SELKIES_UI_LAYOUT") && migrated["SELKIES_ENCODER"] == "h264enc,jpeg"
    );
    criterion.bench_function("bring a template up to date", |bencher| {
        bencher.iter(|| config_store::migrate_legacy_template_settings(black_box(&legacy)));
    });
    let _ = std::fs::remove_dir_all(&root);
}

criterion_group!(benches, bench);
criterion_main!(benches);
