// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What this node bakes, as the Python server's `bakery` builds it.
//!
//! Every node builds its own images, with the engine's classic builder, from the image it already
//! pulled; a build pulls nothing of the application and is handed no registry credential. An
//! image is tagged `sealskin.local/bake/<application id>:<key>`, the key a hash of the base image's
//! id, the Dockerfile, and the files, so a build of what is already there is found, not repeated,
//! and a base image that changed is a new key: a pull of the application's image bakes again
//! ([`base_pulled`]). Sessions run the image of the recipe as it is now once that has built, and
//! the last one that built until then ([`image_for`]); an application with no image baked yet
//! waits for its first build at launch, and a recipe that fails to build leaves the last image in
//! use. The distribution a step renders for is read from the image's own `os-release`.
//!
//! Builds run one at a time; each is remembered for an hour after it ends, so the page that
//! follows it and a trial session of a draft find it. [`prune`] removes the baked images no
//! recipe runs and no remembered build made, and the stored files no recipe names.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use hyper::{Method, StatusCode};
use serde_json::{Map, Value, json};

use super::render::{self, FAMILIES};
use crate::docker::{self, Client, query};
use crate::server::App;

/// The repository every baked image is a tag of; no registry answers to the name.
pub const IMAGE_PREFIX: &str = "sealskin.local/bake";
/// The image label of the application a bake is for.
pub const BAKE_LABEL: &str = "sealskin.app/bake";
/// The image label of the server that built it.
pub const NODE_LABEL: &str = "sealskin.app/bake-node";
const MAX_LOG_LINES: usize = 20_000;
/// Seconds a finished build is remembered, and its image kept when no recipe names it.
const KEEP_BUILD_SECONDS: f64 = 3600.0;
/// Time between two rounds of [`prune`].
pub const PRUNE_INTERVAL: Duration = Duration::from_secs(3600);
/// Seconds a stored file may go unnamed by any recipe before [`prune`] removes it.
const UNUSED_FILE_SECONDS: f64 = 24.0 * 3600.0;

/// Why a recipe cannot be built, or its base not read.
#[derive(Debug)]
pub enum Refusal {
    /// What the recipe or its image lacks, in the Python server's words.
    Recipe(String),
    /// The engine failed, which the Python server answers as an unhandled error.
    Engine(String),
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Recipe(why) | Self::Engine(why) => formatter.write_str(why),
        }
    }
}

/// The state of a build and its output so far.
#[derive(Debug, Default)]
struct Progress {
    state: &'static str,
    lines: Vec<String>,
    error: String,
    finished: f64,
}

/// One build on this node.
#[derive(Debug)]
pub struct Build {
    /// What the page that follows it asks by.
    pub id: String,
    /// The application of the recipe.
    pub app_id: String,
    /// The image it makes.
    pub tag: String,
    /// The administrator who asked, for a trial.
    pub username: String,
    /// Whether sessions run the image once it built: a saved recipe's build, not a trial.
    published: AtomicBool,
    started: f64,
    progress: Mutex<Progress>,
    done: tokio::sync::watch::Sender<bool>,
}

impl Build {
    fn progress(&self) -> std::sync::MutexGuard<'_, Progress> {
        self.progress.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Take a line of the builder's output, without its terminal colors.
    fn log(&self, line: &str) {
        static ANSI: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
            #[expect(clippy::expect_used, reason = "a literal pattern")]
            regex::Regex::new(r"\x1b\[[0-9;?]*[A-Za-z]").expect("a pattern")
        });
        let mut progress = self.progress();
        if progress.lines.len() < MAX_LOG_LINES {
            progress.lines.push(ANSI.replace_all(line, "").into_owned());
        }
    }

    /// `queued`, `building`, `ready`, or `failed`.
    #[must_use]
    pub fn state(&self) -> &'static str {
        self.progress().state
    }

    /// Whether the build ended.
    #[must_use]
    pub fn finished(&self) -> bool {
        self.progress().finished > 0.0
    }

    /// The builder's output so far.
    #[must_use]
    pub fn lines(&self) -> Vec<String> {
        self.progress().lines.clone()
    }

    /// Wait until the build ends.
    pub async fn wait(&self) {
        let mut done = self.done.subscribe();
        let _ = done.wait_for(|done| *done).await;
    }

    /// The build for the page following it: its state and the output past line `after`.
    #[must_use]
    pub fn view(&self, after: i64) -> Value {
        let progress = self.progress();
        let after = usize::try_from(after.max(0)).unwrap_or(usize::MAX);
        let end = if progress.finished > 0.0 {
            progress.finished
        } else {
            crate::running::now()
        };
        json!({
            "id": self.id,
            "app_id": self.app_id,
            "state": progress.state,
            "image": if progress.state == "ready" { self.tag.as_str() } else { "" },
            "error": progress.error,
            "lines": progress.lines.get(after..).unwrap_or_default(),
            "next": progress.lines.len(),
            "elapsed": ((end - self.started) * 10.0).round() / 10.0,
        })
    }
}

/// What this node's Bakery holds besides the records: its builds, the `os-release` of each image
/// it read, the stored files it saw no recipe name, and the one build slot.
#[derive(Default)]
pub struct Bakes {
    /// The package lists of the images searched.
    pub indexes: super::packages::Indexes,
    builds: Mutex<HashMap<String, Arc<Build>>>,
    releases: Mutex<HashMap<String, Map<String, Value>>>,
    unused: Mutex<HashMap<String, f64>>,
    slot: tokio::sync::Mutex<()>,
}

impl Bakes {
    /// A build by its id.
    #[must_use]
    pub fn get(&self, build_id: &str) -> Option<Arc<Build>> {
        self.builds
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(build_id)
            .cloned()
    }

    /// The latest build of a saved recipe this node remembers.
    #[must_use]
    pub fn current(&self, app_id: &str) -> Option<Arc<Build>> {
        self.builds
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .filter(|build| build.app_id == app_id && build.published.load(Ordering::SeqCst))
            .max_by(|a, b| a.started.total_cmp(&b.started))
            .cloned()
    }

    fn forget_finished(&self) {
        let now = crate::running::now();
        self.builds
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|_, build| {
                let finished = build.progress().finished;
                finished == 0.0 || now - finished <= KEEP_BUILD_SECONDS
            });
    }
}

/// Whether this node's backend builds images: Docker's.
#[must_use]
pub fn available(app: &App) -> bool {
    docker::is_docker_provider(&app.settings.default_provider)
}

/// The text of the one file an export holds, or the path a symbolic link in its place points to.
fn read_member(data: &[u8]) -> (String, String) {
    let mut archive = tar::Archive::new(data);
    let Ok(entries) = archive.entries() else {
        return (String::new(), String::new());
    };
    for entry in entries.flatten() {
        let kind = entry.header().entry_type();
        if kind.is_symlink() {
            let link = entry
                .link_name()
                .ok()
                .flatten()
                .map(|link| link.to_string_lossy().into_owned())
                .unwrap_or_default();
            return (String::new(), link);
        }
        if kind.is_file() && entry.size() <= 65_536 {
            let mut text = Vec::new();
            let mut entry = entry;
            let _ = std::io::Read::read_to_end(&mut entry, &mut text);
            return (String::from_utf8_lossy(&text).into_owned(), String::new());
        }
    }
    (String::new(), String::new())
}

/// An image's `os-release`, following the link `/etc/os-release` usually is.
async fn os_release(app: &App, image: &str) -> Result<Map<String, Value>, String> {
    let instance = app
        .running
        .host
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .instance_name
        .clone();
    let mut path = "/etc/os-release".to_owned();
    for _hop in 0..3 {
        let data = crate::provider::export_web_client(
            image,
            &path,
            &app.settings.image_mirrors,
            &instance,
        )
        .await?;
        let (text, link) = read_member(&data);
        if link.is_empty() {
            return Ok(render::parse_os_release(&text));
        }
        let folder = path.rsplit_once('/').map_or("", |(folder, _)| folder);
        path = crate::fsutil::normpath(&if link.starts_with('/') {
            link
        } else {
            format!("{folder}/{link}")
        });
    }
    Ok(Map::new())
}

/// What a recipe of an application builds on: `image` (the reference on this node),
/// `image_id`, `family`, `manager`, `distribution` (the image's own name for itself), and
/// `distro` (the `ID` of its `os-release`); `image_id` is empty where the image is not on this
/// node and `pull` is off.
///
/// # Errors
///
/// The image cannot be pulled; no engine.
pub async fn base_of(
    app: &App,
    installed: &Map<String, Value>,
    pull: bool,
) -> Result<Value, Refusal> {
    let name = installed["provider_config"]["image"]
        .as_str()
        .unwrap_or_default();
    let mirrors = &app.settings.image_mirrors;
    let engine = |error: crate::provider::Error| Refusal::Engine(error.to_string());
    let mut info = crate::provider::local_image_info(name, mirrors)
        .await
        .map_err(engine)?;
    if info.is_none() && pull {
        let reference = crate::registries::mirror(name, mirrors);
        let pulled = match docker::client().await {
            Ok(client) => {
                crate::provider::pull(&client, &reference, &app.settings.registry_auth_path)
                    .await
                    .map_err(|failure| failure.to_string())
            }
            Err(error) => Err(error),
        };
        if let Err(why) = pulled {
            return Err(Refusal::Recipe(format!(
                "The image '{name}' could not be pulled: {why}"
            )));
        }
        info = crate::provider::local_image_info(name, mirrors)
            .await
            .map_err(engine)?;
    }
    let mut answer = json!({
        "image": crate::registries::mirror(name, mirrors),
        "image_id": info.as_ref().map_or(json!(""), |info| info["id"].clone()),
        "family": "", "manager": "", "distribution": "", "distro": "",
    });
    let Some(info) = info else {
        return Ok(answer);
    };
    let id = info["id"].as_str().unwrap_or_default().to_owned();
    let known = app
        .bakes
        .releases
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&id)
        .cloned();
    let release = match known {
        Some(release) => release,
        None => {
            let release = os_release(app, name).await.unwrap_or_else(|why| {
                log::warn!("Could not read the os-release of '{name}': {why}");
                Map::new()
            });
            app.bakes
                .releases
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(id, release.clone());
            release
        }
    };
    let family = render::family_of(&release);
    let field = |name: &str| {
        release
            .get(name)
            .and_then(Value::as_str)
            .unwrap_or_default()
    };
    let manager = FAMILIES
        .iter()
        .find(|(name, _)| *name == family)
        .map_or("", |(_, found)| found.manager);
    let distribution = [field("PRETTY_NAME"), field("NAME")]
        .into_iter()
        .find(|name| !name.is_empty())
        .unwrap_or_default();
    answer["family"] = json!(family);
    answer["manager"] = json!(manager);
    answer["distribution"] = json!(distribution);
    answer["distro"] = json!(field("ID").to_lowercase());
    Ok(answer)
}

/// A recipe made ready to build for the image this node holds.
#[derive(Debug, Clone)]
pub struct Plan {
    /// The recipe.
    pub recipe: Map<String, Value>,
    /// What [`base_of`] says of the application's image.
    pub base: Value,
    /// The Dockerfile, as [`render::render`] writes it.
    pub rendered: Value,
    /// Hash of the base image's id, the Dockerfile, its arguments, and the files.
    pub key: String,
    /// The image a build of this plan is.
    pub tag: String,
}

impl Plan {
    /// The messages of the problems that stop a build.
    #[must_use]
    pub fn errors(&self) -> Vec<String> {
        self.rendered["problems"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|problem| problem["level"] == "error")
            .filter_map(|problem| problem["message"].as_str().map(str::to_owned))
            .collect()
    }
}

/// The key of a plan: the base image's id, the Dockerfile, and its arguments, each ended by a
/// NUL, then each file's name and hash, by name.
#[must_use]
pub fn key_of(base_id: &str, rendered: &Value, files: &[Value]) -> String {
    let mut digest = aws_lc_rs::digest::Context::new(&aws_lc_rs::digest::SHA256);
    for part in [
        base_id.to_owned(),
        rendered["dockerfile"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
        crate::audit::python_json(&rendered["buildargs"]),
    ] {
        digest.update(part.as_bytes());
        digest.update(b"\0");
    }
    let mut files: Vec<&Value> = files.iter().collect();
    files.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    for item in files {
        digest.update(
            format!(
                "{}\0{}\0",
                item["name"].as_str().unwrap_or_default(),
                item["hash"].as_str().unwrap_or_default()
            )
            .as_bytes(),
        );
    }
    digest.finish().as_ref()[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Render a recipe against its application's image on this node.
///
/// # Errors
///
/// The application is gone, its image is not here, or the engine failed.
pub async fn plan_for(app: &App, recipe: &Map<String, Value>, pull: bool) -> Result<Plan, Refusal> {
    let app_id = recipe["app_id"].as_str().unwrap_or_default();
    let installed = app.catalog.read().await.app(app_id).cloned();
    let Some(installed) = installed else {
        return Err(Refusal::Recipe(
            "The recipe's application is not installed.".into(),
        ));
    };
    let base = base_of(app, &installed, pull).await?;
    let image = base["image"].as_str().unwrap_or_default();
    let image_id = base["image_id"].as_str().unwrap_or_default();
    if image_id.is_empty() {
        return Err(Refusal::Recipe(format!(
            "The image '{image}' is not on this node."
        )));
    }
    let rendered = render::render(
        recipe,
        image,
        base["family"].as_str().unwrap_or_default(),
        false,
        base["distro"].as_str().unwrap_or_default(),
        &app.settings.container_config_path,
    );
    let files = recipe["files"].as_array().cloned().unwrap_or_default();
    let key = key_of(image_id, &rendered, &files);
    Ok(Plan {
        recipe: recipe.clone(),
        tag: format!("{IMAGE_PREFIX}/{app_id}:{key}"),
        base,
        rendered,
        key,
    })
}

/// The build context: the Dockerfile and the recipe's files under `files/`.
fn context(app: &App, plan: &Plan) -> Result<Vec<u8>, String> {
    let mut archive = tar::Builder::new(Vec::new());
    let mut add = |name: &str, data: &[u8]| {
        let mut header = tar::Header::new_ustar();
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        header.set_mtime(0);
        header.set_entry_type(tar::EntryType::Regular);
        archive
            .append_data(&mut header, name, data)
            .map_err(|error| error.to_string())
    };
    add(
        "Dockerfile",
        plan.rendered["dockerfile"]
            .as_str()
            .unwrap_or_default()
            .as_bytes(),
    )?;
    for item in plan.recipe["files"].as_array().into_iter().flatten() {
        let name = item["name"].as_str().unwrap_or_default();
        let data = app
            .bakery
            .read_file(item["hash"].as_str().unwrap_or_default())
            .ok_or_else(|| format!("The file '{name}' is not in the store; upload it again."))?;
        add(&format!("{}/{name}", render::CONTEXT_FILES), &data)?;
    }
    archive.into_inner().map_err(|error| error.to_string())
}

/// Build an image with the engine's classic builder, as docker-py's `api.build` asks it, its
/// output handed to `log` line by line; the image's id.
/// What a build asks the engine for besides its context.
struct BuildRequest<'a> {
    tag: &'a str,
    buildargs: &'a Value,
    labels: &'a Value,
    fresh: bool,
    idle: Duration,
}

async fn build_image(
    client: &Client,
    context: Vec<u8>,
    request: &BuildRequest<'_>,
    log: &(dyn Fn(&str) + Send + Sync),
) -> Result<String, String> {
    let BuildRequest {
        tag,
        buildargs,
        labels,
        fresh,
        idle,
    } = *request;
    let python = |value: bool| if value { "True" } else { "False" };
    let buildargs = (buildargs.as_object().is_some_and(|args| !args.is_empty()))
        .then(|| crate::audit::python_dumps(buildargs, false));
    let labels = crate::audit::python_dumps(labels, false);
    let mut pairs = vec![
        ("t", tag),
        ("q", "False"),
        ("nocache", python(fresh)),
        ("rm", "True"),
        ("forcerm", "True"),
        ("pull", "False"),
    ];
    if let Some(buildargs) = &buildargs {
        pairs.push(("buildargs", buildargs));
    }
    pairs.push(("labels", &labels));
    let path = format!("/build?{}", query(&pairs));
    let mut headers = vec![("content-type", "application/tar".to_owned())];
    let credentials = tokio::task::spawn_blocking(crate::registries::build_header)
        .await
        .map_err(|error| error.to_string())
        .and_then(|found| found)
        .map_err(|why| format!("Docker could not build the image: {why}"))?;
    if let Some(credentials) = credentials {
        headers.push(("X-Registry-Config", credentials));
    }
    let mut answer = client
        .stream(Method::POST, &path, context.into(), &headers, idle)
        .await
        .map_err(|failure| format!("Docker could not build the image: {}", failure.message))?;
    let mut image_id = String::new();
    let mut last = String::new();
    let mut pending: Vec<u8> = Vec::new();
    while let Some(piece) = answer.next().await {
        let piece = piece.map_err(|failure| format!("The build stopped: {}", failure.message))?;
        pending.extend_from_slice(&piece);
        let mut stream = serde_json::Deserializer::from_slice(&pending).into_iter::<Value>();
        let mut used = 0;
        while let Some(Ok(chunk)) = stream.next() {
            used = stream.byte_offset();
            if let Some(error) = chunk.get("error").filter(|error| !error.is_null()) {
                let error = error
                    .as_str()
                    .map_or_else(|| error.to_string(), str::to_owned);
                return Err(error.trim().to_owned());
            }
            if let Some(id) = chunk["aux"]["ID"].as_str().filter(|id| !id.is_empty()) {
                id.clone_into(&mut image_id);
            }
            let mut text = chunk["stream"].as_str().map(str::to_owned);
            if text.is_none()
                && let Some(status) = chunk["status"].as_str().filter(|status| !status.is_empty())
                && chunk.get("progress").is_none()
            {
                // A pull of another stage's image: one line per state of a layer.
                let id = chunk["id"].as_str().unwrap_or_default();
                let line = [id, status]
                    .into_iter()
                    .filter(|part| !part.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ");
                if line == last {
                    continue;
                }
                last.clone_from(&line);
                text = Some(line);
            }
            for line in crate::widgets::documents::split_lines(&text.unwrap_or_default()) {
                if !line.trim().is_empty() {
                    log(line.trim_end());
                }
            }
        }
        pending.drain(..used);
    }
    Ok(image_id)
}

/// Make a plan's image, which this node holds, the one sessions of its recipe run.
async fn adopt(app: &App, plan: &Plan) {
    let app_id = plan.recipe["app_id"].as_str().unwrap_or_default();
    let info = crate::provider::local_image_info(&plan.tag, &app.settings.image_mirrors)
        .await
        .ok()
        .flatten();
    let mut status = app.bakery.status_of(app_id);
    status.insert("state".into(), json!("ready"));
    status.insert("image".into(), json!(plan.tag));
    status.insert(
        "image_id".into(),
        info.map_or(json!(""), |info| info["id"].clone()),
    );
    status.insert("key".into(), json!(plan.key));
    status.insert("base".into(), plan.base["image_id"].clone());
    status.insert("built_at".into(), json!(crate::running::now()));
    status.insert("error".into(), json!(""));
    app.bakery.keep_status(app_id, &status);
}

async fn exists(app: &App, tag: &str) -> bool {
    !tag.is_empty()
        && crate::provider::local_image_info(tag, &app.settings.image_mirrors)
            .await
            .ok()
            .flatten()
            .is_some()
}

/// End the builds under way as the server stops: each failed with "The server stopped.", and a
/// saved recipe's output kept where the next start finds it.
pub fn stop(app: &App) {
    let running: Vec<Arc<Build>> = app
        .bakes
        .builds
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .values()
        .filter(|build| !build.finished())
        .cloned()
        .collect();
    for build in running {
        {
            let mut progress = build.progress();
            progress.state = "failed";
            progress.error = "The server stopped.".into();
            progress.finished = crate::running::now();
        }
        if build.published.load(Ordering::SeqCst) {
            app.bakery.keep_log(&build.app_id, &build.lines());
        }
    }
}

/// Build a plan's image unless this node holds it, and record how it went.
async fn run_build(app: Arc<App>, build: Arc<Build>, plan: Plan, fresh: bool) {
    let app_id = build.app_id.clone();
    {
        let _slot = app.bakes.slot.lock().await;
        build.progress().state = "building";
        let built = async {
            if !fresh && exists(&app, &plan.tag).await {
                build.log(&format!("{} is already built.", plan.tag));
                return Ok(());
            }
            let context = context(&app, &plan)?;
            let client = docker::client().await?;
            let instance = app
                .running
                .host
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .instance_name
                .clone();
            let labels = json!({ BAKE_LABEL: app_id, NODE_LABEL: instance });
            let idle = u64::try_from(app.settings.bakery_build_idle_seconds).unwrap_or(900);
            let request = BuildRequest {
                tag: &plan.tag,
                buildargs: &plan.rendered["buildargs"],
                labels: &labels,
                fresh,
                idle: Duration::from_secs(idle),
            };
            build_image(&client, context, &request, &|line| build.log(line))
                .await
                .map(drop)
        }
        .await;
        let published = build.published.load(Ordering::SeqCst);
        match built {
            Ok(()) => {
                build.progress().state = "ready";
                if published {
                    adopt(&app, &plan).await;
                }
                log::info!("Baked {} for '{app_id}'.", plan.tag);
            }
            Err(why) => {
                {
                    let mut progress = build.progress();
                    progress.state = "failed";
                    progress.error.clone_from(&why);
                }
                build.log(&format!("ERROR: {why}"));
                if published {
                    let mut status = app.bakery.status_of(&app_id);
                    status.insert("state".into(), json!("error"));
                    status.insert("error".into(), json!(why));
                    app.bakery.keep_status(&app_id, &status);
                }
                log::warn!("Baking '{app_id}' failed: {why}");
            }
        }
        build.progress().finished = crate::running::now();
        if published {
            app.bakery.keep_log(&app_id, &build.lines());
        }
    }
    let _ = build.done.send(true);
}

/// Start building a recipe's image on this node, or join the build of it already running;
/// `published` builds are what sessions take up once built, `fresh` builds every layer again,
/// `username` is who asked for a trial, and `pull` pulls the application's image where this
/// node has none.
///
/// # Errors
///
/// The recipe cannot be rendered against the image.
pub async fn start(
    app: &Arc<App>,
    recipe: &Map<String, Value>,
    published: bool,
    fresh: bool,
    username: &str,
    pull: bool,
) -> Result<Arc<Build>, Refusal> {
    let plan = plan_for(app, recipe, pull).await?;
    let errors = plan.errors();
    if !errors.is_empty() {
        return Err(Refusal::Recipe(errors.join(" ")));
    }
    app.bakes.forget_finished();
    let mut builds = app
        .bakes
        .builds
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if let Some(running) = builds
        .values()
        .find(|build| build.tag == plan.tag && !build.finished())
    {
        if published {
            running.published.store(true, Ordering::SeqCst);
        }
        return Ok(Arc::clone(running));
    }
    let build = Arc::new(Build {
        id: crate::catalog::random_uuid(),
        app_id: recipe["app_id"].as_str().unwrap_or_default().to_owned(),
        tag: plan.tag.clone(),
        username: username.to_owned(),
        published: AtomicBool::new(published),
        started: crate::running::now(),
        progress: Mutex::new(Progress {
            state: "queued",
            ..Progress::default()
        }),
        done: tokio::sync::watch::Sender::new(false),
    });
    builds.insert(build.id.clone(), Arc::clone(&build));
    drop(builds);
    tokio::spawn(run_build(Arc::clone(app), Arc::clone(&build), plan, fresh));
    Ok(build)
}

/// Bake a saved recipe in the background where its image is not built, logging what stops it.
pub fn start_quietly(app: &Arc<App>, recipe: Map<String, Value>, pull: bool) {
    let app = Arc::clone(app);
    tokio::spawn(async move {
        let app_id = recipe["app_id"].as_str().unwrap_or_default().to_owned();
        let baked = async {
            let plan = plan_for(&app, &recipe, pull).await?;
            if exists(&app, &plan.tag).await {
                if app.bakery.status_of(&app_id)["image"] != plan.tag.as_str() {
                    adopt(&app, &plan).await;
                }
                return Ok(());
            }
            start(&app, &recipe, true, false, "", pull).await.map(drop)
        }
        .await;
        match baked {
            Ok(()) => {}
            Err(Refusal::Recipe(why)) => log::info!("Not baking '{app_id}' now: {why}"),
            Err(Refusal::Engine(why)) => log::warn!("Could not bake '{app_id}': {why}"),
        }
    });
}

/// Bake every saved recipe whose application this node holds and has not built, at the start and
/// when the shared record changed.
pub async fn reconcile(app: &Arc<App>) {
    if !available(app) || !crate::cluster::runs_sessions(&app.settings) {
        return;
    }
    let catalog = app.catalog.read().await;
    let wanted: Vec<Map<String, Value>> = app
        .bakery
        .read()
        .bakes
        .values()
        .filter_map(Value::as_object)
        .filter(|recipe| {
            recipe["enabled"] != json!(false)
                && catalog
                    .app(recipe["app_id"].as_str().unwrap_or_default())
                    .is_some()
        })
        .cloned()
        .collect();
    drop(catalog);
    for recipe in wanted {
        start_quietly(app, recipe, false);
    }
}

/// Bake again the recipes of the applications that run an image this node just pulled.
pub async fn base_pulled(app: &Arc<App>, image: &str) {
    if !available(app) {
        return;
    }
    if app.bakery.read().bakes.is_empty() {
        return;
    }
    let catalog = app.catalog.read().await;
    let wanted: Vec<Map<String, Value>> = app
        .bakery
        .read()
        .bakes
        .values()
        .filter_map(Value::as_object)
        .filter(|recipe| {
            recipe["enabled"] != json!(false)
                && catalog
                    .app(recipe["app_id"].as_str().unwrap_or_default())
                    .is_some_and(|installed| installed["provider_config"]["image"] == image)
        })
        .cloned()
        .collect();
    drop(catalog);
    for recipe in wanted {
        start_quietly(app, recipe, false);
    }
}

/// The baked image a new session of an application runs, none for the application's own: the
/// image of the recipe as it is now where this node built it; else the last one that built, while
/// the new one builds in the background; else the launch waits for the first build.
///
/// # Errors
///
/// 409 on a backend that builds no images; 500 where no image of the recipe can be had.
pub async fn image_for(
    app: &Arc<App>,
    installed: &Map<String, Value>,
    recipe: Option<Map<String, Value>>,
    step: &crate::provider::Step,
) -> Result<Option<String>, (StatusCode, String)> {
    let Some(recipe) = recipe.filter(|recipe| recipe["enabled"] != json!(false)) else {
        return Ok(None);
    };
    let name = installed["name"].as_str().unwrap_or_default();
    if !available(app) {
        return Err((
            StatusCode::CONFLICT,
            format!("'{name}' runs a baked image, which this server's backend cannot build."),
        ));
    }
    let app_id = recipe["app_id"].as_str().unwrap_or_default();
    let status = app.bakery.status_of(app_id);
    let (plan, reason) = match plan_for(app, &recipe, true).await {
        Ok(plan) if !plan.errors().is_empty() => (None, plan.errors().join(" ")),
        Ok(plan) => (Some(plan), String::new()),
        Err(Refusal::Recipe(why)) => (None, why),
        Err(Refusal::Engine(why)) => return Err((StatusCode::INTERNAL_SERVER_ERROR, why)),
    };
    if let Some(plan) = &plan
        && exists(app, &plan.tag).await
    {
        if status["image"] != plan.tag.as_str() {
            adopt(app, plan).await;
        }
        return Ok(Some(plan.tag.clone()));
    }
    let last = status["image"].as_str().unwrap_or_default().to_owned();
    if exists(app, &last).await {
        if plan.is_some() && status["state"] != "error" {
            start_quietly(app, recipe, true);
        }
        return Ok(Some(last));
    }
    if plan.is_none() {
        return Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("The image of '{name}' cannot be baked: {reason}"),
        ));
    }
    step("baking", &[("app", name)]);
    let build = start(app, &recipe, true, false, "", true)
        .await
        .map_err(|refusal| (StatusCode::INTERNAL_SERVER_ERROR, refusal.to_string()))?;
    build.wait().await;
    if build.state() != "ready" {
        return Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            format!(
                "The image of '{name}' failed to build. An administrator finds the build log in the Bakery."
            ),
        ));
    }
    Ok(Some(build.tag.clone()))
}

/// The tags of this node's baked images, as docker-py's `images.list` finds them: listed by label,
/// then each inspected.
async fn built_images(client: &Client, instance: &str) -> Result<Vec<String>, docker::Failure> {
    let filters = json!({ "label": [format!("{NODE_LABEL}={instance}")] });
    let path = format!(
        "/images/json?{}",
        query(&[
            ("only_ids", "0"),
            ("all", "0"),
            ("filters", &crate::audit::python_json(&filters)),
        ])
    );
    let listed = client.call(Method::GET, &path, None).await?;
    let mut tags = Vec::new();
    for summary in listed.as_array().into_iter().flatten() {
        let id = docker::escaped(summary["Id"].as_str().unwrap_or_default());
        let image = client
            .call(Method::GET, &format!("/images/{id}/json"), None)
            .await?;
        tags.extend(
            image["RepoTags"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter(|tag| *tag != "<none>:<none>")
                .map(str::to_owned),
        );
    }
    Ok(tags)
}

/// Untag an image, which removes it once no other tag or container holds it; whether it is gone.
async fn remove_image(client: &Client, reference: &str) -> bool {
    let path = format!(
        "/images/{}?{}",
        docker::escaped(reference),
        query(&[("force", "False"), ("noprune", "False")])
    );
    match client.call(Method::DELETE, &path, None).await {
        Ok(_) => true,
        Err(failure) if failure.not_found() => true,
        Err(failure) => {
            crate::log_as!(
                "app.providers.docker_provider",
                info,
                "The image {reference} stays: {}",
                failure.message
            );
            false
        }
    }
}

/// Remove the baked images no recipe runs and no remembered build made, and the files no recipe
/// has named for a day.
pub async fn prune(app: &Arc<App>) {
    if !available(app) {
        return;
    }
    app.bakes.forget_finished();
    let mut keep: HashSet<String> = app
        .bakes
        .builds
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .values()
        .map(|build| build.tag.clone())
        .collect();
    let ids = app.bakery.ids();
    for app_id in &ids {
        keep.insert(
            app.bakery.status_of(app_id)["image"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
        );
    }
    let instance = app
        .running
        .host
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .instance_name
        .clone();
    let listed = match docker::client().await {
        Ok(client) => built_images(&client, &instance)
            .await
            .map(|tags| (client, tags))
            .map_err(|failure| failure.to_string()),
        Err(error) => Err(error),
    };
    let (client, built) = match listed {
        Ok(listed) => listed,
        Err(error) => {
            log::warn!("Could not list the baked images: {error}");
            return;
        }
    };
    for tag in built {
        if tag.starts_with(&format!("{IMAGE_PREFIX}/"))
            && !keep.contains(&tag)
            && remove_image(&client, &tag).await
        {
            log::info!("Removed the baked image {tag}, which no recipe runs.");
        }
    }
    app.bakery.forget_states_except(&ids);
    prune_files(app);
    super::packages::prune(app);
}

/// Remove the files this node has seen no recipe name for [`UNUSED_FILE_SECONDS`]: a file
/// uploaded for a draft is in the store before the recipe that names it. A node that may not write
/// the shared records leaves them alone.
fn prune_files(app: &App) {
    if app.cluster.is_clustered()
        && !crate::cluster::roles(&app.settings)
            .iter()
            .any(|role| role == "frontend")
    {
        return;
    }
    let mut unused = app
        .bakes
        .unused
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    sweep_files(&app.bakery, &mut unused, crate::running::now());
}

/// Remove the stored files no recipe has named since `unused` first saw them unnamed, a day
/// before `now`.
fn sweep_files(recipes: &super::Recipes, unused: &mut HashMap<String, f64>, now: f64) {
    let kept = recipes.read();
    let versions = kept
        .recipes
        .values()
        .flat_map(|recipe| recipe["versions"].as_array().cloned().unwrap_or_default());
    let wanted: HashSet<String> = kept
        .bakes
        .values()
        .cloned()
        .chain(versions)
        .flat_map(|content| content["files"].as_array().cloned().unwrap_or_default())
        .filter_map(|item| item["hash"].as_str().map(str::to_owned))
        .collect();
    drop(kept);
    let present: HashSet<String> = recipes.stored_files().into_iter().collect();
    unused.retain(|name, _| present.contains(name) && !wanted.contains(name));
    for name in present.difference(&wanted) {
        let since = *unused.entry(name.clone()).or_insert(now);
        if now - since >= UNUSED_FILE_SECONDS {
            recipes.remove_file(name);
            unused.remove(name);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plans_key_is_pythons() {
        // hashlib over b"sha256:base\0FROM x\n\0{}\0", then b"a\0" + hash + b"\0" for each file by name.
        let rendered = json!({ "dockerfile": "FROM x\n", "buildargs": {} });
        let files = [
            json!({ "name": "b", "hash": "22" }),
            json!({ "name": "a", "hash": "11" }),
        ];
        assert_eq!(key_of("sha256:base", &rendered, &files), "f9e3c0ba24028293");
        let dockerfile = json!({ "dockerfile": "FROM x\n", "buildargs": { "BASE_IMAGE": "img" } });
        assert_eq!(key_of("sha256:base", &dockerfile, &[]), "5cb9d9f90d82d5c0");
    }

    #[test]
    fn an_unnamed_file_is_removed_only_after_it_stayed_unnamed() {
        let directory = tempfile::tempdir().expect("a directory");
        let recipes = super::super::Recipes::load(directory.path(), &directory.path().join("node"))
            .expect("readable");
        let draft = recipes
            .save_file("draft.txt", b"not saved yet")
            .expect("kept");
        let named = recipes
            .save_file("named.txt", b"in a recipe")
            .expect("kept");
        recipes.write().bakes.insert(
            "firefox".into(),
            json!({ "app_id": "firefox", "files": [named] }),
        );
        let mut unused = HashMap::new();
        sweep_files(&recipes, &mut unused, 1000.0);
        let mut stored = recipes.stored_files();
        stored.sort();
        let mut both = vec![
            draft["hash"].as_str().expect("a hash").to_owned(),
            named["hash"].as_str().expect("a hash").to_owned(),
        ];
        both.sort();
        assert_eq!(stored, both);
        sweep_files(&recipes, &mut unused, 1000.0 + UNUSED_FILE_SECONDS);
        assert_eq!(
            recipes.stored_files(),
            [named["hash"].as_str().expect("a hash")]
        );
        assert!(unused.is_empty());
    }

    #[test]
    fn the_files_of_every_kept_version_stay() {
        let directory = tempfile::tempdir().expect("a directory");
        let recipes = super::super::Recipes::load(directory.path(), &directory.path().join("node"))
            .expect("readable");
        let old = recipes.save_file("old.txt", b"in version 1").expect("kept");
        recipes.write().recipes.insert(
            "r".into(),
            json!({ "id": "r", "name": "Tools", "base_app_id": "firefox", "versions": [
                { "version": 1, "files": [old] }, { "version": 2, "files": [] },
            ] }),
        );
        let mut unused = HashMap::new();
        sweep_files(&recipes, &mut unused, 1000.0 + UNUSED_FILE_SECONDS);
        assert!(unused.is_empty());
        assert_eq!(recipes.stored_files().len(), 1);
    }

    #[test]
    fn an_export_gives_its_file_or_where_its_link_leads() {
        let mut archive = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_ustar();
        header.set_entry_type(tar::EntryType::Symlink);
        header.set_size(0);
        archive
            .append_link(&mut header, "os-release", "../usr/lib/os-release")
            .expect("a link");
        let linked = archive.into_inner().expect("an archive");
        assert_eq!(
            read_member(&linked),
            (String::new(), "../usr/lib/os-release".into())
        );
        let mut archive = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_ustar();
        header.set_size(10);
        header.set_mode(0o644);
        archive
            .append_data(&mut header, "os-release", &b"ID=ubuntu\n"[..])
            .expect("a file");
        let file = archive.into_inner().expect("an archive");
        assert_eq!(read_member(&file), ("ID=ubuntu\n".into(), String::new()));
    }

    use crate::docker::stand_in::{self, Engine};

    const IMAGE: &str = "lscr.io/linuxserver/firefox:latest";

    /// What an export of each path gives: `/etc/os-release` a link to `../usr/lib/os-release`,
    /// which holds Ubuntu's.
    fn releases() -> HashMap<String, Vec<u8>> {
        let mut link = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_ustar();
        header.set_entry_type(tar::EntryType::Symlink);
        header.set_size(0);
        link.append_link(&mut header, "os-release", "../usr/lib/os-release")
            .expect("a link");
        let mut file = tar::Builder::new(Vec::new());
        let release = b"ID=ubuntu\nID_LIKE=debian\nPRETTY_NAME=Ubuntu\n";
        let mut header = tar::Header::new_ustar();
        header.set_size(release.len() as u64);
        header.set_mode(0o644);
        file.append_data(&mut header, "os-release", &release[..])
            .expect("a file");
        [
            (
                "/etc/os-release".to_owned(),
                link.into_inner().expect("an archive"),
            ),
            (
                "/usr/lib/os-release".to_owned(),
                file.into_inner().expect("an archive"),
            ),
        ]
        .into()
    }

    /// A server on the stand-in engine, which holds the image `firefox` runs; `firefox` as it is
    /// installed.
    async fn baking(dir: &std::path::Path) -> (Arc<App>, stand_in::Running, Map<String, Value>) {
        let app = crate::api::tests::start_with(dir, &[("default_provider", "docker")]);
        let Value::Object(record) = json!({
            "id": "firefox", "source": "test", "source_app_id": "firefox", "app_template": "Default",
            "users": ["all"], "groups": ["all"], "auto_update": false, "home_directories": false,
            "is_meta_app": false,
            "overrides": { "name": "Firefox", "logo": "", "url": "", "provider": "docker", "provider_config": {
                "image": IMAGE, "port": 3000, "type": "browser", "extensions": [], "nvidia_support": false,
                "dri3_support": false, "url_support": false, "open_support": false,
            } },
        }) else {
            unreachable!("an object literal")
        };
        let installed = app
            .catalog
            .write()
            .await
            .set_record(record)
            .expect("resolved");
        let engine = Engine {
            images: [(IMAGE.to_owned(), "sha256:base1".to_owned())].into(),
            archives: releases(),
            ..Engine::default()
        };
        (app, stand_in::start(engine).await, installed)
    }

    fn packages(app_id: &str, names: &[&str]) -> Map<String, Value> {
        let body =
            json!({ "app_id": app_id, "steps": [{ "kind": "packages", "packages": names }] });
        crate::bakery::recipe(body.as_object().expect("an object")).expect("a recipe")
    }

    fn keep(app: &App, recipe: &Map<String, Value>) {
        let app_id = recipe["app_id"].as_str().expect("an id").to_owned();
        app.bakery
            .write()
            .bakes
            .insert(app_id, Value::Object(recipe.clone()));
    }

    async fn image(
        app: &Arc<App>,
        installed: &Map<String, Value>,
    ) -> Result<Option<String>, (StatusCode, String)> {
        let recipe = app.bakery.recipe_for(installed, None);
        image_for(app, installed, recipe, &|_, _| {}).await
    }

    /// Wait for what the background bakes make to come about.
    async fn settled(done: impl Fn() -> bool) {
        for _ in 0..1000 {
            if done() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the background bakes did not settle");
    }

    #[tokio::test]
    async fn the_distribution_is_read_from_the_image_through_its_link() {
        let dir = tempfile::tempdir().expect("a directory");
        let (app, _engine, installed) = baking(dir.path()).await;
        let base = base_of(&app, &installed, false).await.expect("a base");
        assert_eq!(
            json!([
                base["family"],
                base["manager"],
                base["distribution"],
                base["image_id"]
            ]),
            json!(["debian", "apt", "Ubuntu", "sha256:base1"])
        );
    }

    #[tokio::test]
    async fn a_launch_waits_for_the_first_bake_and_then_runs_the_last_good_one() {
        let dir = tempfile::tempdir().expect("a directory");
        let (app, engine, installed) = baking(dir.path()).await;
        assert_eq!(image(&app, &installed).await, Ok(None));
        keep(&app, &packages("firefox", &["vim"]));
        let first = image(&app, &installed)
            .await
            .expect("an image")
            .expect("baked");
        assert!(
            first.starts_with(&format!("{IMAGE_PREFIX}/firefox:")),
            "{first}"
        );
        {
            let engine = engine.held();
            assert_eq!(engine.built[0].names, ["Dockerfile"]);
            assert_eq!(engine.built[0].labels[BAKE_LABEL], "firefox");
        }
        assert_eq!(image(&app, &installed).await, Ok(Some(first.clone())));
        assert_eq!(engine.held().built.len(), 1);
        // A recipe that stops building leaves sessions on the image that built.
        keep(&app, &packages("firefox", &["nope"]));
        engine.held().failing = Some("E: Unable to locate package nope".into());
        assert_eq!(image(&app, &installed).await, Ok(Some(first.clone())));
        settled(|| app.bakery.status_of("firefox")["state"] == "error").await;
        assert_eq!(image(&app, &installed).await, Ok(Some(first)));
        let status = app.bakery.status_of("firefox");
        assert!(
            status["error"]
                .as_str()
                .is_some_and(|error| error.contains("nope")),
            "{status:?}"
        );
    }

    #[tokio::test]
    async fn a_launch_fails_where_no_image_was_ever_baked() {
        let dir = tempfile::tempdir().expect("a directory");
        let (app, engine, installed) = baking(dir.path()).await;
        keep(&app, &packages("firefox", &["vim"]));
        engine.held().failing = Some("E: Unable to locate package vim".into());
        let refused = image(&app, &installed).await.map_err(|(status, _)| status);
        assert_eq!(refused, Err(StatusCode::INTERNAL_SERVER_ERROR));
    }

    #[tokio::test]
    async fn a_pulled_base_is_baked_again_under_a_new_tag() {
        let dir = tempfile::tempdir().expect("a directory");
        let (app, engine, installed) = baking(dir.path()).await;
        keep(&app, &packages("firefox", &["vim"]));
        let first = image(&app, &installed)
            .await
            .expect("an image")
            .expect("baked");
        engine
            .held()
            .images
            .insert(IMAGE.into(), "sha256:base2".into());
        base_pulled(&app, IMAGE).await;
        settled(|| {
            engine.held().built.len() == 2
                && app.bakery.status_of("firefox")["image"] != first.as_str()
        })
        .await;
        let second = image(&app, &installed)
            .await
            .expect("an image")
            .expect("baked");
        assert_ne!(first, second);
        assert_eq!(engine.held().built.len(), 2);
        assert_eq!(app.bakery.status_of("firefox")["image"], json!(second));
    }

    #[tokio::test]
    async fn a_paused_recipe_and_a_backend_that_builds_nothing() {
        let dir = tempfile::tempdir().expect("a directory");
        let app = crate::api::tests::start_with(dir.path(), &[("default_provider", "docker")]);
        let installed =
            json!({ "id": "firefox", "name": "Firefox", "provider_config": { "image": IMAGE } });
        let installed = installed.as_object().expect("an object");
        let mut paused = packages("firefox", &["vim"]);
        paused.insert("enabled".into(), json!(false));
        assert_eq!(
            image_for(&app, installed, Some(paused), &|_, _| {}).await,
            Ok(None)
        );
        let other = tempfile::tempdir().expect("a directory");
        let kube =
            crate::api::tests::start_with(other.path(), &[("default_provider", "kubernetes")]);
        let refused = image_for(
            &kube,
            installed,
            Some(packages("firefox", &["vim"])),
            &|_, _| {},
        )
        .await
        .map_err(|(status, _)| status);
        assert_eq!(refused, Err(StatusCode::CONFLICT));
    }

    #[tokio::test]
    async fn the_recipe_and_its_files_are_shared_records() {
        let dir = tempfile::tempdir().expect("a directory");
        let (app, engine, installed) = baking(dir.path()).await;
        let kept = app
            .bakery
            .save_file("corp.pem", b"certificate")
            .expect("kept");
        let body = json!({ "app_id": "firefox", "files": [kept], "steps": [{ "kind": "certificates", "files": ["corp.pem"] }] });
        let recipe = crate::bakery::recipe(body.as_object().expect("an object")).expect("a recipe");
        app.bakery.validate(&recipe, true).expect("valid");
        {
            let mut held = app.bakery.write();
            held.bakes
                .insert("firefox".into(), Value::Object(recipe.clone()));
            app.bakery.save(&held).expect("saved");
        }
        let again = crate::bakery::Recipes::load(
            std::path::Path::new(&app.settings.bakery_path),
            std::path::Path::new(&app.settings.node_state_path),
        )
        .expect("readable");
        assert_eq!(
            again.get("firefox").expect("kept")["files"][0]["hash"],
            kept["hash"]
        );
        image(&app, &installed).await.expect("an image");
        assert_eq!(
            engine.held().built[0].names,
            ["Dockerfile", "files/corp.pem"]
        );
        let mut forged = recipe;
        forged["files"][0]["hash"] = json!("0".repeat(64));
        assert!(app.bakery.validate(&forged, true).is_err());
    }
}
