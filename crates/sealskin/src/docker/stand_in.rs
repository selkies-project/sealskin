// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A stand-in Docker engine on a loopback port, for the cases that need images: it holds images by
//! reference, pulls and exports by what a case set, and builds by recording the request. It keeps
//! every call, and a case answers the calls on its containers and execs itself
//! ([`Engine::on_call`]). While
//! one runs, [`super::client`] reaches it rather than the node's engine on the thread of the case
//! that started it, whose runtime runs every task the case spawns.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::response::{IntoResponse as _, Response};
use serde_json::{Value, json};

/// A build the stand-in made: its labels and context member names.
#[derive(Clone, Debug)]
pub(crate) struct Built {
    pub labels: Value,
    pub names: Vec<String>,
}

/// A call the stand-in got: its method, its path under the API version, its query, and its JSON
/// body.
#[derive(Clone, Debug)]
pub(crate) struct Call {
    pub method: String,
    pub path: String,
    pub query: String,
    pub body: Option<Value>,
}

/// What a case answers a call with in place of the stand-in: a status with JSON or text, an empty
/// 200 once the gate has a permit, or no answer at all.
pub(crate) enum Reply {
    Json(u16, Value),
    Text(u16, String),
    Held(Arc<tokio::sync::Semaphore>),
    Silence,
}

/// A case's answer to a call, none to leave it to the stand-in.
pub(crate) type OnCall = Box<dyn Fn(&Call) -> Option<Reply> + Send>;

/// What the stand-in holds and was asked.
#[derive(Default)]
pub(crate) struct Engine {
    /// The version names Podman's components, not Docker's.
    pub podman: bool,
    /// The engine's own version, beside its API's.
    pub release: &'static str,
    /// The API version it names, 1.45 where empty.
    pub api: &'static str,
    /// The commands run in its containers, in order, and how many of the first ones fail.
    pub commands: Vec<Value>,
    pub failing_commands: usize,
    /// Every call, in order.
    pub calls: Vec<Call>,
    /// Answers a call before the stand-in does, where it has an answer: the containers and execs
    /// of a case.
    pub on_call: Option<OnCall>,
    /// The id of each image by reference.
    pub images: HashMap<String, String>,
    /// The id a pull gives an image it lacks; none fails the pull.
    pub pulled: Option<String>,
    pub pulls: usize,
    /// What an export of each path gives, whatever the image.
    pub archives: HashMap<String, Vec<u8>>,
    pub exports: usize,
    pub built: Vec<Built>,
    /// Builds fail with this error.
    pub failing: Option<String>,
    /// Inspections of images close the connection unanswered, as an engine that went away.
    pub away: bool,
    /// Run at each inspection of an image.
    pub on_inspect: Option<Box<dyn Fn() + Send>>,
}

/// A running stand-in, reached by [`super::client`] until it is dropped.
pub(crate) struct Running {
    pub engine: Arc<Mutex<Engine>>,
}

impl Running {
    pub fn held(&self) -> MutexGuard<'_, Engine> {
        self.engine.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        super::STAND_IN.set(None);
    }
}

/// Serve a stand-in holding `engine`.
pub(crate) async fn start(engine: Engine) -> Running {
    let engine = Arc::new(Mutex::new(engine));
    let served = Arc::clone(&engine);
    let router = axum::Router::new().fallback(move |request: Request<Body>| {
        let engine = Arc::clone(&served);
        async move { answer(&engine, request).await }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a port");
    let address = listener.local_addr().expect("an address").to_string();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    super::STAND_IN.set(Some(address));
    Running { engine }
}

fn decoded(text: &str) -> String {
    percent_encoding::percent_decode_str(&text.replace('+', " "))
        .decode_utf8_lossy()
        .into_owned()
}

fn parameter(query: &str, name: &str) -> String {
    query
        .split('&')
        .find_map(|pair| pair.strip_prefix(&format!("{name}=")))
        .map(decoded)
        .unwrap_or_default()
}

fn json(status: StatusCode, body: &Value) -> Response {
    (
        status,
        [("content-type", "application/json")],
        body.to_string(),
    )
        .into_response()
}

fn missing() -> Response {
    json(
        StatusCode::NOT_FOUND,
        &json!({ "message": "No such image" }),
    )
}

async fn answer(engine: &Mutex<Engine>, request: Request<Body>) -> Response {
    let method = request.method().as_str().to_owned();
    let query = request.uri().query().unwrap_or_default().to_owned();
    let raw = request.uri().path().to_owned();
    let body = axum::body::to_bytes(request.into_body(), usize::MAX)
        .await
        .unwrap_or_default();
    // The API version the client names first, `/v1.45/...`.
    let path = match raw.strip_prefix("/v") {
        Some(rest) => rest
            .find('/')
            .map_or(raw.clone(), |at| rest[at..].to_owned()),
        None => raw.clone(),
    };
    let held = || engine.lock().unwrap_or_else(PoisonError::into_inner);
    let call = Call {
        method: method.clone(),
        path: path.clone(),
        query: query.clone(),
        body: serde_json::from_slice(&body).ok(),
    };
    let replied = {
        let mut engine = held();
        engine.calls.push(call.clone());
        engine.on_call.as_ref().and_then(|on_call| on_call(&call))
    };
    match replied {
        Some(Reply::Json(status, body)) => {
            return json(StatusCode::from_u16(status).expect("a status"), &body);
        }
        Some(Reply::Text(status, text)) => {
            return (StatusCode::from_u16(status).expect("a status"), text).into_response();
        }
        Some(Reply::Held(gate)) => {
            let _permit = gate.acquire().await;
            return StatusCode::OK.into_response();
        }
        Some(Reply::Silence) => std::future::pending().await,
        None => {}
    }
    match (method.as_str(), path.as_str()) {
        ("GET", "/version") => {
            let names = if held().podman {
                json!([{ "Name": "Podman Engine" }, { "Name": "Conmon" }, { "Name": "OCI Runtime (crun)" }])
            } else {
                json!([{ "Name": "Engine" }, { "Name": "containerd" }, { "Name": "runc" }])
            };
            let api = Some(held().api).filter(|api| !api.is_empty());
            json(
                StatusCode::OK,
                &json!({ "ApiVersion": api.unwrap_or("1.45"), "Version": held().release, "Components": names }),
            )
        }
        ("POST", path) if path.starts_with("/containers/") && path.ends_with("/exec") => {
            let command = call.body.unwrap_or_default()["Cmd"].clone();
            held().commands.push(command);
            json(StatusCode::CREATED, &json!({ "Id": "command" }))
        }
        ("POST", "/exec/command/start") => StatusCode::OK.into_response(),
        ("GET", "/exec/command/json") => {
            let engine = held();
            let failed = engine.commands.len() <= engine.failing_commands;
            json(StatusCode::OK, &json!({ "ExitCode": i32::from(failed) }))
        }
        ("GET", "/_ping") => "OK".into_response(),
        ("POST", "/images/create") => {
            let image = format!(
                "{}:{}",
                parameter(&query, "fromImage"),
                parameter(&query, "tag")
            );
            let mut engine = held();
            engine.pulls += 1;
            let Some(id) = engine.pulled.clone() else {
                return json(StatusCode::NOT_FOUND, &json!({ "message": "offline" }));
            };
            engine.images.entry(image).or_insert(id);
            json(StatusCode::OK, &json!({ "status": "Downloaded" }))
        }
        ("POST", "/containers/create") => json(StatusCode::CREATED, &json!({ "Id": "export" })),
        ("GET", "/containers/export/json") => json(StatusCode::OK, &json!({ "Id": "export" })),
        ("GET", "/containers/export/archive") => {
            let mut engine = held();
            engine.exports += 1;
            match engine.archives.get(&parameter(&query, "path")) {
                Some(archive) => (StatusCode::OK, archive.clone()).into_response(),
                None => json(StatusCode::NOT_FOUND, &json!({ "message": "No such path" })),
            }
        }
        ("DELETE", "/containers/export") => StatusCode::NO_CONTENT.into_response(),
        ("POST", "/build") => build(&mut held(), &query, &body),
        (_, image) if image.starts_with("/images/") => {
            let name = decoded(image.trim_start_matches("/images/"));
            match (method.as_str(), name.strip_suffix("/json")) {
                ("GET", Some(name)) => {
                    let (away, found) = {
                        let engine = held();
                        if let Some(inspected) = &engine.on_inspect {
                            inspected();
                        }
                        (engine.away, engine.images.get(name).cloned())
                    };
                    if away {
                        // A body that breaks off: the connection ends unanswered.
                        let broken = futures_util::stream::once(async {
                            Err::<Vec<u8>, _>(std::io::Error::other("the engine went away"))
                        });
                        return Body::from_stream(broken).into_response();
                    }
                    found.map_or_else(missing, |id| {
                        json(
                            StatusCode::OK,
                            &json!({ "Id": id, "RepoDigests": [], "RepoTags": [name],
                                     "Config": { "Labels": { "sealskin.modes": "gateway router" } } }),
                        )
                    })
                }
                ("DELETE", None) => match held().images.remove(&name) {
                    Some(_) => json(StatusCode::OK, &json!([])),
                    None => missing(),
                },
                _ => missing(),
            }
        }
        _ => json(StatusCode::NOT_FOUND, &json!({ "message": path })),
    }
}

/// Record a build and hold its image, or fail it as the case asked.
fn build(engine: &mut Engine, query: &str, context: &[u8]) -> Response {
    if let Some(error) = &engine.failing {
        return json(StatusCode::OK, &json!({ "error": error }));
    }
    let mut names = Vec::new();
    let mut archive = tar::Archive::new(context);
    for entry in archive.entries().expect("a context").flatten() {
        names.push(entry.path().expect("a name").to_string_lossy().into_owned());
    }
    let tag = parameter(query, "t");
    let labels = serde_json::from_str(&parameter(query, "labels")).unwrap_or_default();
    engine.built.push(Built { labels, names });
    let id = format!("sha256:{}", engine.built.len());
    engine.images.insert(tag, id.clone());
    let stream = format!(
        "{}\n{}\n",
        json!({ "stream": "Successfully built\n" }),
        json!({ "aux": { "ID": id } })
    );
    (StatusCode::OK, stream).into_response()
}
