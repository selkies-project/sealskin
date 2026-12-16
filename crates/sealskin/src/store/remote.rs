// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The stores a node keeps the shared records in besides its own files, as the Python server's
//! `store.S3Store` and `store.PeerStore` reach them: a bucket of an S3-compatible service,
//! addressed path-style and signed with AWS Signature Version 4, and the files of the node that
//! keeps them, over the peer channel. Calls block, as Python's do: they run on a runtime of their
//! own, so a caller on any runtime, or none, waits for the answer alone.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use http_body_util::{BodyExt as _, Full};
use hyper::body::Bytes;
use hyper::header::HeaderMap;
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::client::legacy::connect::dns::GaiResolver;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use serde_json::{Map, Value};

use super::Failed;
use crate::cluster::{hex, peer};

/// What Python's `quote` keeps of a query part: letters, digits, and `-_.~`.
const QUERY: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~');
/// What it keeps of a path: those and `/`.
const PATH: &AsciiSet = &QUERY.remove(b'/');

fn quote(text: &str, set: &'static AsciiSet) -> String {
    utf8_percent_encode(text, set).to_string()
}

/// Run `future` on the stores' own runtime and wait for it, without holding up a runtime the
/// caller is on.
pub fn blocking<F>(future: F) -> F::Output
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    let runtime = RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .thread_name("store")
            .enable_all()
            .build()
            .unwrap_or_else(|error| panic!("the store's runtime: {error}"))
    });
    let (sender, receiver) = std::sync::mpsc::sync_channel(1);
    runtime.spawn(async move {
        let _ = sender.send(future.await);
    });
    let wait = move || {
        receiver
            .recv()
            .unwrap_or_else(|error| panic!("the store's runtime ended: {error}"))
    };
    match tokio::runtime::Handle::try_current() {
        Ok(handle) if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(wait)
        }
        _ => wait(),
    }
}

fn sha256_hex(data: &[u8]) -> String {
    hex(aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, data).as_ref())
}

fn hmac(key: &[u8], data: &str) -> Vec<u8> {
    let key = aws_lc_rs::hmac::Key::new(aws_lc_rs::hmac::HMAC_SHA256, key);
    aws_lc_rs::hmac::sign(&key, data.as_bytes())
        .as_ref()
        .to_vec()
}

/// An answer: its status, headers, and body.
struct Answer {
    status: u16,
    headers: HeaderMap,
    body: Vec<u8>,
}

impl Answer {
    fn etag(&self) -> String {
        self.headers
            .get("etag")
            .and_then(|tag| tag.to_str().ok())
            .unwrap_or_default()
            .to_owned()
    }
}

/// A bucket of an S3-compatible service.
#[derive(Clone)]
pub struct S3Store {
    /// The service's base URL.
    pub endpoint: String,
    /// The bucket.
    pub bucket: String,
    /// The key prefix every object is kept under, `/`-terminated, or empty.
    pub prefix: String,
    access_key: String,
    secret_key: String,
    region: String,
    client: Client<hyper_rustls::HttpsConnector<HttpConnector<GaiResolver>>, Full<Bytes>>,
}

impl S3Store {
    /// The store of `bucket` at `endpoint`, its objects under `prefix`.
    #[must_use]
    pub fn new(
        endpoint: &str,
        bucket: &str,
        prefix: &str,
        credentials: (&str, &str),
        region: &str,
    ) -> Self {
        let prefix = prefix.trim_matches('/');
        Self {
            endpoint: endpoint.trim_end_matches('/').to_owned(),
            bucket: bucket.to_owned(),
            prefix: if prefix.is_empty() {
                String::new()
            } else {
                format!("{prefix}/")
            },
            access_key: credentials.0.to_owned(),
            secret_key: credentials.1.to_owned(),
            region: region.to_owned(),
            client: Client::builder(hyper_util::rt::TokioExecutor::new())
                .build(crate::fetch::connector(GaiResolver::new())),
        }
    }

    /// The endpoint's origin, and its path without the trailing slash.
    fn split_endpoint(&self) -> (String, String, String) {
        let parsed = url::Url::parse(&self.endpoint).ok();
        let path = parsed
            .as_ref()
            .map_or("", url::Url::path)
            .trim_end_matches('/')
            .to_owned();
        let netloc = parsed.as_ref().map_or_else(String::new, |url| {
            let host = url.host_str().unwrap_or_default();
            url.port()
                .map_or_else(|| host.to_owned(), |port| format!("{host}:{port}"))
        });
        let origin = self.endpoint[..self.endpoint.len() - path.len()].to_owned();
        (origin, path, netloc)
    }

    /// The Signature Version 4 headers of a request, besides `headers`.
    fn sign(
        &self,
        method: &str,
        path: &str,
        query: &[(String, String)],
        headers: &mut Vec<(String, String)>,
        body: &[u8],
        netloc: &str,
    ) {
        let now = jiff::Timestamp::now();
        let stamp = now.strftime("%Y%m%dT%H%M%SZ").to_string();
        let day = now.strftime("%Y%m%d").to_string();
        headers.push(("host".into(), netloc.to_owned()));
        headers.push(("x-amz-date".into(), stamp.clone()));
        let payload = sha256_hex(body);
        headers.push(("x-amz-content-sha256".into(), payload.clone()));
        let mut lowered: Vec<(String, String)> = headers
            .iter()
            .map(|(name, value)| {
                let value = value.split_whitespace().collect::<Vec<_>>().join(" ");
                (name.to_lowercase(), value)
            })
            .collect();
        lowered.sort();
        let signed = lowered
            .iter()
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>()
            .join(";");
        let mut sorted = query.to_vec();
        sorted.sort();
        let canonical_query = sorted
            .iter()
            .map(|(name, value)| format!("{}={}", quote(name, QUERY), quote(value, QUERY)))
            .collect::<Vec<_>>()
            .join("&");
        let canonical_headers: String = lowered
            .iter()
            .map(|(name, value)| format!("{name}:{value}\n"))
            .collect();
        let canonical = [
            method,
            &quote(path, PATH),
            &canonical_query,
            &canonical_headers,
            &signed,
            &payload,
        ]
        .join("\n");
        let scope = format!("{day}/{}/s3/aws4_request", self.region);
        let to_sign = format!(
            "AWS4-HMAC-SHA256\n{stamp}\n{scope}\n{}",
            sha256_hex(canonical.as_bytes())
        );
        let mut key = format!("AWS4{}", self.secret_key).into_bytes();
        for part in [day.as_str(), &self.region, "s3", "aws4_request"] {
            key = hmac(&key, part);
        }
        let signature = hex(&hmac(&key, &to_sign));
        headers.push((
            "authorization".into(),
            format!(
                "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed}, Signature={signature}",
                self.access_key
            ),
        ));
    }

    /// Send a signed request for an object, or for the bucket where `key` is none.
    fn request(
        &self,
        method: &str,
        key: Option<&str>,
        query: &[(String, String)],
        headers: &[(&str, &str)],
        body: Vec<u8>,
    ) -> Result<Answer, Failed> {
        let (origin, base, netloc) = self.split_endpoint();
        let mut path = format!("{base}/{}", self.bucket);
        if let Some(key) = key {
            path.push_str(&format!("/{}{key}", self.prefix));
        }
        let mut sent: Vec<(String, String)> = headers
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect();
        self.sign(method, &path, query, &mut sent, &body, &netloc);
        let mut url = format!("{origin}{}", quote(&path, PATH));
        if !query.is_empty() {
            let pairs: Vec<String> = query
                .iter()
                .map(|(name, value)| format!("{}={}", quote(name, QUERY), quote(value, QUERY)))
                .collect();
            url.push('?');
            url.push_str(&pairs.join("&"));
        }
        let mut request = hyper::Request::builder().method(method).uri(&url);
        for (name, value) in &sent {
            request = request.header(name.as_str(), value.as_str());
        }
        let request = request
            .body(Full::new(Bytes::from(body)))
            .map_err(|error| {
                Failed::Unavailable(format!("The object store did not answer: {error}"))
            })?;
        let client = self.client.clone();
        blocking(async move {
            let exchange = async move {
                let response = client
                    .request(request)
                    .await
                    .map_err(|error| crate::fetch::describe(&error))?;
                let (parts, incoming) = response.into_parts();
                let body = incoming
                    .collect()
                    .await
                    .map_err(|error| crate::fetch::describe(&error))?
                    .to_bytes()
                    .to_vec();
                Ok(Answer {
                    status: parts.status.as_u16(),
                    headers: parts.headers,
                    body,
                })
            };
            tokio::time::timeout(Duration::from_secs(15), exchange)
                .await
                .unwrap_or_else(|_| Err("timed out".to_owned()))
                .map_err(|error| {
                    Failed::Unavailable(format!("The object store did not answer: {error}"))
                })
        })
    }

    /// Refuse a condition that did not hold, or any other failure.
    fn check(answer: &Answer, key: &str) -> Result<(), Failed> {
        match answer.status {
            409 | 412 => Err(Failed::Conflict),
            500.. => Err(Failed::Unavailable(format!(
                "The object store answered {} for '{key}'.",
                answer.status
            ))),
            400.. => {
                let text: String = String::from_utf8_lossy(&answer.body)
                    .chars()
                    .take(200)
                    .collect();
                Err(Failed::Io(std::io::Error::other(format!(
                    "The object store refused '{key}': {} {text}",
                    answer.status
                ))))
            }
            _ => Ok(()),
        }
    }

    fn get(&self, key: &str) -> Result<Option<(Vec<u8>, String)>, Failed> {
        let answer = self.request("GET", Some(key), &[], &[], Vec::new())?;
        if answer.status == 404 {
            return Ok(None);
        }
        Self::check(&answer, key)?;
        let tag = answer.etag();
        Ok(Some((answer.body, tag)))
    }

    fn put(
        &self,
        key: &str,
        data: &[u8],
        if_match: Option<&str>,
        if_absent: bool,
    ) -> Result<String, Failed> {
        let headers: Vec<(&str, &str)> = if if_absent {
            vec![("if-none-match", "*")]
        } else {
            if_match
                .map(|tag| vec![("if-match", tag)])
                .unwrap_or_default()
        };
        let answer = self.request("PUT", Some(key), &[], &headers, data.to_vec())?;
        if answer.status == 404 && if_match.is_some() {
            return Err(Failed::Conflict);
        }
        Self::check(&answer, key)?;
        Ok(answer.etag())
    }

    fn delete(&self, key: &str, if_match: Option<&str>) -> Result<(), Failed> {
        let mut headers = Vec::new();
        if let Some(tag) = if_match {
            let head = self.request("HEAD", Some(key), &[], &[], Vec::new())?;
            if head.status == 404 {
                return Ok(());
            }
            Self::check(&head, key)?;
            if head.etag() != tag {
                return Err(Failed::Conflict);
            }
            // The condition goes with the deletion too, so a version written after the look is
            // not deleted where the service compares it; one that does not implement it is
            // left the look above.
            headers.push(("if-match", tag));
        }
        let mut answer = self.request("DELETE", Some(key), &[], &headers, Vec::new())?;
        if answer.status == 501 && !headers.is_empty() {
            answer = self.request("DELETE", Some(key), &[], &[], Vec::new())?;
        }
        if answer.status != 404 {
            Self::check(&answer, key)?;
        }
        Ok(())
    }

    fn list(&self, prefix: &str) -> Result<Map<String, Value>, Failed> {
        let mut found = Map::new();
        let mut token = String::new();
        loop {
            let mut query = vec![
                ("list-type".to_owned(), "2".to_owned()),
                ("prefix".to_owned(), format!("{}{prefix}", self.prefix)),
            ];
            if !token.is_empty() {
                query.push(("continuation-token".to_owned(), token.clone()));
            }
            let answer = self.request("GET", None, &query, &[], Vec::new())?;
            Self::check(&answer, prefix)?;
            let text = String::from_utf8_lossy(&answer.body);
            let options = crate::xml::options(false);
            let document =
                roxmltree::Document::parse_with_options(&text, options).map_err(|error| {
                    Failed::Io(std::io::Error::other(format!(
                        "The object store's listing is not XML: {error}"
                    )))
                })?;
            let root = document.root_element();
            let children = |node: roxmltree::Node<'_, '_>, name: &str| -> Vec<String> {
                node.children()
                    .filter(|child| child.is_element() && child.tag_name().name() == name)
                    .map(|child| child.text().unwrap_or_default().to_owned())
                    .collect()
            };
            let first = |node: roxmltree::Node<'_, '_>, name: &str| {
                children(node, name).into_iter().next().unwrap_or_default()
            };
            for item in root
                .children()
                .filter(|child| child.is_element() && child.tag_name().name() == "Contents")
            {
                let name = first(item, "Key");
                if let Some(key) = name.strip_prefix(&self.prefix)
                    && !name.ends_with('/')
                {
                    found.insert(key.to_owned(), Value::String(first(item, "ETag")));
                }
            }
            token = first(root, "NextContinuationToken");
            if first(root, "IsTruncated") != "true" || token.is_empty() {
                return Ok(found);
            }
        }
    }
}

/// The files of the node that keeps the shared records, reached over the peer channel.
pub struct PeerStore {
    /// This node's key and id.
    key: Arc<crate::keys::ServerKey>,
    node_id: String,
    /// The keeper's id, and its peer address as the registry last named it (`join.yml`'s before).
    keeper: (String, std::sync::Mutex<String>),
    client: peer::Client,
}

impl PeerStore {
    /// The store the node `keeper` describes keeps, called as this node with `key`.
    #[must_use]
    pub fn new(
        key: Arc<crate::keys::ServerKey>,
        node_id: &str,
        keeper: &Map<String, Value>,
    ) -> Self {
        let text = |name: &str| {
            keeper
                .get(name)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        Self {
            key,
            node_id: node_id.to_owned(),
            client: peer::Client::new(&text("peer_cert")),
            keeper: (text("id"), std::sync::Mutex::new(text("address"))),
        }
    }

    /// The keeper's id.
    #[must_use]
    pub fn keeper(&self) -> &str {
        &self.keeper.0
    }

    /// Reach the keeper at the address its record in the registry names now.
    pub fn follow(&self, address: &str) {
        let mut known = self
            .keeper
            .1
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !address.is_empty() && *known != address {
            log::info!("The node that keeps the store moved to {address}.");
            address.clone_into(&mut known);
        }
    }

    /// Send a store request to the keeper and map its refusals.
    fn send(
        &self,
        method: &str,
        key: &str,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    ) -> Result<peer::Answer, Failed> {
        let path = format!("/peer/store/{}", quote(key, PATH));
        let keeper = (
            self.keeper.0.clone(),
            self.keeper
                .1
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone(),
        );
        let (key_arc, node_id, client) = (
            Arc::clone(&self.key),
            self.node_id.clone(),
            self.client.clone(),
        );
        let method = method.to_owned();
        let answer = blocking(async move {
            let to = peer::Target {
                client,
                signer: (&key_arc, &node_id),
                node_id: &keeper.0,
                address: &keeper.1,
            };
            let call = |body: Vec<u8>, headers: Vec<(String, String)>| peer::Call {
                content: Some(body),
                headers,
                ..peer::Call::default()
            };
            let timeout = Duration::from_secs(15);
            let first = peer::call_to(
                &to,
                &method,
                &path,
                call(body.clone(), headers.clone()),
                timeout,
            )
            .await;
            // A read is asked once more after a connection the keeper's proxy closed, as it does
            // while it takes up a changed trust bundle; a write is not, since it may have landed.
            match first {
                Err(_) if method == "GET" => {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    peer::call_to(&to, &method, &path, call(body, headers), timeout).await
                }
                answered => answered,
            }
        })
        .map_err(|error| {
            Failed::Unavailable(format!(
                "The node that keeps the store did not answer: {error}"
            ))
        })?;
        match answer.status.as_u16() {
            412 => Err(Failed::Conflict),
            status @ (401 | 403 | 500..) => Err(Failed::Unavailable(format!(
                "The node that keeps the store answered {status}."
            ))),
            status @ 400.. if status != 404 => Err(Failed::Io(std::io::Error::other(format!(
                "The node that keeps the store refused '{key}': {status}"
            )))),
            _ => Ok(answer),
        }
    }

    fn etag(answer: &peer::Answer) -> String {
        answer
            .headers
            .get("etag")
            .and_then(|tag| tag.to_str().ok())
            .unwrap_or_default()
            .to_owned()
    }

    fn get(&self, key: &str) -> Result<Option<(Vec<u8>, String)>, Failed> {
        let answer = self.send("GET", key, Vec::new(), Vec::new())?;
        if answer.status.as_u16() == 404 {
            return Ok(None);
        }
        let tag = Self::etag(&answer);
        Ok(Some((answer.body.to_vec(), tag)))
    }

    fn put(
        &self,
        key: &str,
        data: &[u8],
        if_match: Option<&str>,
        if_absent: bool,
    ) -> Result<String, Failed> {
        let headers = if if_absent {
            vec![("if-none-match".to_owned(), "*".to_owned())]
        } else {
            if_match
                .map(|tag| vec![("if-match".to_owned(), tag.to_owned())])
                .unwrap_or_default()
        };
        let answer = self.send("PUT", key, headers, data.to_vec())?;
        Ok(Self::etag(&answer))
    }

    fn delete(&self, key: &str, if_match: Option<&str>) -> Result<(), Failed> {
        let headers = if_match
            .map(|tag| vec![("if-match".to_owned(), tag.to_owned())])
            .unwrap_or_default();
        self.send("DELETE", key, headers, Vec::new()).map(drop)
    }

    fn list(&self, prefix: &str) -> Result<Map<String, Value>, Failed> {
        let listing = if prefix.is_empty() { "*" } else { prefix };
        let answer = self.send(
            "GET",
            "",
            vec![("x-sealskin-list".to_owned(), listing.to_owned())],
            Vec::new(),
        )?;
        serde_json::from_slice(&answer.body)
            .map_err(|error| Failed::Io(std::io::Error::other(error)))
    }
}

/// A store other than this node's files.
pub enum Remote {
    /// A bucket.
    S3(S3Store),
    /// The node that keeps the records.
    Peer(PeerStore),
}

impl Remote {
    /// An object's bytes and entity tag, none where it does not exist.
    ///
    /// # Errors
    ///
    /// The store did not answer, or refused.
    pub fn get(&self, key: &str) -> Result<Option<(Vec<u8>, String)>, Failed> {
        match self {
            Self::S3(store) => store.get(key),
            Self::Peer(store) => store.get(key),
        }
    }

    /// Write an object, conditionally where asked: its new tag.
    ///
    /// # Errors
    ///
    /// [`Failed::Conflict`] where the condition does not hold; the store did not answer, or
    /// refused.
    pub fn put(
        &self,
        key: &str,
        data: &[u8],
        if_match: Option<&str>,
        if_absent: bool,
    ) -> Result<String, Failed> {
        match self {
            Self::S3(store) => store.put(key, data, if_match, if_absent),
            Self::Peer(store) => store.put(key, data, if_match, if_absent),
        }
    }

    /// Delete an object; a missing one is no error.
    ///
    /// # Errors
    ///
    /// [`Failed::Conflict`] where `if_match` names another tag; the store did not answer, or
    /// refused.
    pub fn delete(&self, key: &str, if_match: Option<&str>) -> Result<(), Failed> {
        match self {
            Self::S3(store) => store.delete(key, if_match),
            Self::Peer(store) => store.delete(key, if_match),
        }
    }

    /// The entity tag of every object whose key starts with `prefix`.
    ///
    /// # Errors
    ///
    /// The store did not answer, or refused.
    pub fn list(&self, prefix: &str) -> Result<Map<String, Value>, Failed> {
        match self {
            Self::S3(store) => store.list(prefix),
            Self::Peer(store) => store.list(prefix),
        }
    }
}
