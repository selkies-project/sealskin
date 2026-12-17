// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Syncing a catalog: the Python server's `test_prootapps.py`'s registry and sync cases, against a
//! stand-in remote and registry on a loopback port.

use std::sync::Mutex;

use super::*;

/// A request a stand-in got: its path and `Authorization`.
type Seen = Arc<Mutex<Vec<(String, Option<String>)>>>;
/// An answer: status, headers, body.
type Reply = (u16, Vec<(&'static str, String)>, Vec<u8>);

/// A stand-in on a loopback port answering each request with `answer(host, path, authorization)`.
async fn stand(
    answer: impl Fn(&str, &str, Option<&str>) -> Reply + Send + Sync + 'static,
) -> (String, Seen) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a port");
    let host = listener.local_addr().expect("an address").to_string();
    let seen: Seen = Arc::default();
    let (noted, named, answer) = (seen.clone(), host.clone(), Arc::new(answer));
    let router = axum::Router::new().fallback(move |request: axum::extract::Request| {
        let (noted, named, answer) = (noted.clone(), named.clone(), answer.clone());
        async move {
            let path = request.uri().path().to_owned();
            let authorization = request
                .headers()
                .get("authorization")
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned);
            noted
                .lock()
                .expect("the notes")
                .push((path.clone(), authorization.clone()));
            let (status, headers, body) = answer(&named, &path, authorization.as_deref());
            let mut response = axum::response::Response::builder().status(status);
            for (name, value) in headers {
                response = response.header(name, value);
            }
            response
                .body(axum::body::Body::from(body))
                .expect("a response")
        }
    });
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    (host, seen)
}

fn json_reply(value: &Value) -> Reply {
    (200, vec![], serde_json::to_vec(value).expect("JSON"))
}

fn digest_of(bytes: &[u8]) -> String {
    let hash = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, bytes);
    let hex: String = hash
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("sha256:{hex}")
}

fn called(seen: &Seen, path: &str, authorization: Option<&str>) -> bool {
    seen.lock()
        .expect("the notes")
        .iter()
        .any(|(at, sent)| at == path && sent.as_deref() == authorization)
}

#[tokio::test]
async fn the_registry_client_signs_in_as_the_challenge_asks() {
    let layer = json!({ "layers": [{ "digest": format!("sha256:{}", "c".repeat(64)) }] });
    let listed = layer.clone();
    let (bearer, bearer_seen) = stand(move |host, path, authorization| {
        if path == "/token" {
            return json_reply(&json!({ "token": "tok" }));
        }
        if authorization != Some("Bearer tok") {
            let challenge = format!(
                r#"Bearer realm="http://{host}/token",service="r",scope="repository:x/y:pull""#
            );
            return (401, vec![("WWW-Authenticate", challenge)], Vec::new());
        }
        json_reply(&listed)
    })
    .await;
    let (basic, basic_seen) = stand(move |_, _, authorization| {
        if authorization != Some("Basic dTpw") {
            return (
                401,
                vec![("WWW-Authenticate", r#"Basic realm="Registry""#.to_owned())],
                Vec::new(),
            );
        }
        json_reply(&layer)
    })
    .await;
    let pair = ("u".to_owned(), "p".to_owned());
    let auths: Auths = [(bearer.clone(), pair.clone()), (basic.clone(), pair)].into();
    let expected = format!("sha256:{}", "c".repeat(64));
    for (image, auths) in [
        (format!("{bearer}/x/y:app"), &auths),
        (format!("{basic}/x/y:app"), &auths),
        (format!("{bearer}/x/y:app"), &Auths::new()),
    ] {
        let digest = Registry::new(&image, auths).layer_digest("amd64").await;
        assert_eq!(digest.as_deref(), Ok(expected.as_str()), "{image}");
    }
    assert!(called(&bearer_seen, "/token", Some("Basic dTpw")));
    assert!(called(
        &basic_seen,
        "/v2/x/y/manifests/app",
        Some("Basic dTpw")
    ));
    assert!(called(&bearer_seen, "/token", None));
}

#[tokio::test]
async fn the_category_a_remote_lists_reaches_the_catalog_metadata() {
    let directory = tempfile::tempdir().expect("a directory");
    let app = crate::api::tests::start_with(directory.path(), &[]);
    let raw = b"include:\n  - name: gimp\n    full_name: GIMP\n    arch: linux/amd64\n    category: Creative\n    description: paint\n  - name: vim\n    full_name: Vim\n    arch: linux/amd64\n    description: edit\n";
    let apps = super::super::parse_metadata(raw, "linuxserver/proot-apps").expect("apps");
    let categories: Vec<&Value> = apps.iter().map(|listed| &listed["category"]).collect();
    assert_eq!(categories, [&json!("Creative"), &json!("")]);
    let folder = directory.path().join("cat-categories");
    write_metadata(&app, &folder, &apps, &mut Map::new())
        .await
        .expect("written");
    let written =
        crate::persistence::read_yaml(&folder.join("metadata/metadata.yml")).expect("the metadata");
    assert_eq!(written["include"][0]["category"], "Creative");
    assert!(written["include"][1].get("category").is_none());
    assert_eq!(written["include"][0]["name"], "gimp");
}

#[tokio::test]
async fn a_sync_writes_the_folder_proot_apps_reads() {
    let arch = node_arch();
    let firefox = b"firefox's layer".to_vec();
    let gimp = b"gimp's layer".to_vec();
    let (firefox_digest, gimp_digest) = (digest_of(&firefox), digest_of(&gimp));
    let platform_manifest = format!("sha256:{}", "e".repeat(64));
    let answers = {
        let (firefox_digest, gimp_digest) = (firefox_digest.clone(), gimp_digest.clone());
        let platform_manifest = platform_manifest.clone();
        move |host: &str, path: &str, authorization: Option<&str>| -> Reply {
            let text = |body: &str| (200, vec![], body.as_bytes().to_vec());
            match path {
                "/main/metadata/metadata.yml" => text(&format!(
                    "include:\n  - name: firefox\n    full_name: Firefox\n    arch: linux/{arch},linux/s390x\n    icon: firefox.svg\n  - name: armonly\n    full_name: Arm\n    arch: linux/s390x\n"
                )),
                "/other/metadata/metadata.yml" => text(&format!(
                    "include:\n  - name: gimp\n    full_name: GIMP\n    arch: linux/{arch}\n    icon: gimp.svg\n    category: Creative\n"
                )),
                "/main/metadata/img/firefox.svg" => text("<svg/>"),
                "/other/metadata/img/gimp.svg" => text("<svg g/>"),
                "/token" => json_reply(&json!({ "access_token": "t" })),
                "/v2/main/apps/manifests/firefox" => json_reply(&json!({ "manifests": [
                    { "digest": "sha256:attestation", "annotations": { "vnd.docker.reference.type": "attestation-manifest" } },
                    { "digest": platform_manifest, "platform": { "architecture": arch } },
                    { "digest": "sha256:other", "platform": { "architecture": "s390x" } },
                ] })),
                found if found == format!("/v2/main/apps/manifests/{platform_manifest}") => {
                    json_reply(&json!({ "layers": [{ "digest": firefox_digest }] }))
                }
                "/v2/other/apps/manifests/gimp" => {
                    json_reply(&json!({ "layers": [{ "digest": gimp_digest }] }))
                }
                found if found == format!("/v2/main/apps/blobs/{firefox_digest}") => {
                    if authorization == Some("Bearer t") {
                        (200, vec![], b"firefox's layer".to_vec())
                    } else {
                        let challenge = format!(r#"Bearer realm="http://{host}/token""#);
                        (401, vec![("WWW-Authenticate", challenge)], Vec::new())
                    }
                }
                found if found == format!("/v2/other/apps/blobs/{gimp_digest}") => {
                    (200, vec![], b"gimp's layer".to_vec())
                }
                _ => (404, vec![], Vec::new()),
            }
        }
    };
    let (host, seen) = stand(answers).await;
    let main = format!("http://{host}/main {host}/main/apps");
    let other = format!("http://{host}/other {host}/other/apps");
    let directory = tempfile::tempdir().expect("a directory");
    let app = crate::api::tests::start_with(directory.path(), &[("proot_apps_remote", &main)]);
    let catalog = |revision: i64, picked: &[(&str, &str)]| {
        let apps: Vec<Value> = picked
            .iter()
            .map(|(remote, name)| json!({ "remote": remote, "name": name }))
            .collect();
        super::super::model(
            json!({ "id": "cat1", "name": "Office", "apps": apps, "revision": revision })
                .as_object()
                .expect("an object"),
        )
        .expect("a catalog")
    };
    let folder = Path::new(&app.settings.proot_apps_path).join("cat1");
    let stale = folder.join(format!(
        "{}_old",
        image_folder(&format!("{host}/main/apps"))
    ));
    std::fs::create_dir_all(&stale).expect("a stale folder");
    let three = [
        (main.as_str(), "firefox"),
        (other.as_str(), "gimp"),
        (main.as_str(), "armonly"),
    ];
    app.proot.put(catalog(1, &three)).expect("kept");
    sync(&app, "cat1").await;

    let host_folder = image_folder(&host);
    let firefox_dir = folder.join(format!("{host_folder}_main_apps_firefox"));
    let gimp_dir = folder.join(format!("{host_folder}_other_apps_gimp"));
    assert_eq!(
        std::fs::read_to_string(firefox_dir.join("SHALAYER")).expect("SHALAYER"),
        format!("{firefox_digest}\n")
    );
    assert_eq!(
        std::fs::read(firefox_dir.join("app.tar.gz")).expect("a package"),
        firefox
    );
    assert_eq!(
        std::fs::read(gimp_dir.join("app.tar.gz")).expect("a package"),
        gimp
    );
    assert!(!stale.exists());
    let status = app.proot.status_of("cat1");
    assert_eq!(status["state"], "ready", "{status:?}");
    assert_eq!(status["synced_revision"], 1);
    assert_eq!(
        status["present"][format!("{host_folder}_main_apps_armonly")]["skipped"],
        format!("not built for {arch}")
    );
    assert_eq!(
        status["present"][format!("{host_folder}_other_apps_gimp")]["size"],
        12
    );
    let metadata =
        crate::persistence::read_yaml(&folder.join("metadata/metadata.yml")).expect("metadata");
    let names: Vec<&Value> = metadata["include"]
        .as_array()
        .expect("a list")
        .iter()
        .map(|entry| &entry["name"])
        .collect();
    assert_eq!(
        names,
        [
            &json!("firefox"),
            &json!(format!("{host}/other/apps:gimp")),
            &json!("armonly")
        ]
    );
    assert_eq!(metadata["include"][1]["category"], "Creative");
    let gimp_icon = format!("{host_folder}_other_apps_gimp.svg");
    assert_eq!(metadata["include"][1]["icon"], gimp_icon.as_str());
    assert!(folder.join("metadata/img/firefox.svg").exists());
    assert!(folder.join("metadata/img").join(&gimp_icon).exists());
    assert!(called(&seen, "/token", None));
    let blob = format!("/v2/main/apps/blobs/{firefox_digest}");
    assert!(called(&seen, &blob, Some("Bearer t")));
    let kept = crate::persistence::read_yaml(
        &Path::new(&app.settings.node_state_path).join("proot-apps/cat1.yml"),
    )
    .expect("the sync state");
    assert_eq!(kept["state"], "ready");

    // A second sync with the same digests fetches nothing and keeps the packages.
    let blobs = |seen: &Seen| {
        seen.lock()
            .expect("the notes")
            .iter()
            .filter(|(path, _)| path.contains("/blobs/"))
            .count()
    };
    let fetched = blobs(&seen);
    app.proot.put(catalog(2, &three)).expect("kept");
    sync(&app, "cat1").await;
    assert_eq!(blobs(&seen), fetched);
    assert_eq!(app.proot.status_of("cat1")["state"], "ready");
    assert!(gimp_dir.join("app.tar.gz").exists());

    // An app no remote lists fails the sync; an app no longer picked loses its folder.
    app.proot
        .put(catalog(
            3,
            &[(main.as_str(), "firefox"), (main.as_str(), "gone")],
        ))
        .expect("kept");
    sync(&app, "cat1").await;
    let status = app.proot.status_of("cat1");
    assert_eq!(status["state"], "error");
    let message = status["message"].as_str().expect("a message");
    assert!(
        message.starts_with("not listed by their remote: gone; gone: "),
        "{message}"
    );
    assert!(message.contains("is not on"), "{message}");
    assert!(!gimp_dir.exists());
    assert!(firefox_dir.join("app.tar.gz").exists());
    assert_eq!(status["synced_revision"], 3);
}
