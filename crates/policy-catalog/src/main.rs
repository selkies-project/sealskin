// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Build the browser policy catalogs from the engines' own policy definitions.
//!
//! Chromium keeps one YAML file per policy under `components/policy/resources/templates`; Firefox
//! keeps one JSON Schema of every policy. Both are read at a pinned revision and written in one
//! shape to `<output>/<engine>.json`, one policy per line, so that a refresh shows as a diff:
//!
//! ```text
//! cargo run -p policy-catalog
//! cargo run -p policy-catalog -- --chromium <commit> --firefox <commit>
//! cargo run -p policy-catalog -- --translations
//! ```
//!
//! `--translations` writes nothing but the translations the engines publish of those texts, to
//! `<output>/l10n/<engine>.<language>.json` for the languages of the web UI. They are build
//! output, made when the server is packaged and kept out of the repository. A text an engine has
//! not translated stays English.
//!
//! A policy of the catalog carries `name`, `group`, `title`, `description`, `schema`, and, where
//! they apply, `example`, `since`, `recommended` (Chromium: may be a default the user changes),
//! `restart` (Firefox: read at start only), `deprecated`, and `common` (its place in the short
//! list the editor shows first). `schema` is JSON Schema cut down to `type`, `enum` with
//! `x-labels`, `items`, `properties`, `required`, `minimum`, `maximum`, `format`, and
//! `description`; an empty schema takes any JSON value.

mod chromium;
mod fetch;
mod firefox;
mod python;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use serde_json::{Map, Value};

use crate::python::{Layout, dumps};

const CHROMIUM_REVISION: &str = "b760e58eb02c59981c5d4fa06dbed8c16fe5848e";
const FIREFOX_REVISION: &str = "d7161e35da7704cff60e48ee86fb7747ffcc93c7";
const FIREFOX_L10N_REVISION: &str = "fd150ccad0a5326cae85d8ad1febc2d0e10d85a5";

/// Where the catalogs are written, from the repository's root.
const OUTPUT: &str = "crates/sealskin/assets/browser_policy_catalog";

/// The locale each engine publishes for a language of the web UI.
const CHROMIUM_LOCALES: [(&str, &str); 13] = [
    ("de", "de"),
    ("es", "es"),
    ("fr", "fr"),
    ("it", "it"),
    ("ja", "ja"),
    ("ko", "ko"),
    ("nl", "nl"),
    ("pt", "pt-BR"),
    ("ru", "ru"),
    ("th", "th"),
    ("tr", "tr"),
    ("vi", "vi"),
    ("zh", "zh-CN"),
];
const FIREFOX_LOCALES: [(&str, &str); 17] = [
    ("ar", "ar"),
    ("da", "da"),
    ("de", "de"),
    ("es", "es-ES"),
    ("fil", "tl"),
    ("fr", "fr"),
    ("hi", "hi-IN"),
    ("it", "it"),
    ("ja", "ja"),
    ("ko", "ko"),
    ("nl", "nl"),
    ("pt", "pt-BR"),
    ("ru", "ru"),
    ("th", "th"),
    ("tr", "tr"),
    ("vi", "vi"),
    ("zh", "zh-CN"),
];

/// The policies the editor lists before any search, in the order shown.
const CHROMIUM_COMMON: &[&str] = &[
    "HomepageLocation",
    "HomepageIsNewTabPage",
    "ShowHomeButton",
    "NewTabPageLocation",
    "RestoreOnStartup",
    "RestoreOnStartupURLs",
    "ManagedBookmarks",
    "BookmarkBarEnabled",
    "EditBookmarksEnabled",
    "URLAllowlist",
    "URLBlocklist",
    "ExtensionInstallForcelist",
    "ExtensionInstallAllowlist",
    "ExtensionInstallBlocklist",
    "IncognitoModeAvailability",
    "DeveloperToolsAvailability",
    "BrowserGuestModeEnabled",
    "BrowserAddPersonEnabled",
    "BrowserSignin",
    "SyncDisabled",
    "PasswordManagerEnabled",
    "DownloadRestrictions",
    "DownloadDirectory",
    "PromptForDownloadLocation",
    "PrintingEnabled",
    "DefaultPopupsSetting",
    "DefaultNotificationsSetting",
    "DefaultSearchProviderEnabled",
    "DefaultSearchProviderName",
    "DefaultSearchProviderSearchURL",
    "ProxySettings",
    "DnsOverHttpsMode",
    "CACertificates",
    "ClearBrowsingDataOnExitList",
    "SafeBrowsingProtectionLevel",
    "TranslateEnabled",
    "DefaultBrowserSettingEnabled",
    "MetricsReportingEnabled",
];
const FIREFOX_COMMON: &[&str] = &[
    "Homepage",
    "ShowHomeButton",
    "NewTabPage",
    "OverrideFirstRunPage",
    "ManagedBookmarks",
    "DisplayBookmarksToolbar",
    "NoDefaultBookmarks",
    "WebsiteFilter",
    "ExtensionSettings",
    "Extensions",
    "InstallAddonsPermission",
    "DisablePrivateBrowsing",
    "DisableDeveloperTools",
    "BlockAboutConfig",
    "DisableFirefoxAccounts",
    "PasswordManagerEnabled",
    "OfferToSaveLogins",
    "AutofillAddressEnabled",
    "AutofillCreditCardEnabled",
    "DisableFormHistory",
    "DownloadDirectory",
    "PromptForDownloadLocation",
    "PrintingEnabled",
    "PopupBlocking",
    "SearchEngines",
    "Proxy",
    "DNSOverHTTPS",
    "Certificates",
    "SanitizeOnShutdown",
    "EnableTrackingProtection",
    "TranslateEnabled",
    "DontCheckDefaultBrowser",
    "DisableAppUpdate",
    "DisableTelemetry",
    "DisableFirefoxStudies",
    "Preferences",
];

/// An engine's policies in the catalog's shape.
pub struct Catalog {
    engine: &'static str,
    source: &'static str,
    revision: String,
    /// Each group's id and title, in the order of their ids.
    groups: Vec<(String, String)>,
    policies: Vec<Map<String, Value>>,
    /// The English messages of Chromium's texts; none for Firefox.
    messages: chromium::Messages,
}

/// The texts of a catalog in one language.
pub struct Translation {
    revision: String,
    locale: String,
    groups: Map<String, Value>,
    policies: Map<String, Value>,
}

/// `value` when it is a full commit hash, which is all the fetched URLs take in its place.
fn commit(value: &str) -> Result<String, String> {
    if value.len() == 40
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        Ok(value.to_owned())
    } else {
        Err(format!("'{value}' is not a full commit hash"))
    }
}

/// The repository's root, as this crate's sources sit in it.
fn repository() -> PathBuf {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    root.canonicalize().unwrap_or(root)
}

/// Number the policies of the short list, and stop on a name the catalog lost or one deprecated.
fn mark_common(catalog: &mut Catalog, names: &[&str]) -> Result<(), String> {
    let place_of = |name: &str| {
        catalog
            .policies
            .iter()
            .position(|policy| policy["name"].as_str() == Some(name))
    };
    let missing: Vec<&str> = names
        .iter()
        .copied()
        .filter(|name| place_of(name).is_none())
        .collect();
    if !missing.is_empty() {
        return Err(format!(
            "{}: the common list names policies the source no longer has: {}",
            catalog.engine,
            missing.join(", ")
        ));
    }
    let places: Vec<usize> = names.iter().filter_map(|name| place_of(name)).collect();
    let stale: Vec<&str> = names
        .iter()
        .zip(&places)
        .filter(|&(_, &place)| python::truthy(catalog.policies[place].get("deprecated")))
        .map(|(name, _)| *name)
        .collect();
    if !stale.is_empty() {
        return Err(format!(
            "{}: the common list names deprecated policies: {}",
            catalog.engine,
            stale.join(", ")
        ));
    }
    for (rank, place) in places.into_iter().enumerate() {
        catalog.policies[place].insert("common".into(), Value::from(rank + 1));
    }
    Ok(())
}

/// Write a catalog with one policy per line.
fn write(catalog: &Catalog, output: &Path) -> Result<PathBuf, String> {
    let groups = catalog
        .groups
        .iter()
        .map(|(id, title)| serde_json::json!({"id": id, "title": title}))
        .collect();
    let mut head = Map::new();
    head.insert("engine".into(), Value::from(catalog.engine));
    head.insert("source".into(), Value::from(catalog.source));
    head.insert("revision".into(), Value::from(catalog.revision.as_str()));
    head.insert("groups".into(), Value::Array(groups));
    let head = dumps(&Value::Object(head), Layout::Indented);
    let lines: Vec<String> = catalog
        .policies
        .iter()
        .map(|policy| dumps(&Value::Object(policy.clone()), Layout::CompactSorted))
        .collect();
    let body = format!(
        "{},\n \"policies\": [\n{}\n ]\n}}\n",
        &head[..head.len() - 2],
        lines.join(",\n")
    );
    std::fs::create_dir_all(output).map_err(|error| format!("{}: {error}", output.display()))?;
    let path = output.join(format!("{}.json", catalog.engine));
    std::fs::write(&path, body).map_err(|error| format!("{}: {error}", path.display()))?;
    Ok(path)
}

/// Write every language's translations of both catalogs.
fn write_translations(
    fetcher: &fetch::Fetcher,
    chromium: &Catalog,
    firefox: &Catalog,
    firefox_l10n: &str,
    output: &Path,
) -> Result<(), String> {
    let folder = output.join("l10n");
    std::fs::create_dir_all(&folder).map_err(|error| format!("{}: {error}", folder.display()))?;
    let jobs = CHROMIUM_LOCALES
        .iter()
        .map(|&(language, locale)| ("chromium", language, locale))
        .chain(
            FIREFOX_LOCALES
                .iter()
                .map(|&(language, locale)| ("firefox", language, locale)),
        );
    for (engine, language, locale) in jobs {
        let translation = if engine == "chromium" {
            chromium::translation(fetcher, chromium, locale)?
        } else {
            firefox::translation(fetcher, firefox, locale, firefox_l10n)?
        };
        let count = translation.policies.len();
        let mut document = Map::new();
        document.insert("revision".into(), Value::String(translation.revision));
        document.insert("locale".into(), Value::String(translation.locale));
        document.insert("groups".into(), Value::Object(translation.groups));
        document.insert("policies".into(), Value::Object(translation.policies));
        let path = folder.join(format!("{engine}.{language}.json"));
        std::fs::write(&path, dumps(&Value::Object(document), Layout::Compact))
            .map_err(|error| format!("{}: {error}", path.display()))?;
        println!("{}: {count} policies in {locale}", path.display());
    }
    Ok(())
}

fn arguments() -> clap::ArgMatches {
    let revision = |name: &'static str, default: &'static str, help: &'static str| {
        clap::Arg::new(name)
            .long(name)
            .value_name("COMMIT")
            .default_value(default)
            .value_parser(commit)
            .help(help)
    };
    clap::Command::new(env!("CARGO_PKG_NAME"))
        .about("Build the browser policy catalogs from the engines' own policy definitions.")
        .arg(revision(
            "chromium",
            CHROMIUM_REVISION,
            "commit of chromium/src",
        ))
        .arg(revision(
            "firefox",
            FIREFOX_REVISION,
            "commit of mozilla-firefox/firefox",
        ))
        .arg(revision(
            "firefox-l10n",
            FIREFOX_L10N_REVISION,
            "commit of mozilla-l10n/firefox-l10n",
        ))
        .arg(
            clap::Arg::new("translations")
                .long("translations")
                .action(clap::ArgAction::SetTrue)
                .help("write the translations, not the catalogs"),
        )
        .arg(
            clap::Arg::new("output")
                .long("output")
                .value_name("DIR")
                .value_parser(clap::value_parser!(PathBuf))
                .help(format!(
                    "folder written to [default: {OUTPUT} in the repository]"
                )),
        )
        .get_matches()
}

fn run() -> Result<(), String> {
    let arguments = arguments();
    let revision = |name: &str| {
        arguments
            .get_one::<String>(name)
            .cloned()
            .unwrap_or_default()
    };
    let output = arguments
        .get_one::<PathBuf>("output")
        .cloned()
        .unwrap_or_else(|| repository().join(OUTPUT));
    let fetcher = fetch::Fetcher::new()?;
    let mut chromium = chromium::catalog(&fetcher, &revision("chromium"))?;
    let mut firefox = firefox::catalog(&fetcher, &revision("firefox"))?;
    if arguments.get_flag("translations") {
        return write_translations(
            &fetcher,
            &chromium,
            &firefox,
            &revision("firefox-l10n"),
            &output,
        );
    }
    for (catalog, common) in [
        (&mut chromium, CHROMIUM_COMMON),
        (&mut firefox, FIREFOX_COMMON),
    ] {
        mark_common(catalog, common)?;
        let path = write(catalog, &output)?;
        println!(
            "{}: {} policies at {}",
            path.display(),
            catalog.policies.len(),
            catalog.revision
        );
    }
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}
