// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The `sealskin` executable: the settings from the environment, the server's state, its proxy,
//! and the API on `api_port` until `SIGINT` or `SIGTERM`, which end the proxy's process group too.

use std::process::ExitCode;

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
}

/// End the proxy's process group.
fn stop_caddy(caddy: Option<&tokio::process::Child>) {
    let Some(pid) = caddy
        .and_then(tokio::process::Child::id)
        .and_then(|pid| i32::try_from(pid).ok())
    else {
        return;
    };
    log::info!("Stopping Caddy process group (PID: {pid})...");
    let _ = nix::sys::signal::killpg(
        nix::unistd::Pid::from_raw(pid),
        nix::sys::signal::Signal::SIGTERM,
    );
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

async fn serve(settings: Settings) -> Result<(), Box<dyn std::error::Error>> {
    let port = u16::try_from(settings.api_port)?;
    sealskin::server::set_container_name(sealskin::provider::own_container_name(&settings).await);
    App::open_store(&settings).map_err(|error| StartupFailed(error.0))?;
    let app = App::start(settings)?;
    let caddy = app.run_caddy();
    let prepared = match app.inspect_self().await {
        Ok(()) => {
            sealskin::api::reconcile_sessions(&app).await;
            app.prepare().await
        }
        Err(error) => Err(error),
    };
    if let Err(error) = prepared {
        stop_caddy(caddy.as_ref());
        log::error!("Application startup failed. Exiting.");
        return Err(Box::new(StartupFailed(error.0)));
    }
    sealskin::api::start_jobs(&app);
    log::info!(
        "SealSkin API server {} starting up on port {port}...",
        app.version
    );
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
    let served = axum::serve(
        listener,
        sealskin::api::router(app.clone())
            .into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown())
    .await;
    sealskin::api::shut_down(&app).await;
    stop_caddy(caddy.as_ref());
    log::info!("All services shut down.");
    Ok(served?)
}

fn main() -> ExitCode {
    let settings = Settings::from_env();
    let _ = log::set_logger(&sealskin::logging::Logger);
    log::set_max_level(sealskin::logging::level(&settings.log_level));
    log::info!(
        target: "root",
        "Logging configured with level: {}",
        settings.log_level.to_uppercase()
    );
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
    match runtime.block_on(serve(settings)) {
        Ok(()) => ExitCode::SUCCESS,
        // uvicorn's status for a lifespan that failed to start.
        Err(error) if error.is::<StartupFailed>() => {
            log::error!("{error}");
            ExitCode::from(3)
        }
        Err(error) => {
            log::error!("{error}");
            ExitCode::FAILURE
        }
    }
}
