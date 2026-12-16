// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The server's log, line for line in the Python server's `logging_config` format, so whatever
//! reads one server's log reads the other's.
//!
//! A line is `[time] [LEVEL] [logger] message` on standard output: the host's local time to the
//! second, Python's level names (`WARNING`, not `WARN`), and as the logger the Python module that
//! writes the same lines ([`logger`]). A message's line breaks are written as `\r` and `\n`, so
//! no logged value can start a line of its own.

use std::borrow::Cow;
use std::io::Write as _;

/// Where a module of this crate does the work of a Python module of another name, that module's
/// logger; any other module logs as `app.` and its first segment. Longer prefixes first.
const PORTED: &[(&str, &str)] = &[
    ("api::sessions::launch", "app.launch"),
    ("api::sessions::files", "app.routers.files"),
    ("api::sessions::own", "app.routers.sessions"),
    ("api::sessions::pages", "app.routers.sessions"),
    ("api::sessions::presence", "app.presence"),
    ("api::sessions::shares", "app.routers.shares"),
    ("api::sessions::uploads", "app.routers.uploads"),
    ("api::cluster::rooms", "app.collaboration"),
    ("api::cluster::moves", "app.homes"),
    ("api::proxy_auth", "app.proxy_auth"),
    ("api::providers", "app.routers.sso"),
    ("api::sessions", "app.launch"),
    ("api::auth", "app.routers.sso"),
    ("api::apps", "app.routers.admin"),
    ("api::ui", "app.routers.ui"),
    ("vpn::hubs", "app.vpn_kube"),
    ("kubernetes", "app.providers.kubernetes_provider"),
    ("provider", "app.providers.docker_provider"),
    ("backend", "app.docker_utils"),
    ("docker", "app.docker_utils"),
    ("catalog", "app.config_store"),
    ("running", "app.config_store"),
    ("server", "app.api"),
    ("users", "app.user_manager"),
    ("e2ee", "app.security"),
];

/// Logs at `$level` (`info`, `warn`, ...) as the Python logger `$logger`, for a line the calling
/// module writes in the place of another Python module than the one [`logger`] names for it.
#[macro_export]
macro_rules! log_as {
    ($logger:literal, $level:ident, $($arg:tt)+) => {
        log::$level!(target: $logger, $($arg)+)
    };
}

/// The log of the running server, at the level `set_max_level` leaves.
pub struct Logger;

impl log::Log for Logger {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.level() <= log::max_level()
    }

    fn log(&self, record: &log::Record<'_>) {
        if self.enabled(record.metadata()) {
            let time = jiff::ZonedDateTime::now()
                .strftime("%Y-%m-%d %H:%M:%S")
                .to_string();
            let line = line(
                &time,
                record.level(),
                record.target(),
                &record.args().to_string(),
            );
            let _ = std::io::stdout().lock().write_all(line.as_bytes());
        }
    }

    fn flush(&self) {
        let _ = std::io::stdout().flush();
    }
}

/// The level `log_level` names, as Python's `logging` reads the name; none for a name it does
/// not know. `CRITICAL` keeps errors, the level nearest it.
#[must_use]
pub fn level(name: &str) -> Option<log::LevelFilter> {
    match name.to_uppercase().as_str() {
        "DEBUG" | "NOTSET" => Some(log::LevelFilter::Debug),
        "INFO" => Some(log::LevelFilter::Info),
        "WARNING" | "WARN" => Some(log::LevelFilter::Warn),
        "ERROR" | "CRITICAL" | "FATAL" => Some(log::LevelFilter::Error),
        _ => None,
    }
}

/// One line of the log, its newline included.
fn line(time: &str, level: log::Level, target: &str, message: &str) -> String {
    let level = match level {
        log::Level::Error => "ERROR",
        log::Level::Warn => "WARNING",
        log::Level::Info => "INFO",
        log::Level::Debug | log::Level::Trace => "DEBUG",
    };
    let message = message.replace('\r', "\\r").replace('\n', "\\n");
    format!("[{time}] [{level}] [{}] {message}\n", logger(target))
}

/// The Python logger whose lines the module `target` writes; a dependency's target is kept.
fn logger(target: &str) -> Cow<'_, str> {
    let path = match target.strip_prefix("sealskin") {
        Some("") => return Cow::Borrowed("app.main"),
        Some(rest) => match rest.strip_prefix("::") {
            Some(path) => path,
            None => return Cow::Borrowed(target),
        },
        None => return Cow::Borrowed(target),
    };
    PORTED
        .iter()
        .find(|(prefix, _)| {
            path.strip_prefix(prefix)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with("::"))
        })
        .map_or_else(
            || Cow::Owned(format!("app.{}", path.split("::").next().unwrap_or(path))),
            |(_, name)| Cow::Borrowed(*name),
        )
}

/// The messages logged in a test binary, for the tests that read them.
#[cfg(test)]
pub(crate) mod captured {
    use std::sync::{Mutex, Once};

    static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());

    struct Capture;

    impl log::Log for Capture {
        fn enabled(&self, _: &log::Metadata<'_>) -> bool {
            true
        }

        fn log(&self, record: &log::Record<'_>) {
            LINES
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(format!("{} {}", record.level(), record.args()));
        }

        fn flush(&self) {}
    }

    /// Start keeping what is logged, once per test binary.
    pub(crate) fn start() {
        static STARTED: Once = Once::new();
        STARTED.call_once(|| {
            if log::set_logger(&Capture).is_ok() {
                log::set_max_level(log::LevelFilter::Trace);
            }
        });
    }

    /// The messages logged so far that contain `text`.
    pub(crate) fn containing(text: &str) -> Vec<String> {
        LINES
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter(|line| line.contains(text))
            .cloned()
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_reads_as_the_python_servers_format_writes_it() {
        // logging.Formatter("[%(asctime)s] [%(levelname)s] [%(name)s] %(message)s", "%Y-%m-%d %H:%M:%S")
        // through OneLine, for logging.getLogger("app.user_manager").warning("a\r\nb").
        assert_eq!(
            line(
                "2026-12-16 21:00:00",
                log::Level::Warn,
                "sealskin::users",
                "a\r\nb"
            ),
            "[2026-12-16 21:00:00] [WARNING] [app.user_manager] a\\r\\nb\n"
        );
        assert_eq!(
            line("2026-12-16 21:00:00", log::Level::Info, "sealskin", "x"),
            "[2026-12-16 21:00:00] [INFO] [app.main] x\n"
        );
    }

    #[test]
    fn a_logged_value_cannot_start_a_line_of_its_own() {
        assert_eq!(
            line(
                "t",
                log::Level::Info,
                "sealskin::launch",
                "Attempted to stop session x\r\n[ERROR] forged"
            ),
            "[t] [INFO] [app.launch] Attempted to stop session x\\r\\n[ERROR] forged\n"
        );
    }

    #[test]
    fn a_level_is_named_as_python_names_it() {
        for (name, expected) in [
            ("debug", Some(log::LevelFilter::Debug)),
            ("NOTSET", Some(log::LevelFilter::Debug)),
            ("Info", Some(log::LevelFilter::Info)),
            ("WARN", Some(log::LevelFilter::Warn)),
            ("warning", Some(log::LevelFilter::Warn)),
            ("ERROR", Some(log::LevelFilter::Error)),
            ("CRITICAL", Some(log::LevelFilter::Error)),
            ("fatal", Some(log::LevelFilter::Error)),
            ("", None),
            (" INFO", None),
            ("VERBOSE", None),
        ] {
            assert_eq!(level(name), expected, "{name:?}");
        }
    }

    #[test]
    fn a_module_logs_as_the_python_module_doing_its_work() {
        for (target, expected) in [
            ("sealskin::audit", "app.audit"),
            ("sealskin::sso::oidc", "app.sso"),
            ("sealskin::api::sessions", "app.launch"),
            ("sealskin::api::sessions::shares", "app.routers.shares"),
            ("sealskin::api::sessionsx", "app.api"),
            (
                "sealskin::kubernetes::gpus",
                "app.providers.kubernetes_provider",
            ),
            ("sealskin::vpn::gateways", "app.vpn"),
            ("sealskin::vpn::hubs", "app.vpn_kube"),
            ("sealskinx", "sealskinx"),
            ("rustls::client", "rustls::client"),
        ] {
            assert_eq!(logger(target), expected, "{target}");
        }
    }
}
