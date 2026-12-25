// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A client of a registry's distribution API, as the Python server asks one with httpx: redirects
//! followed with the credential kept to its own origin, and a `401` answered with the bearer token
//! its challenge asks for, or with basic authentication. [`digest`] asks for an image's where no
//! engine does.

use std::time::Duration;

use base64::Engine as _;
use http_body_util::{BodyExt as _, Empty};
use hyper::Method;
use hyper::body::{Bytes, Incoming};
use serde_json::Value;

use super::Auths;

/// How a registry is reached: TLS, plain for the tests' stand-ins on loopback.
pub const SCHEME: &str = if cfg!(test) { "http" } else { "https" };
/// How long a registry may take to answer for a digest, as the Python provider's client waits.
const DIGEST_TIMEOUT: Duration = Duration::from_secs(15);
/// The kinds of manifest a digest is asked for.
const MANIFEST_TYPES: [&str; 4] = [
    "application/vnd.oci.image.index.v1+json",
    "application/vnd.docker.distribution.manifest.list.v2+json",
    "application/vnd.oci.image.manifest.v1+json",
    "application/vnd.docker.distribution.manifest.v2+json",
];

/// A registry's answer: its status, headers, and body.
pub struct Answer {
    /// The status.
    pub status: u16,
    /// The headers.
    pub headers: hyper::HeaderMap,
    /// The body.
    pub body: Vec<u8>,
}

/// The connections of one registry client: the requests sent with the same pool reuse them, as
/// those of one httpx client do.
pub type Pool = hyper_util::client::legacy::Client<
    hyper_rustls::HttpsConnector<hyper_util::client::legacy::connect::HttpConnector>,
    Empty<Bytes>,
>;

/// A pool whose connections are given `timeout` to open.
#[must_use]
pub fn pool(timeout: Duration) -> Pool {
    // httpx's connect timeout of the Python server's clients: 30 s for the PRoot sync's, the
    // whole request's where that is shorter (the Kubernetes digest lookup's 15 s).
    let connector = crate::fetch::connector_within(
        hyper_util::client::legacy::connect::dns::GaiResolver::new(),
        timeout.min(Duration::from_secs(30)),
    );
    hyper_util::client::legacy::Client::builder(hyper_util::rt::TokioExecutor::new())
        .build(connector)
}

/// A request whose answer has not been read: its head, and its body as it arrives.
async fn open(
    client: &Pool,
    method: &Method,
    url: &str,
    headers: &[(&str, String)],
    timeout: Duration,
) -> Result<hyper::Response<Incoming>, String> {
    let mut current = url::Url::parse(url).map_err(|error| error.to_string())?;
    let mut sent = headers.to_vec();
    for _ in 0..20 {
        let mut request = hyper::Request::builder()
            .method(method.clone())
            .uri(current.as_str());
        for (name, value) in &sent {
            request = request.header(*name, value);
        }
        let request = request
            .body(Empty::new())
            .map_err(|error| error.to_string())?;
        let response = tokio::time::timeout(timeout, crate::fetch::send_pooled(client, request))
            .await
            .map_err(|_| "ReadTimeout".to_owned())??;
        if matches!(response.status().as_u16(), 301 | 302 | 303 | 307 | 308)
            && let Some(next) = response
                .headers()
                .get("location")
                .and_then(|location| location.to_str().ok())
                .and_then(|location| current.join(location).ok())
        {
            if next.origin() != current.origin() {
                sent.retain(|(name, _)| !name.eq_ignore_ascii_case("authorization"));
            }
            current = next;
            continue;
        }
        return Ok(response);
    }
    Err("Exceeded maximum allowed redirects.".into())
}

/// One request, its whole answer read, no read waiting longer than `timeout`.
///
/// # Errors
///
/// No answer, in httpx's words where it has them.
pub async fn ask(
    client: &Pool,
    method: &Method,
    url: &str,
    headers: &[(&str, String)],
    timeout: Duration,
) -> Result<Answer, String> {
    let response = open(client, method, url, headers, timeout).await?;
    let status = response.status().as_u16();
    let headers = response.headers().clone();
    let body = tokio::time::timeout(timeout, response.into_body().collect())
        .await
        .map_err(|_| "ReadTimeout".to_owned())?
        .map_err(|error| crate::fetch::describe(&error))?
        .to_bytes()
        .to_vec();
    Ok(Answer {
        status,
        headers,
        body,
    })
}

/// An answer whose body is read chunk by chunk, no read waiting longer than its timeout.
pub struct Streamed {
    /// The status.
    pub status: u16,
    /// The headers.
    pub headers: hyper::HeaderMap,
    body: Option<Incoming>,
    timeout: Duration,
}

impl Streamed {
    /// The body's next chunk, none after the last.
    ///
    /// # Errors
    ///
    /// A read that waited too long, or a body that broke off.
    pub async fn chunk(&mut self) -> Result<Option<Bytes>, String> {
        let Some(body) = &mut self.body else {
            return Ok(None);
        };
        while let Some(frame) = tokio::time::timeout(self.timeout, body.frame())
            .await
            .map_err(|_| "ReadTimeout".to_owned())?
        {
            let frame = frame.map_err(|error| crate::fetch::describe(&error))?;
            if let Ok(chunk) = frame.into_data() {
                return Ok(Some(chunk));
            }
        }
        Ok(None)
    }
}

/// A `GET` whose body is read chunk by chunk, no read waiting longer than `timeout`; the body is
/// read only when the status is below 400.
///
/// # Errors
///
/// No answer.
pub async fn stream(
    client: &Pool,
    url: &str,
    headers: &[(&str, String)],
    timeout: Duration,
) -> Result<Streamed, String> {
    let response = open(client, &Method::GET, url, headers, timeout).await?;
    let status = response.status().as_u16();
    let headers = response.headers().clone();
    let body = (status < 400).then(|| response.into_body());
    Ok(Streamed {
        status,
        headers,
        body,
        timeout,
    })
}

/// The scheme of a `WWW-Authenticate` in lower case and its parameters, the last of a repeated
/// name kept; empty without one.
#[must_use]
pub fn challenge(headers: &hyper::HeaderMap) -> (String, Vec<(String, String)>) {
    static PARAMETER: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r#"(\w+)="([^"]*)""#).expect("a pattern"));
    let text = headers
        .get("www-authenticate")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .trim();
    let (scheme, rest) = text.split_once(' ').unwrap_or((text, ""));
    let mut params: Vec<(String, String)> = Vec::new();
    for found in PARAMETER.captures_iter(rest) {
        let (name, value) = (found[1].to_owned(), found[2].to_owned());
        match params.iter_mut().find(|(kept, _)| *kept == name) {
            Some(kept) => kept.1 = value,
            None => params.push((name, value)),
        }
    }
    (scheme.to_lowercase(), params)
}

/// The `Authorization` of a username and password.
#[must_use]
pub fn basic((username, password): &(String, String)) -> String {
    format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(format!("{username}:{password}"))
    )
}

/// The `Authorization` a `401`'s challenge asks for: the token of a bearer challenge's realm,
/// asked with `credential` where there is one, or `credential` as basic authentication; none where
/// neither serves.
///
/// # Errors
///
/// The token could not be had.
pub async fn authorize(
    client: &Pool,
    headers: &hyper::HeaderMap,
    credential: Option<&(String, String)>,
    timeout: Duration,
) -> Result<Option<String>, String> {
    let (scheme, params) = challenge(headers);
    let realm = params
        .iter()
        .find(|(name, _)| name == "realm")
        .map(|(_, value)| value.clone());
    match (scheme.as_str(), realm, credential) {
        ("bearer", Some(realm), _) => {
            let pairs: Vec<(&str, &str)> = params
                .iter()
                .filter(|(name, _)| name == "service" || name == "scope")
                .map(|(name, value)| (name.as_str(), value.as_str()))
                .collect();
            let mut token_url = realm.clone();
            if !pairs.is_empty() {
                token_url.push(if realm.contains('?') { '&' } else { '?' });
                token_url.push_str(&crate::docker::query(&pairs));
            }
            let sent: Vec<(&str, String)> = credential
                .iter()
                .map(|found| ("Authorization", basic(found)))
                .collect();
            let token = ask(client, &Method::GET, &token_url, &sent, timeout).await?;
            crate::fetch::error_for_status(token.status, &token_url)?;
            let body: Value =
                serde_json::from_slice(&token.body).map_err(|error| error.to_string())?;
            let value = body["token"]
                .as_str()
                .filter(|token| !token.is_empty())
                .or_else(|| body["access_token"].as_str())
                .unwrap_or("None");
            Ok(Some(format!("Bearer {value}")))
        }
        ("basic", _, Some(found)) => Ok(Some(basic(found))),
        _ => Ok(None),
    }
}

/// The digest `reference` points to now, asked with the credential `auths` hold for its registry
/// where that wants one.
///
/// # Errors
///
/// The registry refused, or could not be asked.
pub async fn digest(reference: &str, auths: &Auths) -> Result<String, String> {
    let (registry, repository, tag) = super::split_reference(reference);
    let found = super::credential(&registry, auths);
    let url = format!("{SCHEME}://{registry}/v2/{repository}/manifests/{tag}");
    let client = pool(DIGEST_TIMEOUT);
    let mut headers = vec![("Accept", MANIFEST_TYPES.join(", "))];
    let mut answer = ask(&client, &Method::HEAD, &url, &headers, DIGEST_TIMEOUT).await?;
    if answer.status == 401
        && let Some(authorization) =
            authorize(&client, &answer.headers, found.as_ref(), DIGEST_TIMEOUT).await?
    {
        headers.push(("Authorization", authorization));
        answer = ask(&client, &Method::HEAD, &url, &headers, DIGEST_TIMEOUT).await?;
    }
    if answer.status != 200 {
        return Err(format!("the registry answered {}", answer.status));
    }
    if let Some(digest) = answer
        .headers
        .get("docker-content-digest")
        .and_then(|digest| digest.to_str().ok())
        .filter(|digest| !digest.is_empty())
    {
        return Ok(digest.to_owned());
    }
    let manifest = ask(&client, &Method::GET, &url, &headers, DIGEST_TIMEOUT).await?;
    crate::fetch::error_for_status(manifest.status, &url)?;
    Ok(manifest
        .headers
        .get("docker-content-digest")
        .and_then(|digest| digest.to_str().ok())
        .filter(|digest| !digest.is_empty())
        .map_or_else(
            || {
                let hash = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, &manifest.body);
                let hex: String = hash
                    .as_ref()
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect();
                format!("sha256:{hex}")
            },
            str::to_owned,
        ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answered(header: Option<&str>) -> hyper::HeaderMap {
        let mut headers = hyper::HeaderMap::new();
        if let Some(header) = header {
            headers.insert("www-authenticate", header.parse().expect("a header"));
        }
        headers
    }

    #[test]
    fn a_challenge_is_read_by_scheme() {
        let pairs = |pairs: &[(&str, &str)]| -> Vec<(String, String)> {
            pairs
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect()
        };
        assert_eq!(
            challenge(&answered(Some(
                r#"Bearer realm="https://ghcr.io/token",service="ghcr.io",scope="repository:x/y:pull""#
            ))),
            (
                "bearer".to_owned(),
                pairs(&[
                    ("realm", "https://ghcr.io/token"),
                    ("service", "ghcr.io"),
                    ("scope", "repository:x/y:pull")
                ])
            )
        );
        assert_eq!(
            challenge(&answered(Some(r#"Basic realm="Registry""#))),
            ("basic".to_owned(), pairs(&[("realm", "Registry")]))
        );
        assert_eq!(challenge(&answered(None)), (String::new(), Vec::new()));
        assert_eq!(basic(&("u".to_owned(), "p".to_owned())), "Basic dTpw");
    }
}
