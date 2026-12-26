// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A remote store as the Python server's `test_store.py` holds it: S3 requests signed and
//! conditional, the mirror a node serves while the store is away, what `changed` reports, the
//! proof of conditional writes, and `persistence` routed to the store. A process of its own, since
//! the installed store is the process's.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use sealskin::settings::Settings;
use sealskin::store::{self, Failed, Mirrored, Remote, S3Store};
use serde_json::json;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

/// One request the stand-in bucket took: method, path, and headers.
type Seen = (String, String, BTreeMap<String, String>);

/// A stand-in S3 service that honors the conditional headers unless told to ignore them, and
/// drops every connection while it is down.
#[derive(Default)]
struct Bucket {
    objects: Mutex<BTreeMap<String, Vec<u8>>>,
    requests: Mutex<Vec<Seen>>,
    careless: bool,
    down: AtomicBool,
    /// Takes requests and answers none, as a connection lost after the request does.
    mute: AtomicBool,
    /// What another node writes to an object right after a `HEAD` of it.
    after_head: Mutex<Option<Vec<u8>>>,
    /// What other nodes write to an object just before each `PUT` of it, the last first.
    before_put: Mutex<Vec<Vec<u8>>>,
}

fn held<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Bucket {
    fn tag(data: &[u8]) -> String {
        format!("\"{}\"", data.len())
    }

    fn answer(
        &self,
        method: &str,
        target: &str,
        headers: &BTreeMap<String, String>,
        body: Vec<u8>,
    ) -> (u16, Vec<(String, String)>, Vec<u8>) {
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        let path = percent_encoding::percent_decode_str(path)
            .decode_utf8_lossy()
            .into_owned();
        if method == "GET" && path == "/bucket" {
            let prefix = query
                .split('&')
                .find_map(|pair| pair.strip_prefix("prefix="))
                .map(|prefix| {
                    percent_encoding::percent_decode_str(prefix)
                        .decode_utf8_lossy()
                        .into_owned()
                })
                .unwrap_or_default();
            let items: String = held(&self.objects)
                .iter()
                .filter(|(key, _)| key.starts_with(&prefix))
                .map(|(key, data)| {
                    format!(
                        "<Contents><Key>{key}</Key><ETag>&quot;{}&quot;</ETag></Contents>",
                        data.len()
                    )
                })
                .collect();
            let text = format!(
                "<ListBucketResult><IsTruncated>false</IsTruncated>{items}</ListBucketResult>"
            );
            return (200, Vec::new(), text.into_bytes());
        }
        let key = path.trim_start_matches("/bucket/").to_owned();
        let mut objects = held(&self.objects);
        if method == "PUT"
            && let Some(written) = held(&self.before_put).pop()
        {
            objects.insert(key.clone(), written);
        }
        let tag = objects.get(&key).map(|data| Self::tag(data));
        let condition = |name: &str| headers.get(name).filter(|_| !self.careless);
        if method == "PUT" {
            if condition("if-none-match").is_some_and(|value| value == "*") && tag.is_some()
                || condition("if-match").is_some_and(|value| Some(value) != tag.as_ref())
            {
                return (412, Vec::new(), Vec::new());
            }
            let tag = Self::tag(&body);
            objects.insert(key, body);
            return (200, vec![("etag".into(), tag)], Vec::new());
        }
        let Some(tag) = tag else {
            return (404, Vec::new(), Vec::new());
        };
        if method == "DELETE" {
            if condition("if-match").is_some_and(|value| *value != tag) {
                return (412, Vec::new(), Vec::new());
            }
            objects.remove(&key);
            return (204, Vec::new(), Vec::new());
        }
        if method == "HEAD"
            && let Some(written) = held(&self.after_head).take()
        {
            objects.insert(key.clone(), written);
        }
        let body = if method == "GET" {
            objects[&key].clone()
        } else {
            Vec::new()
        };
        (200, vec![("etag".into(), tag)], body)
    }

    async fn serve(self: Arc<Self>, mut socket: tokio::net::TcpStream) {
        if self.down.load(Ordering::SeqCst) {
            return;
        }
        let mut read = Vec::new();
        let mut buffer = [0_u8; 8192];
        let head_end = loop {
            let Ok(count) = socket.read(&mut buffer).await else {
                return;
            };
            if count == 0 {
                return;
            }
            read.extend_from_slice(&buffer[..count]);
            if let Some(at) = read.windows(4).position(|window| window == b"\r\n\r\n") {
                break at + 4;
            }
        };
        let head = String::from_utf8_lossy(&read[..head_end]).into_owned();
        let mut lines = head.split("\r\n");
        let mut first = lines.next().unwrap_or_default().split(' ');
        let (method, target) = (
            first.next().unwrap_or_default().to_owned(),
            first.next().unwrap_or_default().to_owned(),
        );
        let headers: BTreeMap<String, String> = lines
            .filter_map(|line| line.split_once(':'))
            .map(|(name, value)| (name.trim().to_lowercase(), value.trim().to_owned()))
            .collect();
        let length: usize = headers
            .get("content-length")
            .and_then(|length| length.parse().ok())
            .unwrap_or(0);
        let mut body = read[head_end..].to_vec();
        while body.len() < length {
            let Ok(count) = socket.read(&mut buffer).await else {
                return;
            };
            if count == 0 {
                return;
            }
            body.extend_from_slice(&buffer[..count]);
        }
        held(&self.requests).push((
            method.clone(),
            target.split('?').next().unwrap_or_default().to_owned(),
            headers.clone(),
        ));
        let (status, extra, sent) = self.answer(&method, &target, &headers, body);
        if self.mute.load(Ordering::SeqCst) {
            return;
        }
        let mut response = format!(
            "HTTP/1.1 {status} X\r\ncontent-length: {}\r\nconnection: close\r\n",
            sent.len()
        );
        for (name, value) in extra {
            response.push_str(&format!("{name}: {value}\r\n"));
        }
        response.push_str("\r\n");
        let mut out = response.into_bytes();
        out.extend_from_slice(&sent);
        let _ = socket.write_all(&out).await;
        let _ = socket.shutdown().await;
    }

    /// The bucket listening on a loopback port of its own: its endpoint.
    fn start(self: &Arc<Self>) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a port");
        let endpoint = format!("http://{}", listener.local_addr().expect("an address"));
        listener.set_nonblocking(true).expect("non-blocking");
        let bucket = Arc::clone(self);
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("a runtime");
            runtime.block_on(async move {
                let listener = tokio::net::TcpListener::from_std(listener).expect("a listener");
                while let Ok((socket, _)) = listener.accept().await {
                    tokio::spawn(Arc::clone(&bucket).serve(socket));
                }
            });
        });
        endpoint
    }

    fn object(&self, key: &str) -> Option<Vec<u8>> {
        held(&self.objects).get(key).cloned()
    }
}

/// Settings whose shared paths are under `state`.
fn settings(state: &Path) -> Settings {
    Settings::read(|name| {
        (name.ends_with("_path") || name == "upload_dir")
            .then(|| state.join(name).to_string_lossy().into_owned())
    })
}

fn store_on(endpoint: &str, state: &Path) -> Mirrored {
    let remote = S3Store::new(
        endpoint,
        "bucket",
        "prod",
        ("AKIDEXAMPLE", "secret"),
        "us-east-1",
    );
    Mirrored::new(Remote::S3(remote), settings(state))
}

/// The installed store is the process's: one case at a time.
fn one_at_a_time() -> MutexGuard<'static, ()> {
    static TURN: Mutex<()> = Mutex::new(());
    held(&TURN)
}

#[test]
fn s3_requests_are_signed_and_conditional() {
    let _turn = one_at_a_time();
    let state = tempfile::tempdir().expect("a directory");
    let bucket = Arc::new(Bucket::default());
    let endpoint = bucket.start();
    let mirror = store_on(&endpoint, state.path());
    let tag = mirror
        .put("groups/staff", b"gpu: false\n", None, true)
        .expect("written");
    let (method, path, headers) = held(&bucket.requests).last().cloned().expect("a request");
    assert_eq!(
        (method.as_str(), path.as_str()),
        ("PUT", "/bucket/prod/groups/staff")
    );
    let authorization = &headers["authorization"];
    assert!(
        authorization.starts_with("AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/"),
        "{authorization}"
    );
    assert!(
        authorization.contains("SignedHeaders=host;if-none-match;x-amz-content-sha256;x-amz-date"),
        "{authorization}"
    );
    assert!(matches!(
        mirror.put("groups/staff", b"x", None, true),
        Err(Failed::Conflict)
    ));
    assert!(matches!(
        mirror.put("groups/staff", b"changed", Some("\"999\""), false),
        Err(Failed::Conflict)
    ));
    assert!(
        mirror
            .put("groups/staff", b"changed", Some(&tag), false)
            .is_ok()
    );
    let listed = mirror.list("groups/");
    assert_eq!(
        serde_json::Value::Object(listed),
        json!({ "groups/staff": "\"7\"" })
    );
}

#[test]
fn a_remote_store_takes_shared_paths_and_is_mirrored_for_when_it_is_away() {
    let _turn = one_at_a_time();
    let state = tempfile::tempdir().expect("a directory");
    let bucket = Arc::new(Bucket::default());
    let endpoint = bucket.start();
    store::install(Some(store_on(&endpoint, state.path())));
    let groups = state.path().join("groups_base_path");
    let path = groups.join("staff");
    sealskin::persistence::write_yaml(&path, &json!({ "gpu": false })).expect("written");
    assert!(
        String::from_utf8_lossy(&bucket.object("prod/groups/staff").expect("kept"))
            .contains("gpu: false")
    );
    assert_eq!(
        sealskin::persistence::read_yaml(&path).expect("read"),
        json!({ "gpu": false })
    );
    assert_eq!(sealskin::persistence::list_names(&groups), ["staff"]);
    held(&bucket.objects).insert("prod/groups/staff".into(), b"gpu: true\n".to_vec());
    let refused =
        sealskin::persistence::write_yaml(&path, &json!({ "gpu": false, "active": true }))
            .expect_err("another node changed it");
    assert_eq!(refused.to_string(), store::CONFLICT);
    assert_eq!(
        sealskin::persistence::read_yaml(&path).expect("read"),
        json!({ "gpu": true })
    );
    sealskin::persistence::write_yaml(&path, &json!({ "gpu": true, "active": true }))
        .expect("written");
    bucket.down.store(true, Ordering::SeqCst);
    let mirror = store::remote().expect("installed");
    mirror.age();
    assert_eq!(
        sealskin::persistence::read_yaml(&path).expect("read"),
        json!({ "gpu": true, "active": true }),
        "served from the mirror"
    );
    assert!(!mirror.reachable());
    let refused =
        sealskin::persistence::write_yaml(&path, &json!({ "gpu": false })).expect_err("away");
    assert!(store::is_unavailable(&refused.to_string()), "{refused}");
    store::install(None);
}

#[test]
fn the_mirror_serves_the_stores_tag_or_none_and_an_object_it_served_is_read_anew() {
    let _turn = one_at_a_time();
    let state = tempfile::tempdir().expect("a directory");
    let bucket = Arc::new(Bucket::default());
    let endpoint = bucket.start();
    let mirror = store_on(&endpoint, state.path());
    mirror
        .write("groups/staff", b"gpu: false\n")
        .expect("written");
    bucket.down.store(true, Ordering::SeqCst);
    mirror.age();
    // The store's tag for the object is known: the copy carries it, not the mirror's content hash.
    let (data, tag) = mirror.get("groups/staff").expect("held");
    assert_eq!(
        (data.as_slice(), tag.as_str()),
        (b"gpu: false\n".as_slice(), "\"11\"")
    );
    // A node that started while the store was away knows no tag of the store's: none is carried.
    let started = store_on(&endpoint, state.path());
    assert!(
        started.changed().is_empty(),
        "nothing is reported while the store is away"
    );
    let (data, tag) = started.get("groups/staff").expect("held");
    assert_eq!(
        (data.as_slice(), tag.as_str()),
        (b"gpu: false\n".as_slice(), "")
    );
    assert_eq!(
        started.read("groups/staff").as_deref(),
        Some(b"gpu: false\n".as_slice())
    );
    assert!(
        started.get("groups/elsewhere").is_none(),
        "no copy says nothing of the store"
    );
    // The store answers again: what was served from the mirror is reported, read anew, and written.
    bucket.down.store(false, Ordering::SeqCst);
    started.age();
    let reported = started.changed();
    assert_eq!(
        reported,
        ["groups/staff", "groups/elsewhere"]
            .map(str::to_owned)
            .into_iter()
            .collect()
    );
    started.forget_reads(&reported);
    assert!(started.read("groups/staff").is_some());
    started
        .write("groups/staff", b"gpu: true\n")
        .expect("written once read anew");
    assert_eq!(
        bucket.object("prod/groups/staff").as_deref(),
        Some(b"gpu: true\n".as_slice())
    );
    started.age();
    assert!(started.changed().is_empty());
}

#[test]
fn changed_reports_what_another_node_wrote_and_not_this_one_nor_leases_and_probes() {
    let _turn = one_at_a_time();
    let state = tempfile::tempdir().expect("a directory");
    let bucket = Arc::new(Bucket::default());
    let endpoint = bucket.start();
    let mirror = store_on(&endpoint, state.path());
    assert!(mirror.changed().is_empty());
    mirror
        .put("groups/mine", b"a: 1\n", None, false)
        .expect("written");
    held(&bucket.objects).insert("prod/groups/theirs".into(), b"b: 2\n".to_vec());
    mirror.age();
    assert_eq!(
        mirror.changed(),
        ["groups/theirs".to_owned()].into_iter().collect()
    );
    held(&bucket.objects).remove("prod/groups/theirs");
    mirror.age();
    assert_eq!(
        mirror.changed(),
        ["groups/theirs".to_owned()].into_iter().collect()
    );
    mirror.age();
    assert!(mirror.changed().is_empty());
    for (key, data) in [
        ("prod/cluster/leases/launch/alice.yml", "node: bravo\n"),
        ("prod/cluster/probe/0a1b", "probe"),
        ("prod/cluster/pools/gpu.yml", "cost: 2\n"),
    ] {
        held(&bucket.objects).insert(key.into(), data.as_bytes().to_vec());
    }
    mirror.age();
    assert_eq!(
        mirror.changed(),
        ["cluster/pools/gpu.yml".to_owned()].into_iter().collect()
    );
}

#[test]
fn a_remote_store_is_proven_to_honor_conditions_and_leaves_nothing_behind() {
    let _turn = one_at_a_time();
    let state = tempfile::tempdir().expect("a directory");
    let bucket = Arc::new(Bucket::default());
    let endpoint = bucket.start();
    store::install(Some(store_on(&endpoint, state.path())));
    store::verify().expect("proven");
    assert!(held(&bucket.objects).is_empty());
    let careless = Arc::new(Bucket {
        careless: true,
        ..Bucket::default()
    });
    let endpoint = careless.start();
    store::install(Some(store_on(&endpoint, state.path())));
    let refused = store::verify().expect_err("unsafe");
    assert!(
        refused
            .to_string()
            .contains("If-None-Match should have refused"),
        "{refused}"
    );
    assert!(held(&careless.objects).is_empty());
    store::install(None);
}

#[test]
fn shared_paths_map_to_keys_and_a_nodes_own_files_to_none() {
    let state = tempfile::tempdir().expect("a directory");
    let settings = settings(state.path());
    let staff = state.path().join("groups_base_path/staff");
    assert_eq!(
        store::key_for(&settings, &staff).as_deref(),
        Some("groups/staff")
    );
    assert_eq!(store::path_for(&settings, "groups/staff"), Some(staff));
    assert_eq!(
        store::key_for(&settings, &state.path().join("sessions_db_path")),
        None
    );
    assert_eq!(
        store::key_for(
            &settings,
            &state
                .path()
                .join("groups_base_path/../cluster_path/nodes/a.yml")
        )
        .as_deref(),
        Some("cluster/nodes/a.yml")
    );
}

#[test]
fn keys_outside_the_shared_objects_are_refused() {
    let state = tempfile::tempdir().expect("a directory");
    let settings = settings(state.path());
    for key in [
        "../etc/passwd",
        "keys/../../x",
        "sessions.yml",
        "keys/users/.tmp-x",
        "keys//x",
    ] {
        assert_eq!(store::path_for(&settings, key), None, "{key}");
    }
}

#[test]
fn file_store_keeps_objects_where_the_settings_say_and_writes_conditionally() {
    let state = tempfile::tempdir().expect("a directory");
    let settings = settings(state.path());
    let files = store::FileStore::default();
    let key = "keys/users/alice";
    let tag = files
        .put(&settings, key, b"one", None, true)
        .expect("written");
    assert_eq!(
        std::fs::read(state.path().join("keys_base_path/users/alice")).expect("the file"),
        b"one"
    );
    assert!(matches!(
        files.put(&settings, key, b"two", None, true),
        Err(Failed::Conflict)
    ));
    let newer = files
        .put(&settings, key, b"two", Some(&tag), false)
        .expect("written");
    assert!(matches!(
        files.put(&settings, key, b"three", Some(&tag), false),
        Err(Failed::Conflict)
    ));
    assert!(matches!(
        files.delete(&settings, key, Some(&tag)),
        Err(Failed::Conflict)
    ));
    assert_eq!(
        files.get(&settings, key),
        Some((b"two".to_vec(), newer.clone()))
    );
    files
        .put(&settings, "installed_apps.yml", b"[]", None, false)
        .expect("written");
    let listed =
        |prefix: &str| -> Vec<String> { files.list(&settings, prefix).keys().cloned().collect() };
    let mut everything = listed("");
    everything.sort();
    assert_eq!(everything, ["installed_apps.yml", key]);
    assert_eq!(listed("keys/"), [key]);
    files.delete(&settings, key, Some(&newer)).expect("deleted");
    assert_eq!(files.get(&settings, key), None);
}

#[test]
fn a_listing_reads_a_file_again_only_once_it_changed() {
    /// The bytes this thread has read so far.
    fn bytes_read() -> usize {
        std::fs::read_to_string("/proc/thread-self/io")
            .expect("the thread's counters")
            .lines()
            .find_map(|line| line.strip_prefix("rchar: ")?.parse().ok())
            .expect("a count")
    }
    const SIZE: usize = 4 << 20;
    let state = tempfile::tempdir().expect("a directory");
    let settings = settings(state.path());
    let files = store::FileStore::default();
    let key = "files/alice/film";
    let mut content = vec![1; SIZE];
    let tag = files
        .put(&settings, key, &content, None, true)
        .expect("written");
    let listed = || {
        let before = bytes_read();
        let found = files.list(&settings, "files/alice/")[key].clone();
        (found, bytes_read() - before)
    };
    assert_eq!(listed().0, tag);
    let (found, read) = listed();
    assert_eq!(found, tag);
    assert!(read < SIZE, "{read} bytes read of an unchanged file");
    // One of the same size and time is another all the same.
    let path = state.path().join("shared_files_path/alice/film");
    let modified = std::fs::metadata(&path)
        .and_then(|held| held.modified())
        .expect("its time");
    content[0] = 2;
    let newer = files
        .put(&settings, key, &content, Some(&tag), false)
        .expect("written");
    std::fs::File::options()
        .write(true)
        .open(&path)
        .and_then(|file| file.set_modified(modified))
        .expect("its time set back");
    assert_eq!(listed().0, newer);
}

#[test]
fn a_write_the_store_missed_leaves_the_record_writable() {
    let _turn = one_at_a_time();
    let state = tempfile::tempdir().expect("a directory");
    let bucket = Arc::new(Bucket::default());
    let mirror = store_on(&bucket.start(), state.path());
    mirror.write("groups/staff", b"one\n").expect("written");
    bucket.down.store(true, Ordering::SeqCst);
    let away = |refused: Result<(), Failed>| matches!(refused, Err(Failed::Unavailable(_)));
    assert!(away(mirror.write("groups/staff", b"second\n")));
    assert!(away(mirror.remove_as_read("groups/staff")));
    bucket.down.store(false, Ordering::SeqCst);
    mirror.write("groups/staff", b"the third\n").expect("back");

    // The answer alone is lost: what landed is this node's own, whatever it writes next.
    bucket.mute.store(true, Ordering::SeqCst);
    assert!(away(mirror.write("groups/staff", b"landed unheard\n")));
    assert!(away(mirror.write("groups/new", b"made unheard\n")));
    bucket.mute.store(false, Ordering::SeqCst);
    mirror.write("groups/staff", b"four\n").expect("its own");
    mirror.write("groups/new", b"five\n").expect("its own");
    assert_eq!(bucket.object("prod/groups/staff").expect("kept"), b"four\n");
    assert_eq!(bucket.object("prod/groups/new").expect("kept"), b"five\n");

    // A change of another node on top of it is not this node's to write over, however often.
    bucket.mute.store(true, Ordering::SeqCst);
    assert!(away(mirror.write("groups/staff", b"landed again\n")));
    bucket.mute.store(false, Ordering::SeqCst);
    let theirs = b"by another node, later\n".to_vec();
    held(&bucket.objects).insert("prod/groups/staff".into(), theirs.clone());
    held(&bucket.objects).remove("prod/groups/new");
    for _ in 0..2 {
        for key in ["groups/staff", "groups/new"] {
            assert!(matches!(
                mirror.write(key, b"mine\n"),
                Err(Failed::Conflict)
            ));
        }
        assert!(matches!(
            mirror.remove_as_read("groups/staff"),
            Err(Failed::Conflict)
        ));
    }
    assert_eq!(bucket.object("prod/groups/staff"), Some(theirs));
    assert_eq!(bucket.object("prod/groups/new"), None);
    mirror.age();
    assert!(mirror.read("groups/staff").is_some());
    mirror.remove_as_read("groups/staff").expect("read since");
    assert_eq!(bucket.object("prod/groups/staff"), None);
}

#[test]
fn a_record_removed_as_read_keeps_what_another_node_wrote_meanwhile() {
    let _turn = one_at_a_time();
    let state = tempfile::tempdir().expect("a directory");
    let bucket = Arc::new(Bucket::default());
    let endpoint = bucket.start();
    store::install(Some(store_on(&endpoint, state.path())));
    let path = state.path().join("cluster_path/homes/alice.yml");
    sealskin::persistence::write_yaml(&path, &json!({ "games": "node-a" })).expect("written");
    assert_eq!(
        sealskin::persistence::read_yaml(&path).expect("read"),
        json!({ "games": "node-a" })
    );
    held(&bucket.objects).insert(
        "prod/cluster/homes/alice.yml".into(),
        b"games: node-a\nmusic: node-b\n".to_vec(),
    );
    let refused = sealskin::persistence::remove_as_read(&path).expect_err("changed since");
    assert_eq!(refused.to_string(), store::CONFLICT);
    assert!(
        bucket.object("prod/cluster/homes/alice.yml").is_some(),
        "the home recorded meanwhile stays"
    );
    store::install(None);
}

#[test]
fn forgetting_the_last_home_keeps_one_another_node_recorded_meanwhile() {
    let _turn = one_at_a_time();
    let state = tempfile::tempdir().expect("a directory");
    let bucket = Arc::new(Bucket::default());
    let endpoint = bucket.start();
    store::install(Some(store_on(&endpoint, state.path())));
    let cluster = state.path().join("cluster_path");
    let path = cluster.join("homes/alice.yml");
    sealskin::persistence::write_yaml(&path, &json!({ "games": "node-a" })).expect("written");
    // Another node records a home after this one read the record, as it looks before its delete.
    *held(&bucket.after_head) = Some(b"games: node-a\nmusic: node-b\n".to_vec());
    sealskin::homes::record_home(&cluster, "alice", "games", None).expect("recorded");
    assert!(
        held(&bucket.requests)
            .iter()
            .any(|(method, _, headers)| method == "DELETE" && headers.contains_key("if-match")),
        "the forget raced the other node's write"
    );
    assert_eq!(
        sealskin::persistence::read_yaml(&path).expect("read"),
        json!({ "music": "node-b" }),
        "the home recorded meanwhile stays"
    );
    store::install(None);
}

#[test]
fn a_change_to_the_keys_that_another_node_overtook_is_made_again() {
    let _turn = one_at_a_time();
    let state = tempfile::tempdir().expect("a directory");
    let bucket = Arc::new(Bucket::default());
    let endpoint = bucket.start();
    store::install(Some(store_on(&endpoint, state.path())));
    let cluster = state.path().join("cluster_path");
    let path = cluster.join(sealskin::application_keys::YAML_NAME);
    let key = |user: &str| json!({ "user": user, "hash": "h" });
    sealskin::persistence::write_yaml(&path, &json!({ "keys": { "a": key("alice") } }))
        .expect("written");
    // Other nodes make a key each time this one is about to write.
    let others = ["bob", "carol", "dave", "erin"];
    *held(&bucket.before_put) = (1..=others.len())
        .rev()
        .map(|count| {
            let mut keys = json!({ "a": key("alice") });
            for user in &others[..count] {
                keys[*user] = key(user);
            }
            json!({ "keys": keys }).to_string().into_bytes()
        })
        .collect();
    let mut keys = sealskin::application_keys::Keys::new(&cluster, &state.path().to_string_lossy());
    assert_eq!(keys.revoke_all("alice").expect("revoked"), 1);
    assert!(
        held(&bucket.before_put).is_empty(),
        "each of them was first"
    );
    assert_eq!(
        sealskin::persistence::read_yaml(&path).expect("read"),
        json!({ "keys": { "bob": key("bob"), "carol": key("carol"), "dave": key("dave"), "erin": key("erin") } }),
        "the user's key is gone, and those made meanwhile stay"
    );
    store::install(None);
}

#[test]
fn a_deleted_template_leaves_the_shared_store_too() {
    let _turn = one_at_a_time();
    let state = tempfile::tempdir().expect("a directory");
    let bucket = Arc::new(Bucket::default());
    let endpoint = bucket.start();
    store::install(Some(store_on(&endpoint, state.path())));
    let settings = settings(state.path());
    let directory = Path::new(&settings.app_templates_path);
    let path = directory.join("gaming.yml");
    sealskin::persistence::write_yaml(&path, &json!({ "name": "Gaming", "settings": {} }))
        .expect("written");
    let mut templates =
        sealskin::config_store::Templates::load(directory, &state.path().join("defaults"));
    let key = store::key_for(&settings, &path).expect("a key");
    let listed = || {
        let remote = store::remote().expect("a store");
        remote.remote.list(&key).expect("listed").contains_key(&key)
    };
    assert!(listed());
    templates.delete("Gaming").expect("deleted");
    assert!(
        !listed(),
        "the template is gone from the store, not only from the mirror"
    );
    let templates =
        sealskin::config_store::Templates::load(directory, &state.path().join("defaults"));
    assert!(!templates.names().any(|name| name == "Gaming"));
    store::install(None);
}

#[test]
fn a_conditional_delete_leaves_a_version_written_after_its_look() {
    let _turn = one_at_a_time();
    let state = tempfile::tempdir().expect("a directory");
    let bucket = Arc::new(Bucket::default());
    let endpoint = bucket.start();
    let mirror = store_on(&endpoint, state.path());
    let key = "cluster/leases/launch/alice.yml";
    let tag = mirror.put(key, b"node: a\n", None, true).expect("written");
    *held(&bucket.after_head) = Some(b"node: bb\n".to_vec());
    assert!(matches!(
        mirror.remote.delete(key, Some(&tag)),
        Err(Failed::Conflict)
    ));
    assert_eq!(
        bucket.object(&format!("prod/{key}")).as_deref(),
        Some(b"node: bb\n".as_slice())
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_node_of_a_bucket_is_a_member_as_it_registers() {
    let _turn = one_at_a_time();
    let state = tempfile::tempdir().expect("a directory");
    let bucket = Arc::new(Bucket::default());
    let endpoint = bucket.start();
    let other = "id: bravo\nname: bravo\naddress: bravo:8444\nroles:\n- runtime\napproved: true\npool: default\n";
    held(&bucket.objects).insert(
        "prod/cluster/nodes/bravo.yml".into(),
        other.as_bytes().to_vec(),
    );
    // The record of a container this node was before: a bucket's members are its keys, so it stays.
    let stale = "id: 0123456789ab\nname: 0123456789ab\naddress: east:8444\nroles:\n- frontend\n- runtime\napproved: true\npool: gpu\n";
    held(&bucket.objects).insert(
        "prod/cluster/nodes/0123456789ab.yml".into(),
        stale.as_bytes().to_vec(),
    );
    std::fs::create_dir_all(state.path().join("ssl")).expect("a directory");
    let key = state.path().join("ssl/server_key.pem");
    std::fs::copy(
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/e2ee/server_key.pem"
        ),
        &key,
    )
    .expect("the server key");
    let url = format!("s3://bucket/prod?endpoint={endpoint}");
    let settings = Settings::read(|name| match name {
        "store_url" => Some(url.clone()),
        "store_access_key" => Some("AKIDEXAMPLE".into()),
        "store_secret_key" => Some("secret".into()),
        "node_name" => Some("east".into()),
        "node_address" => Some("east:8444".into()),
        "node_gpus" => Some("/dev/dri/none".into()),
        "server_private_key_path" => Some(key.to_string_lossy().into_owned()),
        // Laid out as the container lays it out: the first start writes `admin.json` three levels
        // above the keys.
        "keys_base_path" => Some(
            state
                .path()
                .join("config/.config/sealskin/keys")
                .to_string_lossy()
                .into_owned(),
        ),
        other if other.ends_with("_path") || other == "upload_dir" => {
            Some(state.path().join(other).to_string_lossy().into_owned())
        }
        _ => None,
    });
    tokio::task::block_in_place(|| {
        sealskin::server::App::open_store(&settings).expect("the bucket");
        let app = sealskin::server::App::start(settings).expect("started");
        assert!(
            app.cluster.is_approved(None),
            "approved by right beside another node"
        );
        assert!(app.cluster.is_clustered());
        assert_eq!(store::describe()["kind"], json!("s3"));
        let own = bucket
            .object("prod/cluster/nodes/east.yml")
            .expect("registered in the bucket");
        assert!(String::from_utf8_lossy(&own).contains("approved: true"));
        let record = app.cluster.node("east").expect("its record");
        assert_eq!(
            sealskin::cluster::node_view(&app, "east", &record)["pending"],
            json!(false)
        );
        assert!(app.cluster.node("0123456789ab").is_some());
        assert!(
            bucket
                .object("prod/cluster/nodes/0123456789ab.yml")
                .is_some()
        );
    });
    store::install(None);
}
