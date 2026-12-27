// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The `sealskin` executable: the settings from the environment, the server's state, its proxy,
//! and the API on `api_port` until `SIGINT` or `SIGTERM`, which end the proxy's process group too.

use std::process::ExitCode;
use std::sync::Arc;

use sealskin::server::App;
use sealskin::settings::Settings;

/// Wait for `SIGINT` or `SIGTERM`.
async fn shutdown() {
    use tokio::signal::unix::{SignalKind, signal};
    let (Ok(mut interrupt), Ok(mut terminate)) = (
        signal(SignalKind::interrupt()),
        signal(SignalKind::terminate()),
    ) else {
        std::future::pending::<()>().await;
        return;
    };
    tokio::select! {
        _ = interrupt.recv() => {}
        _ = terminate.recv() => {}
    }
    uvicorn("Shutting down");
}

/// A line of uvicorn's own, which the Python server lets through at `DEBUG` alone.
fn uvicorn(line: &str) {
    if log::max_level() >= log::LevelFilter::Debug {
        sealskin::log_as!("uvicorn.error", info, "{line}");
    }
}

/// End the proxy's process group, killing it if it is still there after 5 s.
async fn stop_caddy(caddy: Option<tokio::process::Child>) {
    use nix::sys::signal::{Signal, killpg};
    let Some(mut caddy) = caddy.filter(|caddy| caddy.id().is_some()) else {
        return;
    };
    if !matches!(caddy.try_wait(), Ok(None)) {
        return;
    }
    let Some(pid) = caddy.id().and_then(|pid| i32::try_from(pid).ok()) else {
        return;
    };
    let group = nix::unistd::Pid::from_raw(pid);
    log::info!("Stopping Caddy process group (PID: {pid})...");
    if killpg(group, Signal::SIGTERM).is_err() {
        log::warn!("Caddy process already stopped.");
        return;
    }
    match tokio::time::timeout(std::time::Duration::from_secs(5), caddy.wait()).await {
        Ok(_) => log::info!("Caddy process stopped."),
        Err(_) => {
            log::warn!("Caddy did not terminate gracefully, killing.");
            let _ = killpg(group, Signal::SIGKILL);
        }
    }
}

/// The start past the server's state failed, as a lifespan that raises fails uvicorn's.
#[derive(Debug)]
struct StartupFailed(String);

impl std::fmt::Display for StartupFailed {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for StartupFailed {}

/// Log a failed start as uvicorn logs a lifespan that raised: what went wrong, then that it exits.
fn startup_failed(why: String) -> StartupFailed {
    sealskin::log_as!("uvicorn.error", error, "{why}");
    sealskin::log_as!(
        "uvicorn.error",
        error,
        "Application startup failed. Exiting."
    );
    StartupFailed(why)
}

async fn serve(settings: Settings) -> Result<(), Box<dyn std::error::Error>> {
    let port = u16::try_from(settings.api_port)?;
    log::info!("Starting API server on port {port}...");
    if std::path::Path::new(&settings.ui_path).is_dir() {
        sealskin::log_as!(
            "app.routers.ui",
            info,
            "Serving web UI from {}",
            settings.ui_path
        );
    } else {
        sealskin::log_as!(
            "app.routers.ui",
            error,
            "Web UI directory '{}' does not exist. Build the client (cd client && npm run build) or set SEALSKIN_UI_PATH. /ui will return 404.",
            settings.ui_path
        );
    }
    uvicorn(&format!("Started server process [{}]", std::process::id()));
    uvicorn("Waiting for application startup.");
    sealskin::log_as!(
        "app.api",
        info,
        "SealSkin API server {} starting up...",
        sealskin::server::VERSION.trim()
    );
    sealskin::server::set_container_name(sealskin::provider::own_container_name(&settings).await);
    if let Err(error) = App::open_store(&settings) {
        return Err(Box::new(startup_failed(error.0)));
    }
    let app = match App::start(settings) {
        Ok(app) => app,
        Err(error) => return Err(Box::new(startup_failed(error.0))),
    };
    let caddy = app.run_caddy();
    // Whatever ends the server ends the proxy: left behind, it holds the ports of the next start
    // and marks its requests with a secret that start does not know. One a kill leaves is ended by
    // the next `run_caddy`.
    let ended = listen(&app, port).await;
    stop_caddy(caddy).await;
    ended
}

/// Finish the start behind the proxy, then answer the API until a signal ends it, in the start too.
async fn listen(app: &Arc<App>, port: u16) -> Result<(), Box<dyn std::error::Error>> {
    let mut stopped = Box::pin(shutdown());
    let prepared = tokio::select! {
        biased;
        () = &mut stopped => {
            sealskin::api::shut_down(app).await;
            return Ok(());
        }
        prepared = async {
            app.inspect_self().await?;
            sealskin::api::reconcile_sessions(app).await;
            app.prepare().await
        } => prepared,
    };
    match prepared {
        Ok(cached) => sealskin::api::start_jobs(app, cached),
        Err(error) => return Err(Box::new(startup_failed(error.0))),
    }
    // Every address, IPv6's and IPv4's, as uvicorn's `host=""` takes them; IPv4's alone where IPv6 is off.
    let listener = match tokio::net::TcpListener::bind((std::net::Ipv6Addr::UNSPECIFIED, port))
        .await
    {
        Ok(listener) => listener,
        Err(_) => tokio::net::TcpListener::bind((std::net::Ipv4Addr::UNSPECIFIED, port)).await?,
    };
    // Each reply leaves at once, as asyncio's sockets do: TCP_NODELAY, or a reply's last segment
    // waits out the client's delayed acknowledgement (40 ms on Linux).
    let listener = axum::serve::ListenerExt::tap_io(listener, |stream| {
        if let Err(error) = stream.set_nodelay(true) {
            log::warn!("Could not set TCP_NODELAY on a connection: {error}");
        }
    });
    uvicorn("Application startup complete.");
    uvicorn(&format!(
        "Uvicorn running on http://:{port} (Press CTRL+C to quit)"
    ));
    let served = axum::serve(
        listener,
        sealskin::api::router(app.clone())
            .into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown(stopped)
    .await;
    uvicorn("Waiting for application shutdown.");
    sealskin::api::shut_down(app).await;
    uvicorn("Application shutdown complete.");
    uvicorn(&format!("Finished server process [{}]", std::process::id()));
    Ok(served?)
}

fn main() -> ExitCode {
    // The settings' own errors are logged as they are read, before the level is known.
    let _ = log::set_logger(&sealskin::logging::Logger);
    log::set_max_level(log::LevelFilter::Warn);
    let settings = Settings::from_env();
    let level = sealskin::logging::level(&settings.log_level);
    log::set_max_level(level.unwrap_or(log::LevelFilter::Info));
    if level.is_none() {
        sealskin::log_as!(
            "root",
            warn,
            "Unknown level: {}; logging at INFO.",
            sealskin::users::python_repr(&settings.log_level.to_uppercase())
        );
    }
    log::info!(
        target: "root",
        "Logging configured with level: {}",
        settings.log_level.to_uppercase()
    );
    if !std::path::Path::new(&settings.server_private_key_path).exists() {
        sealskin::log_as!(
            "app.security",
            error,
            "Key file not found: {}. Exiting.",
            settings.server_private_key_path
        );
        log::info!("All services shut down.");
        return ExitCode::FAILURE;
    }
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            log::error!("Could not start the runtime: {error}");
            return ExitCode::FAILURE;
        }
    };
    let code = match runtime.block_on(serve(settings)) {
        Ok(()) => ExitCode::SUCCESS,
        // uvicorn's status for a lifespan that failed to start.
        Err(error) if error.is::<StartupFailed>() => ExitCode::from(3),
        Err(error) => {
            log::error!("{error}");
            ExitCode::FAILURE
        }
    };
    // Every end, as the Python server's `main` ends in its `finally`.
    log::info!("All services shut down.");
    code
}
