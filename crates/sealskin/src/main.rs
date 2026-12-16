// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The `sealskin` executable: the settings from the environment, the server's state, its proxy,
//! and the API on `api_port` until `SIGINT` or `SIGTERM`, which end the proxy's process group too.

use std::io::Write as _;
use std::process::ExitCode;

use sealskin::server::App;
use sealskin::settings::Settings;

/// Log lines to standard error at the level `log_level` names.
struct Logger;

impl log::Log for Logger {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.level() <= log::max_level()
    }

    fn log(&self, record: &log::Record<'_>) {
        if self.enabled(record.metadata()) {
            let _ = writeln!(
                std::io::stderr(),
                "{} - {} - {}",
                record.target(),
                record.level(),
                one_line(&record.args().to_string())
            );
        }
    }

    fn flush(&self) {}
}

/// A message with its line breaks written as `\r` and `\n`, as the Python server's `OneLine`
/// writes them, so no logged value can start a line of its own.
fn one_line(message: &str) -> String {
    message.replace('\r', "\\r").replace('\n', "\\n")
}

fn level(name: &str) -> log::LevelFilter {
    match name.to_uppercase().as_str() {
        "DEBUG" => log::LevelFilter::Debug,
        "WARNING" | "WARN" => log::LevelFilter::Warn,
        "ERROR" | "CRITICAL" => log::LevelFilter::Error,
        _ => log::LevelFilter::Info,
    }
}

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
    let _ = log::set_logger(&Logger);
    log::set_max_level(level(&settings.log_level));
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

#[cfg(test)]
mod tests {
    #[test]
    fn a_logged_value_cannot_start_a_line_of_its_own() {
        assert_eq!(
            super::one_line("Attempted to stop session x\r\n[ERROR] forged"),
            "Attempted to stop session x\\r\\n[ERROR] forged"
        );
        assert_eq!(super::one_line("plain"), "plain");
    }
}
