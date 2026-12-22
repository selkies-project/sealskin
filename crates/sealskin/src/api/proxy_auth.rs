// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The sign-in a reverse proxy vouches for, and the check that the proxy can be believed, as the
//! Python server's `proxy_auth` makes it.
//!
//! A proxy that authenticates users in front of this node (Authelia, Authentik, oauth2-proxy, or
//! another in forward-auth mode) names the user in `proxy_auth_user_header` and may list the
//! user's groups in `proxy_auth_groups_header`. [`believed`] says whether the headers of a request
//! count: the connection comes from an address in `trusted_proxies`, the address is not a
//! session's (sessions sit on the node's own network, so a network listed whole would otherwise
//! let a session's desktop name any user), and the proxy replaces what a visitor sends under those
//! names.
//!
//! The last is found out by a request for [`CHECK_PATH`] whose sign-in headers hold [`FORGED`],
//! which [`answer`] serves and reports on: [`check`] sends one with no credentials to the node's
//! public entrance (a proxy that authenticates answers for itself, or passes the request on without
//! the headers), and another with the cookies of a request the proxy signed in, so a header it
//! leaves to the visitor shows before that request is believed; the web app sends one from a
//! signed-in browser for a proxy whose sign-in the node cannot repeat.
//!
//! The check ends `guarded` (nothing forged arrived), `open` (a forged header arrived, to the check
//! or from a browser within [`FORGED_SECONDS`]; header sign-ins are refused), or `unreachable` (the
//! node could not reach its own entrance; header sign-ins are refused unless
//! `proxy_auth_unchecked` says to believe the proxy regardless). A `guarded` result is kept for
//! [`GUARDED_SECONDS`] and then renewed in the background by the next request; past
//! [`BELIEVED_SECONDS`] it says nothing any more and a request waits for the renewal. Any other is
//! asked again after [`RETRY_SECONDS`], so a proxy that was put right is believed at once.
//!
//! That is enough for a request that reads. One that leaves something behind (an administrator's
//! change, an application key, the groups the header names) waits for a check begun after it
//! arrived ([`confirm`]), so it never rests on what held a minute before.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use axum::http::{HeaderMap, StatusCode};
use serde_json::{Value, json};

use super::{HttpError, header_text};
use crate::server::App;

/// The path the check asks for; it answers anyone and signs nobody in.
pub const CHECK_PATH: &str = "/api/auth/proxy";
/// What the check's answer carries, telling it from a proxy's own page.
pub const MARK: &str = "proxy-check";
/// What a check request holds in the sign-in headers; no user or group has this name.
pub const FORGED: &str = "sealskin forged";
/// What a node's own check sends in them: its answer is the check's result, on whichever node it
/// arrives, and not a browser's finding to keep for [`FORGED_SECONDS`].
const ASKED: &str = "sealskin forged by the node";
/// How long a `guarded` result is kept before it is renewed.
pub const GUARDED_SECONDS: f64 = 60.0;
/// How old a `guarded` result may be for a request to count on it while it is renewed.
pub const BELIEVED_SECONDS: f64 = 2.0 * GUARDED_SECONDS;
/// How long any other result is kept before it is asked again.
pub const RETRY_SECONDS: f64 = 15.0;
/// How long a forged header that arrived from a browser keeps header sign-ins refused.
pub const FORGED_SECONDS: f64 = 300.0;
/// A test an administrator starts counts the forged headers that arrived this recently.
const FRESH_SECONDS: f64 = 10.0;
const TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Clone, Default)]
struct Outcome {
    key: Vec<String>,
    state: String,
    detail: String,
    checked: f64,
    /// When the check began.
    begun: Option<Instant>,
}

#[derive(Default)]
struct Kept {
    result: Option<Outcome>,
    /// The last check, also where its result was not kept.
    latest: Option<Outcome>,
    /// The URL of the entrance that answered last, which the next check asks first: behind a
    /// router that does not turn its own address around, the public one costs a timeout each time.
    entrance: Option<String>,
    /// The sign-in headers that arrived forged from a trusted proxy, and when.
    forged: HashMap<String, f64>,
    /// The cookies of the last request a proxy signed in, for renewing the check with.
    cookies: String,
    renewing: bool,
}

/// What this node knows of the proxy in front.
#[derive(Default)]
pub struct Check {
    kept: Mutex<Kept>,
    asking: tokio::sync::Mutex<()>,
}

impl Check {
    fn kept(&self) -> std::sync::MutexGuard<'_, Kept> {
        self.kept.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn now() -> f64 {
    crate::running::now()
}

/// Whether a proxy's header signs users in at all.
#[must_use]
pub fn enabled(app: &App) -> bool {
    !app.settings.proxy_auth_user_header.trim().is_empty()
}

/// The names of the headers a proxy signs users in with.
fn headers(app: &App) -> Vec<String> {
    [
        app.settings.proxy_auth_user_header.trim(),
        app.settings.proxy_auth_groups_header.trim(),
    ]
    .into_iter()
    .filter(|name| !name.is_empty())
    .map(str::to_owned)
    .collect()
}

/// What a request for [`CHECK_PATH`] carried when it arrived here, forged headers noted:
/// `headers` names the sign-in headers, `user` and `groups` are their values, `forged` names those
/// that arrived holding [`FORGED`], and `trusted` says whether a trusted proxy passed it on.
pub fn answer(app: &App, request: &HeaderMap) -> Value {
    let names = headers(app);
    let remote = header_text(request, "x-sealskin-remote").unwrap_or_default();
    // The mark is the proxy's alone to set: on the API port, or from a session, a stranger writes it.
    let trusted = app.via_proxy(header_text(request, "x-sealskin-secret"))
        && super::auth::trusted_proxy(app, remote)
        && !super::credentials::session_address(app, remote);
    let forged: Vec<String> = names
        .iter()
        .filter(|name| header_text(request, name).is_some_and(|value| value.contains(FORGED)))
        .cloned()
        .collect();
    let own = names
        .iter()
        .any(|name| header_text(request, name).is_some_and(|value| value.contains(ASKED)));
    if trusted && !own && !forged.is_empty() {
        if recent(app, FORGED_SECONDS).is_empty() {
            log::error!(
                "The reverse proxy passed on a forged {} header: header sign-ins are refused.",
                forged.join(", ")
            );
        }
        let at = now();
        let mut kept = app.proxy_check.kept();
        for name in &forged {
            kept.forged.insert(name.clone(), at);
        }
    }
    let value = |name: &str| {
        let name = name.trim();
        if name.is_empty() {
            String::new()
        } else {
            header_text(request, name).unwrap_or_default().to_owned()
        }
    };
    json!({
        "sealskin": MARK,
        "headers": names,
        "user": value(&app.settings.proxy_auth_user_header),
        "groups": value(&app.settings.proxy_auth_groups_header),
        "forged": forged,
        "trusted": trusted,
    })
}

/// The headers that arrived forged from a trusted proxy in the last `within` seconds.
fn recent(app: &App, within: f64) -> Vec<String> {
    let names = headers(app);
    let at = now();
    let mut found: Vec<String> = app
        .proxy_check
        .kept()
        .forged
        .iter()
        .filter(|(name, seen)| at - **seen < within && names.contains(name))
        .map(|(name, _)| name.clone())
        .collect();
    found.sort();
    found
}

/// The settings a result holds for.
fn settings_key(app: &App) -> Vec<String> {
    let mut key = headers(app);
    key.push(app.settings.trusted_proxies.clone());
    key.push(crate::server::public_url(&app.settings));
    key
}

/// A way to reach this node's entrance: its URL, the `Host` and server name it is asked under
/// where they are not the URL's own, and whether its certificate is checked.
#[derive(Debug, PartialEq, Eq)]
struct Target {
    url: String,
    host: Option<(String, String)>,
}

/// The ways to reach this node's entrance: first the public URL as a browser resolves it,
/// believed only under a certificate for that name; then each single address in
/// `trusted_proxies` under the public name, on the public port and on 443, its certificate not
/// checked since the administrator named the address.
fn targets(app: &App) -> Vec<Target> {
    let public = crate::server::public_url(&app.settings);
    let mut targets = vec![Target {
        url: format!("{public}{CHECK_PATH}"),
        host: None,
    }];
    let Ok(parsed) = url::Url::parse(&public) else {
        return targets;
    };
    let name = parsed.host_str().unwrap_or_default().to_owned();
    let port = parsed.port().unwrap_or(443);
    let netloc = match parsed.port() {
        Some(port) => format!("{name}:{port}"),
        None => name.clone(),
    };
    for entry in app.settings.trusted_proxies.split(',') {
        let Ok(address) = entry.trim().parse::<std::net::IpAddr>() else {
            continue;
        };
        let literal = match address {
            std::net::IpAddr::V6(v6) => format!("[{v6}]"),
            std::net::IpAddr::V4(v4) => v4.to_string(),
        };
        let mut ports = vec![port];
        if port != 443 {
            ports.push(443);
        }
        for candidate in ports {
            let at = if candidate == 443 {
                String::new()
            } else {
                format!(":{candidate}")
            };
            targets.push(Target {
                url: format!("https://{literal}{at}{CHECK_PATH}"),
                host: Some((netloc.clone(), name.clone())),
            });
        }
    }
    targets
}

/// The entrance's answer as a state and the sentence that explains it.
fn read(status: u16, body: &[u8]) -> (String, String) {
    let body: Option<Value> = serde_json::from_slice(body).ok();
    let Some(body) = body.filter(|body| body.get("sealskin").and_then(Value::as_str) == Some(MARK))
    else {
        return (
            "guarded".into(),
            format!("The proxy answered a request with no sign-in itself ({status})."),
        );
    };
    let forged: Vec<String> = body
        .get("forged")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(crate::yaml::python_str)
        .collect();
    if forged.is_empty() {
        return (
            "guarded".into(),
            "The proxy passes a request with no sign-in on, without the sign-in headers it carried."
                .into(),
        );
    }
    if !crate::users::truthy(body.get("trusted")) {
        return (
            "unreachable".into(),
            "The public URL does not lead through a proxy in the trusted proxies.".into(),
        );
    }
    ("open".into(), passes_on(&forged))
}

fn passes_on(forged: &[String]) -> String {
    format!(
        "The proxy passes on a {} header that a visitor can write: it does not set it for this site.",
        forged.join(", ")
    )
}

/// `GET` an address the administrator named, under the public `Host` and server name, its
/// certificate not checked: the status and body.
async fn get_unchecked(
    url: &str,
    (host, name): &(String, String),
    sent: &[(&str, String)],
) -> Result<(u16, Vec<u8>), String> {
    use http_body_util::BodyExt as _;
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let algorithms = provider.signature_verification_algorithms;
    let tls = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|error| error.to_string())?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(crate::fetch::Unchecked(algorithms)))
        .with_no_client_auth();
    let server =
        rustls_pki_types::ServerName::try_from(name.clone()).map_err(|error| error.to_string())?;
    let mut http = hyper_util::client::legacy::connect::HttpConnector::new();
    http.enforce_http(false);
    // As asyncio's transports under httpx.
    http.set_nodelay(true);
    let connector = hyper_rustls::HttpsConnectorBuilder::new()
        .with_tls_config(tls)
        .https_only()
        .with_server_name_resolver(hyper_rustls::FixedServerNameResolver::new(server))
        .enable_http1()
        .wrap_connector(crate::fetch::EnvConnector::new(http));
    let client = hyper_util::client::legacy::Client::builder(hyper_util::rt::TokioExecutor::new())
        .build::<_, http_body_util::Empty<axum::body::Bytes>>(connector);
    let mut request = axum::http::Request::get(url)
        .header("host", host)
        .header("user-agent", "python-httpx/0.29.0");
    for (name, value) in sent {
        request = request.header(*name, value);
    }
    let request = request
        .body(http_body_util::Empty::new())
        .map_err(|error| error.to_string())?;
    let response = client
        .request(request)
        .await
        .map_err(|error| crate::fetch::describe(&error))?;
    let status = response.status().as_u16();
    let body = response
        .into_body()
        .collect()
        .await
        .map_err(|error| error.to_string())?
        .to_bytes();
    Ok((status, body.to_vec()))
}

async fn ask(target: &Target, sent: &[(&str, String)]) -> Result<(u16, Vec<u8>), String> {
    let asked = async {
        match &target.host {
            None => crate::fetch::get(&target.url, false, TIMEOUT, "", sent, None)
                .await
                .map(|answer| (answer.status, answer.body)),
            Some(host) => get_unchecked(&target.url, host, sent).await,
        }
    };
    tokio::time::timeout(TIMEOUT, asked)
        .await
        .map_err(|_| "timed out".to_owned())?
}

/// The ways to reach the entrance, the one at `first` before the others.
fn ordered(mut targets: Vec<Target>, first: Option<&str>) -> Vec<Target> {
    targets.sort_by_key(|target| Some(target.url.as_str()) != first);
    targets
}

/// Ask the entrance, the one at `entrance` first: the state, its explanation, and the URL that
/// answered. With `cookies`, those of a request the proxy signed in, one that carries them is sent
/// beside the one with no credentials, and counts where that one finds the proxy guarded.
async fn probe(
    app: &App,
    cookies: &str,
    entrance: Option<&str>,
) -> (String, String, Option<String>) {
    let mut sent: Vec<(&str, String)> = Vec::new();
    let names = headers(app);
    for name in &names {
        sent.push((name.as_str(), ASKED.to_owned()));
    }
    sent.push(("accept", "application/json".to_owned()));
    let mut signed_in = sent.clone();
    signed_in.push(("cookie", cookies.to_owned()));
    let mut failure = "no public URL".to_owned();
    for target in ordered(targets(app), entrance) {
        // Side by side, since a change waits for both.
        let (first, second) = tokio::join!(ask(&target, &sent), async {
            if cookies.is_empty() {
                None
            } else {
                Some(ask(&target, &signed_in).await)
            }
        });
        let first = match first {
            Ok((status, body)) => read(status, &body),
            Err(why) => {
                failure = format!("{}: {why}", target.url);
                continue;
            }
        };
        if first.0 == "guarded" {
            match second {
                Some(Ok((status, body))) => {
                    let found = read(status, &body);
                    if found.0 == "open" {
                        return (found.0, found.1, Some(target.url));
                    }
                }
                Some(Err(why)) => {
                    failure = format!("{}: {why}", target.url);
                    continue;
                }
                None => {}
            }
        }
        return (first.0, first.1, Some(target.url));
    }
    (
        "unreachable".into(),
        format!("This node could not reach its own entrance ({failure})."),
        None,
    )
}

fn view(outcome: &Outcome) -> Value {
    json!({ "state": outcome.state, "detail": outcome.detail, "checked": outcome.checked })
}

/// Run the check and keep its result, logging a change of state. Where `confirming` a single
/// request, an entrance that did not answer refuses that request alone: a `guarded` result still
/// young enough to count goes on counting.
async fn store(app: &App, key: Vec<String>, confirming: bool) -> Outcome {
    let begun = Some(Instant::now());
    let (cookies, entrance) = {
        let kept = app.proxy_check.kept();
        (kept.cookies.clone(), kept.entrance.clone())
    };
    let (found, detail, entrance) = probe(app, &cookies, entrance.as_deref()).await;
    let outcome = Outcome {
        key: key.clone(),
        state: found.clone(),
        detail: detail.clone(),
        checked: now(),
        begun,
    };
    let mut kept = app.proxy_check.kept();
    kept.entrance = entrance;
    kept.latest = Some(outcome.clone());
    let counts = kept.result.as_ref().is_some_and(|known| {
        known.key == key
            && known.state == "guarded"
            && (0.0..=BELIEVED_SECONDS).contains(&(now() - known.checked))
    });
    if confirming && found == "unreachable" && counts {
        log::warn!("Reverse proxy sign-in check for a change: {found}. {detail}");
        return outcome;
    }
    let changed = kept
        .result
        .as_ref()
        .is_none_or(|known| known.state != found || known.key != key);
    if changed {
        if found == "guarded" {
            log::info!("Reverse proxy sign-in check: {found}. {detail}");
        } else {
            log::error!("Reverse proxy sign-in check: {found}. {detail}");
        }
    }
    kept.result = Some(outcome.clone());
    outcome
}

/// The state of the proxy check: `{state, detail, checked}`, `state` `off` where no header signs
/// users in, else `guarded`, `open`, or `unreachable`. `fresh` asks the entrance now and counts of
/// the forged headers browsers sent only those of the last moments, when the web app's test sent
/// its own; `cookies` are the request's at hand where a proxy signed it in, kept for the checks
/// that follow.
pub async fn check(app: &Arc<App>, fresh: bool, cookies: &str) -> Value {
    if !enabled(app) {
        return json!({ "state": "off", "detail": "", "checked": 0.0 });
    }
    let again = {
        let mut kept = app.proxy_check.kept();
        // A check made with no sign-in at hand says less: the first request that brings one asks again.
        let again = fresh || (!cookies.is_empty() && kept.cookies.is_empty());
        if !cookies.is_empty() {
            cookies.clone_into(&mut kept.cookies);
        }
        again
    };
    let forged = recent(app, if fresh { FRESH_SECONDS } else { FORGED_SECONDS });
    if fresh {
        let at = now();
        let mut kept = app.proxy_check.kept();
        kept.forged = forged.iter().map(|name| (name.clone(), at)).collect();
        // An administrator's test tries every way again, the public URL first.
        kept.entrance = None;
    }
    if !forged.is_empty() {
        let checked = app
            .proxy_check
            .kept()
            .forged
            .values()
            .copied()
            .fold(0.0, f64::max);
        return json!({ "state": "open", "detail": passes_on(&forged), "checked": checked });
    }
    let key = settings_key(app);
    let kept = app
        .proxy_check
        .kept()
        .result
        .clone()
        .filter(|outcome| outcome.key == key);
    if let Some(kept) = kept.filter(|_| !again) {
        let age = now() - kept.checked;
        let guarded = kept.state == "guarded";
        // A clock set back leaves a result from the future, whose age is unknown.
        if guarded && (0.0..=BELIEVED_SECONDS).contains(&age) {
            // A request is not held up to confirm what held a minute ago.
            let renew = age > GUARDED_SECONDS
                && !std::mem::replace(&mut app.proxy_check.kept().renewing, true);
            if renew {
                let renewed = app.clone();
                tokio::spawn(async move {
                    let _asking = renewed.proxy_check.asking.lock().await;
                    store(&renewed, settings_key(&renewed), false).await;
                    renewed.proxy_check.kept().renewing = false;
                });
            }
            return view(&kept);
        }
        if !guarded && age <= RETRY_SECONDS {
            return view(&kept);
        }
    }
    let asked = now();
    let _asking = app.proxy_check.asking.lock().await;
    let stale = app
        .proxy_check
        .kept()
        .result
        .as_ref()
        .is_none_or(|outcome| outcome.key != key || !(asked..=now()).contains(&outcome.checked));
    if stale {
        store(app, key, false).await;
    }
    let kept = app.proxy_check.kept().result.clone().unwrap_or_default();
    view(&kept)
}

/// Whether the sign-in headers of a request that arrived from `address` with `cookies` count.
pub async fn believed(app: &Arc<App>, address: &str, cookies: &str) -> bool {
    if !enabled(app)
        || !super::auth::trusted_proxy(app, address)
        || super::credentials::session_address(app, address)
    {
        return false;
    }
    if app.settings.proxy_auth_unchecked {
        return true;
    }
    check(app, false, cookies).await["state"] == "guarded"
}

/// Have the proxy confirmed by a check that began after `arrived`, for a request it signed in that
/// leaves something behind. Requests that wait together share one check.
///
/// # Errors
///
/// 403 with the reason where the proxy is open or the entrance did not answer.
pub async fn confirm(app: &Arc<App>, cookies: &str, arrived: Instant) -> Result<(), HttpError> {
    if app.settings.proxy_auth_unchecked {
        return Ok(());
    }
    if !cookies.is_empty() {
        cookies.clone_into(&mut app.proxy_check.kept().cookies);
    }
    let key = settings_key(app);
    let _asking = app.proxy_check.asking.lock().await;
    let latest = app.proxy_check.kept().latest.clone().filter(|outcome| {
        outcome.key == key && outcome.begun.is_some_and(|begun| begun >= arrived)
    });
    let outcome = match latest {
        Some(outcome) => outcome,
        None => store(app, key, true).await,
    };
    let why = if outcome.state == "open" || !recent(app, FORGED_SECONDS).is_empty() {
        "The reverse proxy passes on sign-in headers a visitor can write, so this change was refused."
    } else if outcome.state == "guarded" {
        return Ok(());
    } else {
        "The server could not reach its own public address to confirm the reverse proxy's sign-in, \
         so this change was refused. Try again; the server's log has the reason."
    };
    Err(HttpError::new(StatusCode::FORBIDDEN, why))
}

#[cfg(test)]
pub(super) mod tests {
    //! `test_cluster.py`'s cases of the proxy's header sign-in and its check, against a stand-in
    //! entrance on loopback as the public URL.

    use std::sync::{Arc, Mutex};

    use super::super::Shared;
    use super::super::tests::{call_full, start_with, web};
    use super::*;

    fn forged_at(app: &App, name: &str, at: f64) {
        app.proxy_check.kept().forged.insert(name.to_owned(), at);
    }

    fn state_of(app: &App) -> Option<(String, String)> {
        app.proxy_check
            .kept()
            .result
            .as_ref()
            .map(|outcome| (outcome.state.clone(), outcome.detail.clone()))
    }

    fn target_urls(app: &App) -> Vec<String> {
        targets(app).into_iter().map(|target| target.url).collect()
    }

    /// The node's public entrance as a proxy answers the check: `signs_in` sends a visitor to its
    /// own page, `passes_on` lets both headers through as written, `drops` lets the request
    /// through without them, `cookie` lets the groups header through for a signed-in visitor
    /// alone, `hangs` never answers. The requests it saw, as text.
    pub(in crate::api) async fn entrance(mode: &'static str) -> (u16, Arc<Mutex<Vec<String>>>) {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a port");
        let port = listener.local_addr().expect("an address").port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let kept = seen.clone();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut request = vec![0u8; 8192];
                let read = stream.read(&mut request).await.unwrap_or_default();
                let text = String::from_utf8_lossy(&request[..read]).to_lowercase();
                kept.lock().expect("seen").push(text.clone());
                let forged = |names: &[&str]| {
                    json!({ "sealskin": MARK, "forged": names, "trusted": true }).to_string()
                };
                if mode == "hangs" {
                    tokio::spawn(async move {
                        let _open = stream;
                        std::future::pending::<()>().await;
                    });
                    continue;
                }
                let (status, body) = match mode {
                    "passes_on" => ("200 OK", forged(&["Remote-User", "Remote-Groups"])),
                    "drops" => ("200 OK", forged(&[])),
                    "cookie" if text.contains("\r\ncookie: authelia_session=valid") => {
                        ("200 OK", forged(&["Remote-Groups"]))
                    }
                    "cookie" => ("401 Unauthorized", String::new()),
                    _ => ("302 Found", String::new()),
                };
                let head = format!(
                    "HTTP/1.1 {status}\r\nlocation: https://auth.example/\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes()).await;
                let _ = stream.write_all(body.as_bytes()).await;
            }
        });
        (port, seen)
    }

    /// A node whose sign-ins come through a proxy at 10.0.0.0/8 naming the user in `Remote-User`
    /// and the groups in `Remote-Groups`, its public URL the entrance on `port`.
    pub(in crate::api) fn node(state: &std::path::Path, port: u16, own: &[(&str, &str)]) -> Shared {
        let public = format!("http://127.0.0.1:{port}");
        let mut settings = own.to_vec();
        settings.extend([
            ("proxy_auth_user_header", "Remote-User"),
            ("proxy_auth_groups_header", "Remote-Groups"),
            ("trusted_proxies", "10.0.0.0/8"),
            ("sso_admin_group", "admins"),
            ("public_url", public.as_str()),
        ]);
        start_with(state, &settings)
    }

    pub(in crate::api) fn named(app: &Shared) -> Vec<(&'static str, String)> {
        let mut headers = web(app);
        headers.extend([
            ("remote-user", "alice".to_owned()),
            ("remote-groups", "staff, admins".to_owned()),
            ("x-sealskin-remote", "10.1.2.3".to_owned()),
        ]);
        headers
    }

    pub(in crate::api) fn with(
        headers: &[(&'static str, String)],
        name: &'static str,
        value: &str,
    ) -> Vec<(&'static str, String)> {
        let mut changed: Vec<(&'static str, String)> = headers
            .iter()
            .filter(|(held, _)| *held != name)
            .cloned()
            .collect();
        changed.push((name, value.to_owned()));
        changed
    }

    async fn status(app: &Shared, headers: &[(&'static str, String)]) -> (StatusCode, Value) {
        let (status, _, answer) = call_full(app, "POST", "/api/admin/status", headers, "{}").await;
        (status, answer)
    }

    fn provider_groups(app: &Shared, username: &str) -> Value {
        let user = app.users.read().expect("the users").get(username);
        user.and_then(|user| user.settings)
            .and_then(|settings| settings.get("provider_groups").cloned())
            .unwrap_or(Value::Null)
    }

    #[tokio::test]
    async fn a_trusted_proxy_signs_users_in_and_no_one_else_can_name_one() {
        let (port, _) = entrance("signs_in").await;
        let state = tempfile::tempdir().expect("a directory");
        let app = node(
            state.path(),
            port,
            &[("proxy_auth_logout_url", "https://auth.example/logout")],
        );
        let elsewhere = with(&named(&app), "x-sealskin-remote", "203.0.113.9");
        assert_eq!(status(&app, &elsewhere).await.0, StatusCode::UNAUTHORIZED);
        let (code, answer) = status(&app, &named(&app)).await;
        assert_eq!(code, StatusCode::OK, "{answer}");
        assert_eq!(
            (&answer["username"], &answer["is_admin"], &answer["via"]),
            (&json!("alice"), &json!(true), &json!("proxy"))
        );
        assert_eq!(answer["sign_out_url"], "https://auth.example/logout");
        assert_eq!(provider_groups(&app, "alice"), json!(["admins", "staff"]));
        let forged: Vec<(&'static str, String)> = named(&app)
            .into_iter()
            .filter(|(name, _)| *name != "x-sealskin-secret")
            .collect();
        let refused = status(&app, &forged).await.0;
        assert!(
            matches!(refused, StatusCode::BAD_REQUEST | StatusCode::UNAUTHORIZED),
            "{refused}"
        );
        // Whichever way the proxy separates the groups.
        let barred = with(&named(&app), "remote-groups", "staff|admins");
        assert_eq!(status(&app, &barred).await.1["is_admin"], true);
        // A retried request of one proxy user is never answered for another.
        let retry = with(
            &named(&app),
            "x-idempotency-key",
            "11111111-2222-3333-4444-555555555555",
        );
        let (_, first) = status(&app, &retry).await;
        assert_eq!(first["username"], "alice");
        let bob = with(
            &with(&retry, "remote-user", "bob"),
            "remote-groups",
            "staff",
        );
        let (code, answer) = status(&app, &bob).await;
        assert!(
            code != StatusCode::OK || answer["username"] == "bob",
            "bob is not handed alice's answer"
        );
        assert_eq!(status(&app, &retry).await.1, first);
    }

    #[tokio::test]
    async fn a_proxy_that_passes_a_visitors_own_header_on_signs_nobody_in() {
        let (port, seen) = entrance("passes_on").await;
        let state = tempfile::tempdir().expect("a directory");
        let app = node(state.path(), port, &[]);
        assert_eq!(status(&app, &named(&app)).await.0, StatusCode::UNAUTHORIZED);
        assert_eq!(
            state_of(&app).map(|(state, _)| state).as_deref(),
            Some("open")
        );
        let asked = seen.lock().expect("seen")[0].clone();
        assert!(
            asked.contains("remote-user: sealskin forged")
                && asked.contains("remote-groups: sealskin forged")
        );
        let unchecked = tempfile::tempdir().expect("a directory");
        let app = node(unchecked.path(), port, &[("proxy_auth_unchecked", "true")]);
        assert_eq!(status(&app, &named(&app)).await.0, StatusCode::OK);
        let (drops, _) = entrance("drops").await;
        let believed = tempfile::tempdir().expect("a directory");
        let app = node(believed.path(), drops, &[]);
        assert_eq!(status(&app, &named(&app)).await.0, StatusCode::OK);
    }

    #[tokio::test]
    async fn a_node_that_cannot_reach_its_entrance_believes_the_proxy_only_when_told_to() {
        let closed = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|listener| listener.local_addr())
            .expect("a port")
            .port();
        let state = tempfile::tempdir().expect("a directory");
        let app = node(state.path(), closed, &[]);
        assert_eq!(status(&app, &named(&app)).await.0, StatusCode::UNAUTHORIZED);
        assert_eq!(
            state_of(&app).map(|(state, _)| state).as_deref(),
            Some("unreachable")
        );
        let unchecked = tempfile::tempdir().expect("a directory");
        let app = node(
            unchecked.path(),
            closed,
            &[("proxy_auth_unchecked", "true")],
        );
        assert_eq!(status(&app, &named(&app)).await.0, StatusCode::OK);
        // The public URL first, then the one address named alone, under the public name.
        let listed = tempfile::tempdir().expect("a directory");
        let app = start_with(
            listed.path(),
            &[
                ("proxy_auth_user_header", "Remote-User"),
                ("trusted_proxies", "10.0.0.0/8, 10.1.2.3"),
                ("public_url", "https://sealskin.example"),
            ],
        );
        assert_eq!(
            target_urls(&app),
            [
                "https://sealskin.example/api/auth/proxy",
                "https://10.1.2.3/api/auth/proxy"
            ]
        );
    }

    #[tokio::test]
    async fn a_session_on_a_trusted_network_cannot_name_a_user_and_no_groups_come_unnamed() {
        let (port, _) = entrance("signs_in").await;
        let state = tempfile::tempdir().expect("a directory");
        let app = node(state.path(), port, &[]);
        app.sessions.write().expect("the sessions").insert(
            "123e4567-e89b-12d3-a456-426614174000".into(),
            json!({ "ip": "10.1.2.3" }),
        );
        assert_eq!(status(&app, &named(&app)).await.0, StatusCode::UNAUTHORIZED);
        let other = with(&named(&app), "x-sealskin-remote", "10.1.2.4");
        assert_eq!(status(&app, &other).await.0, StatusCode::OK);
        let ungrouped = tempfile::tempdir().expect("a directory");
        let app = node(ungrouped.path(), port, &[("proxy_auth_groups_header", " ")]);
        let (code, answer) = status(&app, &named(&app)).await;
        assert_eq!((code, &answer["is_admin"]), (StatusCode::OK, &json!(false)));
    }

    #[tokio::test]
    async fn the_check_path_says_what_arrived_and_a_forged_groups_header_ends_header_sign_ins() {
        let (port, _) = entrance("signs_in").await;
        let state = tempfile::tempdir().expect("a directory");
        let app = node(state.path(), port, &[]);
        let via = vec![("x-sealskin-secret", app.proxy_secret.clone())];
        let asked = |headers: Vec<(&'static str, String)>| {
            let app = app.clone();
            async move { call_full(&app, "GET", CHECK_PATH, &headers, "").await.2 }
        };
        let mallory = with(
            &with(&via, "remote-user", "mallory"),
            "x-sealskin-remote",
            "10.1.2.3",
        );
        assert_eq!(
            asked(mallory).await,
            json!({
                "sealskin": "proxy-check", "headers": ["Remote-User", "Remote-Groups"], "user": "mallory",
                "groups": "", "forged": [], "trusted": true,
            })
        );
        let stranger = with(&via, "x-sealskin-remote", "203.0.113.9");
        assert_eq!(asked(stranger).await["trusted"], false);
        // On the API port the mark is anyone's to write, so it says nothing.
        let api_port = vec![("x-sealskin-remote", "10.1.2.3".to_owned())];
        assert_eq!(asked(api_port).await["trusted"], false);
        assert_eq!(status(&app, &named(&app)).await.0, StatusCode::OK);
        // The web app's request from a signed-in browser: the proxy set the user and passed the groups on.
        let forged = with(
            &with(&with(&via, "remote-user", "alice"), "remote-groups", FORGED),
            "x-sealskin-remote",
            "10.1.2.3",
        );
        assert_eq!(
            asked(forged.clone()).await["forged"],
            json!(["Remote-Groups"])
        );
        assert_eq!(status(&app, &named(&app)).await.0, StatusCode::UNAUTHORIZED);
        // The same from anywhere but a trusted proxy, or past this node's proxy, says nothing.
        let fresh = tempfile::tempdir().expect("a directory");
        let app = node(fresh.path(), port, &[]);
        let via = vec![("x-sealskin-secret", app.proxy_secret.clone())];
        let elsewhere = with(
            &with(&with(&via, "remote-user", "alice"), "remote-groups", FORGED),
            "x-sealskin-remote",
            "203.0.113.9",
        );
        call_full(&app, "GET", CHECK_PATH, &elsewhere, "").await;
        let unproxied: Vec<(&'static str, String)> = forged
            .into_iter()
            .filter(|(name, _)| *name != "x-sealskin-secret")
            .collect();
        call_full(&app, "GET", CHECK_PATH, &unproxied, "").await;
        assert_eq!(status(&app, &named(&app)).await.0, StatusCode::OK);
    }

    /// Users with groups on their record, and the headers that name them.
    async fn known(app: &Shared, username: &str, groups: &str) -> Vec<(&'static str, String)> {
        let listed: Vec<String> = groups.split(',').map(str::to_owned).collect();
        app.users
            .write()
            .expect("the users")
            .ensure_user(username, "proxy", "", &listed, true, false)
            .expect("a user");
        with(
            &with(&named(app), "remote-user", username),
            "remote-groups",
            groups,
        )
    }

    #[tokio::test]
    async fn what_outlives_a_request_waits_for_the_proxy_to_be_asked_and_reads_do_not() {
        let (port, _) = entrance("passes_on").await;
        let state = tempfile::tempdir().expect("a directory");
        let app = node(state.path(), port, &[]);
        let alice = known(&app, "alice", "admins").await;
        let bob = known(&app, "bob", "staff").await;
        let key = r#"{"name": "phone"}"#;
        let cases = [
            ("a user's key", "POST", "/api/keys", &bob, key),
            (
                "an administrator's change",
                "POST",
                "/api/admin/groups",
                &alice,
                r#"{"name": "g", "settings": {}}"#,
            ),
        ];
        for (what, method, path, headers, body) in cases {
            // The guard went a moment after a check that is still believed.
            guarded_since(&app, 1.0);
            assert_eq!(status(&app, headers).await.0, StatusCode::OK, "{what}");
            let (code, _, answer) = call_full(&app, method, path, headers, body).await;
            assert_eq!(code, StatusCode::FORBIDDEN, "{what}: {answer}");
            assert!(
                answer["detail"]
                    .as_str()
                    .is_some_and(|why| why.contains("visitor can write"))
            );
        }
        assert!(app.users.read().expect("the users").groups().is_empty());
        // Groups the record does not have, and a user it does not know, by a request that reads.
        for forged in [
            with(&bob, "remote-groups", "admins"),
            with(&bob, "remote-user", "carol"),
        ] {
            guarded_since(&app, 1.0);
            assert_eq!(status(&app, &forged).await.0, StatusCode::FORBIDDEN);
        }
        assert_eq!(provider_groups(&app, "bob"), json!(["staff"]));
        assert!(app.users.read().expect("the users").get("carol").is_none());
    }

    #[tokio::test]
    async fn changes_that_come_together_share_a_check_and_reads_ask_for_none() {
        let (port, seen) = entrance("signs_in").await;
        let state = tempfile::tempdir().expect("a directory");
        let app = node(state.path(), port, &[]);
        let bob = known(&app, "bob", "staff").await;
        guarded_since(&app, 1.0);
        for _ in 0..3 {
            assert_eq!(status(&app, &bob).await.0, StatusCode::OK);
        }
        assert_eq!(seen.lock().expect("seen").len(), 0);
        let wakes = (0..8).map(|_| call_full(&app, "POST", "/api/keys/wake", &bob, ""));
        let answers = futures_util::future::join_all(wakes).await;
        assert!(answers.iter().all(|(code, _, _)| *code == StatusCode::OK));
        // The first began before the others arrived, which then share the next.
        assert_eq!(seen.lock().expect("seen").len(), 2);
    }

    #[tokio::test]
    async fn an_entrance_that_does_not_answer_refuses_the_change_and_says_why() {
        let closed = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|listener| listener.local_addr())
            .expect("a port")
            .port();
        let state = tempfile::tempdir().expect("a directory");
        let app = node(state.path(), closed, &[]);
        let bob = known(&app, "bob", "staff").await;
        guarded_since(&app, 1.0);
        let made = call_full(&app, "POST", "/api/keys", &bob, r#"{"name": "phone"}"#).await;
        assert_eq!(made.0, StatusCode::FORBIDDEN);
        assert!(
            made.2["detail"]
                .as_str()
                .is_some_and(|why| why.contains("public address"))
        );
        // Nothing else is refused for it.
        assert_eq!(status(&app, &bob).await.0, StatusCode::OK);
        let told = tempfile::tempdir().expect("a directory");
        let app = node(told.path(), closed, &[("proxy_auth_unchecked", "true")]);
        let bob = known(&app, "bob", "staff").await;
        let made = call_full(&app, "POST", "/api/keys", &bob, r#"{"name": "phone"}"#).await;
        assert_eq!(made.0, StatusCode::CREATED);
    }

    #[test]
    fn the_entrance_that_answered_last_is_asked_first() {
        let target = |url: &str| Target {
            url: url.into(),
            host: None,
        };
        let urls = |first: Option<&str>| -> Vec<String> {
            ordered(vec![target("a"), target("b"), target("c")], first)
                .into_iter()
                .map(|target| target.url)
                .collect()
        };
        assert_eq!(urls(None), ["a", "b", "c"]);
        assert_eq!(urls(Some("b")), ["b", "a", "c"]);
        assert_eq!(urls(Some("gone")), ["a", "b", "c"]);
    }

    /// The node found its proxy guarded `age` seconds ago.
    pub(in crate::api) fn guarded_since(app: &App, age: f64) {
        app.proxy_check.kept().result = Some(Outcome {
            key: settings_key(app),
            state: "guarded".into(),
            detail: String::new(),
            checked: now() - age,
            begun: None,
        });
    }

    #[tokio::test]
    async fn a_proxy_that_lost_its_guard_while_nobody_was_there_is_asked_before_it_is_believed() {
        let (port, seen) = entrance("passes_on").await;
        // The clock set back since makes the result one of the future.
        for age in [BELIEVED_SECONDS + 1.0, 86_400.0, -3600.0] {
            let state = tempfile::tempdir().expect("a directory");
            let app = node(state.path(), port, &[]);
            guarded_since(&app, age);
            assert_eq!(
                status(&app, &named(&app)).await.0,
                StatusCode::UNAUTHORIZED,
                "{age}"
            );
            assert!(app.users.read().expect("the users").get("alice").is_none());
        }
        assert_eq!(seen.lock().expect("seen").len(), 3);
        // One in use is confirmed behind the request, and refused by the next one.
        let state = tempfile::tempdir().expect("a directory");
        let app = node(state.path(), port, &[]);
        let alice = known(&app, "alice", "staff").await;
        guarded_since(&app, GUARDED_SECONDS + 1.0);
        assert_eq!(status(&app, &alice).await.0, StatusCode::OK);
        for _ in 0..200 {
            if state_of(&app).is_some_and(|(state, _)| state == "open") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(status(&app, &alice).await.0, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn requests_that_wait_for_the_proxy_to_be_asked_share_one_answer() {
        let (port, seen) = entrance("signs_in").await;
        let state = tempfile::tempdir().expect("a directory");
        let app = node(state.path(), port, &[]);
        guarded_since(&app, BELIEVED_SECONDS + 1.0);
        let headers = known(&app, "alice", "staff").await;
        let answers = futures_util::future::join_all((0..8).map(|_| status(&app, &headers))).await;
        assert!(answers.iter().all(|(code, _)| *code == StatusCode::OK));
        assert_eq!(seen.lock().expect("seen").len(), 1);
    }

    #[tokio::test]
    async fn a_renewal_that_hangs_does_not_keep_an_old_result_alive() {
        let (port, seen) = entrance("hangs").await;
        let state = tempfile::tempdir().expect("a directory");
        let app = node(state.path(), port, &[]);
        let alice = known(&app, "alice", "staff").await;
        guarded_since(&app, GUARDED_SECONDS + 1.0);
        assert_eq!(status(&app, &alice).await.0, StatusCode::OK);
        guarded_since(&app, BELIEVED_SECONDS + 1.0);
        assert_eq!(status(&app, &alice).await.0, StatusCode::UNAUTHORIZED);
        assert_eq!(
            state_of(&app).map(|(state, _)| state).as_deref(),
            Some("unreachable")
        );
        assert_eq!(seen.lock().expect("seen").len(), 1);
    }

    #[tokio::test]
    async fn a_proxy_put_right_is_believed_at_the_next_check() {
        let (port, seen) = entrance("passes_on").await;
        let state = tempfile::tempdir().expect("a directory");
        let app = node(state.path(), port, &[]);
        assert_eq!(status(&app, &named(&app)).await.0, StatusCode::UNAUTHORIZED);
        // The check the proxy passed on arrives here with what it was sent with.
        let sent = seen.lock().expect("seen")[0].clone();
        let mut arrived = vec![
            ("x-sealskin-secret", app.proxy_secret.clone()),
            ("x-sealskin-remote", "10.1.2.3".to_owned()),
        ];
        for name in ["remote-user", "remote-groups"] {
            let value = sent
                .lines()
                .find_map(|line| line.strip_prefix(name)?.strip_prefix(": "))
                .expect("sent");
            arrived.push((name, value.to_owned()));
        }
        let (_, _, answer) = call_full(&app, "GET", CHECK_PATH, &arrived, "").await;
        assert_eq!(answer["forged"], json!(["Remote-User", "Remote-Groups"]));
        // The proxy is put right, and the failing result is old enough to ask again.
        let (mended, _) = entrance("signs_in").await;
        let mended = node(state.path(), mended, &[]);
        {
            let mut kept = mended.proxy_check.kept();
            kept.forged = app.proxy_check.kept().forged.clone();
            kept.result = Some(Outcome {
                key: settings_key(&mended),
                state: "open".into(),
                detail: String::new(),
                checked: now() - RETRY_SECONDS - 1.0,
                begun: None,
            });
        }
        assert_eq!(status(&mended, &named(&mended)).await.0, StatusCode::OK);
    }

    #[tokio::test]
    async fn a_test_counts_only_the_forged_headers_of_its_own_moment() {
        let (port, _) = entrance("signs_in").await;
        let state = tempfile::tempdir().expect("a directory");
        let app = node(state.path(), port, &[]);
        forged_at(&app, "Remote-Groups", crate::running::now() - 60.0);
        assert_eq!(check(&app, false, "").await["state"], "open");
        assert_eq!(check(&app, true, "").await["state"], "guarded");
        forged_at(&app, "Remote-Groups", crate::running::now());
        assert_eq!(check(&app, true, "").await["state"], "open");
    }

    #[tokio::test]
    async fn the_first_request_a_proxy_signed_in_has_the_proxy_tried_with_its_cookies() {
        let (port, seen) = entrance("cookie").await;
        let state = tempfile::tempdir().expect("a directory");
        let app = node(state.path(), port, &[]);
        let claimed = with(
            &with(&named(&app), "remote-groups", "admins"),
            "cookie",
            "authelia_session=valid",
        );
        assert_eq!(status(&app, &claimed).await.0, StatusCode::UNAUTHORIZED);
        let (found, detail) = state_of(&app).expect("checked");
        assert_eq!(found, "open");
        assert!(detail.contains("Remote-Groups"), "{detail}");
        assert_eq!(seen.lock().expect("seen").len(), 2);
    }

    #[tokio::test]
    async fn a_proxys_groups_are_read_whichever_way_it_separates_them() {
        let (port, _) = entrance("signs_in").await;
        let state = tempfile::tempdir().expect("a directory");
        let app = node(state.path(), port, &[]);
        let barred = with(&named(&app), "remote-groups", "staff|admins");
        let (code, answer) = status(&app, &barred).await;
        assert_eq!((code, &answer["is_admin"]), (StatusCode::OK, &json!(true)));
        assert_eq!(provider_groups(&app, "alice"), json!(["admins", "staff"]));
    }

    #[tokio::test]
    async fn no_groups_are_taken_from_a_proxy_until_a_header_is_named() {
        let (port, _) = entrance("signs_in").await;
        let state = tempfile::tempdir().expect("a directory");
        let app = node(state.path(), port, &[("proxy_auth_groups_header", "")]);
        let (code, answer) = status(&app, &named(&app)).await;
        assert_eq!((code, &answer["is_admin"]), (StatusCode::OK, &json!(false)));
    }
}
