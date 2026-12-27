// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The sources fetched over HTTPS, through the proxy the environment names for them.
//!
//! A rate limit or server error (429, 5xx) and a dropped connection are tried again after a wait
//! that doubles each time, or the seconds a numeric `Retry-After` asks for: the sources throttle a
//! burst of requests from a shared runner address. A `Retry-After` of 0 names no wait: a source
//! that is busy for a few seconds sends it with every 503.

use std::sync::Arc;
use std::time::Duration;

use http_body_util::{BodyExt as _, Empty};
use hyper::body::Bytes;
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::client::legacy::connect::proxy::Tunnel;
use hyper_util::client::proxy::matcher::Matcher;
use hyper_util::rt::TokioExecutor;

/// Attempts at a URL before its error is raised, and the wait before the second.
const ATTEMPTS: u32 = 6;
const FIRST_WAIT: Duration = Duration::from_secs(2);
/// The longest a connection, the answer's head, or any read of its body may take.
const TIMEOUT: Duration = Duration::from_secs(120);
/// Redirects followed before the answer is taken as an error, as urllib follows them.
const REDIRECTS: usize = 10;
const USER_AGENT: &str = "policy-catalog-ingest";

/// Why a fetch failed: an answer with an error status, or no answer at all.
#[derive(Debug)]
enum Failure {
    Status(u16, Option<String>),
    Transport(String),
}

/// Fetches URLs, one at a time.
pub struct Fetcher {
    runtime: tokio::runtime::Runtime,
    tls: Arc<rustls::ClientConfig>,
    proxies: Matcher,
    first_wait: Duration,
}

impl Fetcher {
    /// A fetcher with the system's trusted certificates and the environment's proxies.
    ///
    /// # Errors
    ///
    /// When the runtime cannot start.
    pub fn new() -> Result<Self, String> {
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let mut roots = rustls::RootCertStore::empty();
        for certificate in rustls_native_certs::load_native_certs().certs {
            let _ = roots.add(certificate);
        }
        let tls = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|error| error.to_string())?
            .with_root_certificates(roots)
            .with_no_client_auth();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|error| error.to_string())?;
        Ok(Self {
            runtime,
            tls: Arc::new(tls),
            proxies: Matcher::from_env(),
            first_wait: FIRST_WAIT,
        })
    }

    /// What `url` serves, tried again as the module describes.
    ///
    /// # Errors
    ///
    /// The last attempt's failure, or the first error status that is not worth another attempt.
    pub fn fetch(&self, url: &str) -> Result<Vec<u8>, String> {
        let mut wait = self.first_wait;
        let mut attempt = 1;
        loop {
            let failure = match self.runtime.block_on(self.follow(url)) {
                Ok(body) => return Ok(body),
                Err(failure) => failure,
            };
            let delay = match &failure {
                Failure::Status(status, asked) => {
                    if attempt == ATTEMPTS || (*status != 429 && *status < 500) {
                        return Err(format!("{url}: HTTP Error {status}"));
                    }
                    asked
                        .as_deref()
                        .filter(|asked| {
                            !asked.is_empty() && asked.bytes().all(|byte| byte.is_ascii_digit())
                        })
                        .and_then(|asked| asked.parse().ok())
                        .filter(|seconds| *seconds > 0)
                        .map_or(wait, Duration::from_secs)
                }
                Failure::Transport(why) => {
                    if attempt == ATTEMPTS {
                        return Err(format!("{url}: {why}"));
                    }
                    wait
                }
            };
            eprintln!(
                "{url}: attempt {attempt} failed, trying again in {} s",
                delay.as_secs()
            );
            std::thread::sleep(delay);
            wait *= 2;
            attempt += 1;
        }
    }

    /// The body `url` serves, after the redirects it answers with.
    async fn follow(&self, url: &str) -> Result<Vec<u8>, Failure> {
        let mut target =
            url::Url::parse(url).map_err(|error| Failure::Transport(error.to_string()))?;
        for followed in 0..=REDIRECTS {
            let response = self.send(&target).await?;
            let status = response.status();
            if status.is_redirection()
                && followed < REDIRECTS
                && let Some(location) = response.headers().get(hyper::header::LOCATION)
            {
                let location = location
                    .to_str()
                    .map_err(|error| Failure::Transport(error.to_string()))?;
                target = target
                    .join(location)
                    .map_err(|error| Failure::Transport(error.to_string()))?;
                continue;
            }
            if !status.is_success() {
                let asked = response
                    .headers()
                    .get(hyper::header::RETRY_AFTER)
                    .and_then(|value| value.to_str().ok())
                    .map(str::to_owned);
                return Err(Failure::Status(status.as_u16(), asked));
            }
            let mut body = response.into_body();
            let mut bytes = Vec::new();
            loop {
                let frame = tokio::time::timeout(TIMEOUT, body.frame())
                    .await
                    .map_err(|_| Failure::Transport("timed out".into()))?;
                match frame {
                    None => return Ok(bytes),
                    Some(Ok(frame)) => {
                        if let Some(data) = frame.data_ref() {
                            bytes.extend_from_slice(data);
                        }
                    }
                    Some(Err(error)) => return Err(Failure::Transport(error.to_string())),
                }
            }
        }
        unreachable!("the last answer is returned whatever its status")
    }

    async fn send(
        &self,
        target: &url::Url,
    ) -> Result<hyper::Response<hyper::body::Incoming>, Failure> {
        let uri: hyper::Uri = target
            .as_str()
            .parse()
            .map_err(|error: hyper::http::uri::InvalidUri| Failure::Transport(error.to_string()))?;
        let request = hyper::Request::get(uri.clone())
            .header(hyper::header::USER_AGENT, USER_AGENT)
            .header(hyper::header::ACCEPT_ENCODING, "identity")
            .body(Empty::<Bytes>::new())
            .map_err(|error| Failure::Transport(error.to_string()))?;
        let mut direct = HttpConnector::new();
        direct.enforce_http(false);
        direct.set_connect_timeout(Some(TIMEOUT));
        let tls = hyper_rustls::HttpsConnectorBuilder::new()
            .with_tls_config((*self.tls).clone())
            .https_or_http()
            .enable_http1();
        let answer = if let Some(proxy) = self.proxies.intercept(&uri) {
            let mut tunnel = Tunnel::new(proxy.uri().clone(), direct);
            if let Some(credential) = proxy.basic_auth() {
                tunnel = tunnel.with_auth(credential.clone());
            }
            let client = Client::builder(TokioExecutor::new()).build(tls.wrap_connector(tunnel));
            tokio::time::timeout(TIMEOUT, client.request(request)).await
        } else {
            let client = Client::builder(TokioExecutor::new()).build(tls.wrap_connector(direct));
            tokio::time::timeout(TIMEOUT, client.request(request)).await
        };
        answer
            .map_err(|_| Failure::Transport("timed out".into()))?
            .map_err(|error| Failure::Transport(describe(&error)))
    }
}

/// An error with the causes under it, which is where a connection's failure is told.
fn describe(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut cause = error.source();
    while let Some(inner) = cause {
        text.push_str(": ");
        text.push_str(&inner.to_string());
        cause = inner.source();
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead as _, BufReader, Write as _};
    use std::net::TcpListener;
    use std::time::Instant;

    /// A server on a port of its own that answers its connections with `answers` in turn, one
    /// each, and counts the requests it read.
    fn serve(answers: &[&str]) -> (String, std::thread::JoinHandle<usize>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
        let url = format!(
            "http://{}/policies.json",
            listener.local_addr().expect("its address")
        );
        let answers: Vec<String> = answers.iter().map(|&answer| answer.to_owned()).collect();
        let server = std::thread::spawn(move || {
            let mut served = 0;
            for answer in answers {
                let (stream, _) = listener.accept().expect("a connection");
                let mut reader = BufReader::new(stream);
                let mut line = String::new();
                while reader.read_line(&mut line).expect("the request") > 2 {
                    line.clear();
                }
                served += 1;
                reader
                    .get_mut()
                    .write_all(answer.as_bytes())
                    .expect("the answer");
            }
            served
        });
        (url, server)
    }

    fn answer(status: &str, headers: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\r\n{body}",
            body.len()
        )
    }

    #[test]
    fn a_rate_limit_waits_the_seconds_it_asks_for_and_tries_again() {
        let limited = answer("429 Too Many Requests", "Retry-After: 1\r\n", "");
        let served = answer("200 OK", "", "{}");
        let (url, server) = serve(&[&limited, &served]);
        let fetcher = Fetcher::new().expect("a fetcher");
        let started = Instant::now();
        let body = fetcher.fetch(&url);
        let waited = started.elapsed();
        assert_eq!(body.as_deref(), Ok(&b"{}"[..]));
        assert_eq!(server.join().expect("the server"), 2);
        assert!(
            waited >= Duration::from_secs(1) && waited < FIRST_WAIT,
            "waited {waited:?}"
        );
    }

    #[test]
    fn a_server_error_with_a_date_to_wait_for_waits_the_first_wait() {
        let busy = answer(
            "503 Service Unavailable",
            "Retry-After: Wed, 21 Oct 2026 07:28:00 GMT\r\n",
            "",
        );
        let served = answer("200 OK", "", "[]");
        let (url, server) = serve(&[&busy, &served]);
        let fetcher = Fetcher::new().expect("a fetcher");
        let started = Instant::now();
        let body = fetcher.fetch(&url);
        let waited = started.elapsed();
        assert_eq!(body.as_deref(), Ok(&b"[]"[..]));
        assert_eq!(server.join().expect("the server"), 2);
        assert!(
            waited >= FIRST_WAIT && waited < FIRST_WAIT * 2,
            "waited {waited:?}"
        );
    }

    #[test]
    fn the_last_attempt_raises_its_error() {
        let busy = answer("502 Bad Gateway", "Retry-After: 0\r\n", "");
        let answers = vec![busy.as_str(); ATTEMPTS as usize];
        let (url, server) = serve(&answers);
        let mut fetcher = Fetcher::new().expect("a fetcher");
        fetcher.first_wait = Duration::from_millis(20);
        let started = Instant::now();
        let error = fetcher.fetch(&url);
        let waited = started.elapsed();
        assert_eq!(error, Err(format!("{url}: HTTP Error 502")));
        assert!(
            waited >= fetcher.first_wait * 31,
            "a wait of 0 s is none: the attempts were over after {waited:?}"
        );
        assert_eq!(server.join().expect("the server"), ATTEMPTS as usize);
    }

    #[test]
    fn a_client_error_is_not_tried_again() {
        let missing = answer("404 Not Found", "Retry-After: 0\r\n", "");
        let (url, server) = serve(&[&missing]);
        let error = Fetcher::new().expect("a fetcher").fetch(&url);
        assert_eq!(error, Err(format!("{url}: HTTP Error 404")));
        assert_eq!(server.join().expect("the server"), 1);
    }
}
