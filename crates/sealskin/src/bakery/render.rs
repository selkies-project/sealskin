// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A recipe as a Dockerfile, as the Python server's `bakery.render` writes it.
//!
//! A `guided` recipe is an ordered list of steps, each rendered to the lines a linuxserver image
//! is built with: one `RUN` per step that installs with the distribution's package manager and
//! removes what the install left behind ([`FAMILIES`]); the applications, font sets, toolchains,
//! and package sets a step offers by name are the tables of [`super::kits`]. Its `FROM` line is
//! the application's image and nothing else. A `dockerfile` recipe is the administrator's own
//! text, built as written: the application's image reaches it as the build argument
//! [`BASE_ARG`], so stages may come before it, and [`lint`] says what a session would not survive
//! without refusing it. A step whose fields make no instruction is a problem of the rendering,
//! named by its kind in [`STEP_PROBLEMS`], and is left out.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value, json};

use super::kits::{self, named, of};
use crate::vpn::render::shell_quote as quote;

/// The build argument a `dockerfile` recipe takes the application's image by.
pub const BASE_ARG: &str = "BASE_IMAGE";
/// Where a build finds the recipe's files, relative to its context.
pub const CONTEXT_FILES: &str = "files";
/// The files a session's start command is copied from on the first start of a home directory,
/// per display server.
const AUTOSTART_FILES: [&str; 2] = ["/defaults/autostart", "/defaults/autostart_wayland"];

/// What each kind of step problem tells the person editing the recipe, `{subject}` the value of
/// the step it names.
pub const STEP_PROBLEMS: &[(&str, &str)] = &[
    (
        "destination",
        "The destination is an absolute path inside the image, such as /usr/local/bin/.",
    ),
    ("no_files", "Add at least one file."),
    (
        "file_missing",
        "The file '{subject}' is not among the recipe's files.",
    ),
    (
        "unknown_family",
        "The distribution of the base image is not known, so {subject} has no command to render. Choose the distribution family, or write the commands in a Run step.",
    ),
    ("no_packages", "Add at least one package."),
    ("download_address", "The address is an http or https URL."),
    (
        "checksum",
        "The checksum is a SHA-256: 64 hexadecimal characters.",
    ),
    (
        "appimage_folder",
        "An AppImage is unpacked into a folder of its own, such as /opt/application.",
    ),
    ("field_lines", "A field is one line of text."),
    ("entry_lines", "A list entry is one line of text."),
    ("web_address", "{subject} is an http or https URL."),
    ("no_commands", "Write at least one command."),
    ("package_name", "'{subject}' is not a package name."),
    ("no_fonts", "Choose a set of fonts, or upload font files."),
    (
        "fonts_unpackaged",
        "The fonts '{subject}' are not packaged for this distribution.",
    ),
    (
        "fonts_license",
        "These fonts come under a license of their own; accept it in the step to install them.",
    ),
    ("no_variables", "Add at least one variable."),
    ("variable_name", "'{subject}' is not a variable name."),
    ("variable_lines", "The value of {subject} is one line."),
    ("no_proxy", "Give the proxy's address, or a mirror's."),
    (
        "ppa_ubuntu",
        "A personal package archive installs on an Ubuntu image only.",
    ),
    ("no_archives", "Name at least one archive, as owner/name."),
    (
        "archive_name",
        "'{subject}' is not an archive: write it as owner/name.",
    ),
    (
        "no_archive_packages",
        "Add at least one package to install from the archive.",
    ),
    ("no_app", "Choose an application."),
    (
        "app_unoffered",
        "{subject} is not offered on this distribution.",
    ),
    (
        "desktop_entry",
        "A desktop entry has a name and the command it starts.",
    ),
    ("menu_category", "'{subject}' is not a menu category."),
    (
        "docker_version",
        "A Docker version is three numbers, such as 28.5.1; leave it empty for the latest.",
    ),
    ("no_language", "Choose a language."),
    (
        "toolchain_unpackaged",
        "This toolchain is not packaged for the distribution.",
    ),
    (
        "toolchain_packages",
        "This toolchain installs no packages of its own.",
    ),
    ("no_instructions", "Write at least one instruction."),
    (
        "guided_from",
        "A guided recipe has one FROM line, the application's image. Stages are written in developer mode.",
    ),
];

/// A step whose fields do not make an instruction: the kind of problem in [`STEP_PROBLEMS`] and
/// the step's value it is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepError {
    /// The key of the sentence that says what is wrong.
    pub kind: &'static str,
    /// The value of the step the sentence names, or empty.
    pub subject: String,
}

impl StepError {
    fn new(kind: &'static str) -> Self {
        Self {
            kind,
            subject: String::new(),
        }
    }

    fn about(kind: &'static str, subject: &str) -> Self {
        Self {
            kind,
            subject: subject.to_owned(),
        }
    }

    /// The sentence the person editing the recipe is told.
    #[must_use]
    pub fn message(&self) -> String {
        named(STEP_PROBLEMS, self.kind)
            .map(|sentence| sentence.replace("{subject}", &self.subject))
            .unwrap_or_default()
    }
}

type Rendered<T> = Result<T, StepError>;

/// How the images of one distribution family install and clean up.
pub struct Family {
    /// The package manager, for the editor.
    pub manager: &'static str,
    /// Commands run before an install.
    pub refresh: &'static [&'static str],
    /// The install command, the package names following it.
    pub install: &'static [&'static str],
    /// The command that installs a package file by its path.
    pub install_file: &'static [&'static str],
    /// Commands run after an install.
    pub cleanup: &'static [&'static str],
    /// Paths removed after an install.
    pub leftovers: &'static [&'static str],
    /// Where a trusted certificate is put.
    pub cert_dir: &'static str,
    /// The command that takes the certificates of `cert_dir` up.
    pub cert_command: &'static str,
    /// A shell script that prints the installable packages.
    pub index: &'static str,
}

/// The distribution families a step renders for.
pub const FAMILIES: &[(&str, Family)] = &[
    (
        "alpine",
        Family {
            manager: "apk",
            refresh: &[],
            install: &["apk add --no-cache"],
            install_file: &["apk add --no-cache --allow-untrusted"],
            cleanup: &[],
            leftovers: &["/tmp/*"],
            cert_dir: "/usr/local/share/ca-certificates",
            cert_command: "update-ca-certificates",
            index: "apk update >/dev/null 2>&1; apk search -v",
        },
    ),
    (
        "arch",
        Family {
            manager: "pacman",
            refresh: &[],
            install: &["pacman -Sy --noconfirm --needed"],
            install_file: &["pacman -U --noconfirm"],
            cleanup: &[],
            leftovers: &[
                "/tmp/*",
                "/var/cache/pacman/pkg/*",
                "/var/lib/pacman/sync/*",
            ],
            cert_dir: "/etc/ca-certificates/trust-source/anchors",
            cert_command: "update-ca-trust",
            index: "pacman -Sy >/dev/null 2>&1; pacman -Ss",
        },
    ),
    (
        "debian",
        Family {
            manager: "apt",
            refresh: &["apt-get update"],
            install: &[
                "DEBIAN_FRONTEND=noninteractive",
                "apt-get install -y --no-install-recommends",
            ],
            install_file: &[
                "DEBIAN_FRONTEND=noninteractive",
                "apt-get install -y --no-install-recommends",
            ],
            cleanup: &["apt-get autoclean"],
            leftovers: &["/var/lib/apt/lists/*", "/var/tmp/*", "/tmp/*"],
            cert_dir: "/usr/local/share/ca-certificates",
            cert_command: "update-ca-certificates",
            index: "apt-get update >/dev/null 2>&1; apt-cache search .",
        },
    ),
    (
        "fedora",
        Family {
            manager: "dnf",
            refresh: &[],
            install: &["dnf install -y --setopt=install_weak_deps=False --best"],
            install_file: &["dnf install -y --setopt=install_weak_deps=False"],
            cleanup: &["dnf autoremove -y", "dnf clean all"],
            leftovers: &["/tmp/*"],
            cert_dir: "/etc/pki/ca-trust/source/anchors",
            cert_command: "update-ca-trust",
            index: "dnf -q repoquery --qf '%{name} - %{summary}\\n' 2>/dev/null",
        },
    ),
];

/// The `ID` and `ID_LIKE` words of `os-release` that name each family.
const FAMILY_WORDS: &[(&str, &[&str])] = &[
    ("alpine", &["alpine"]),
    (
        "arch",
        &["arch", "archlinux", "manjaro", "endeavouros", "cachyos"],
    ),
    ("debian", &["debian", "ubuntu"]),
    (
        "fedora",
        &["fedora", "rhel", "centos", "rocky", "almalinux"],
    ),
];

/// The family an `os-release` names, empty for one no step knows how to install on.
#[must_use]
pub fn family_of(release: &Map<String, Value>) -> String {
    let field = |name: &str| {
        release
            .get(name)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_lowercase()
    };
    let id_like = field("ID_LIKE");
    let words = std::iter::once(field("ID"))
        .chain(id_like.split_whitespace().map(str::to_owned))
        .collect::<Vec<_>>();
    for word in &words {
        for (family, names) in FAMILY_WORDS {
            if names.contains(&word.as_str()) {
                return (*family).to_owned();
            }
        }
    }
    String::new()
}

/// Python's `shlex.split` of a POSIX shell word list; none for an unbalanced quote or a trailing
/// escape.
fn shell_split(text: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut started = false;
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '\'' => {
                started = true;
                loop {
                    match chars.next()? {
                        '\'' => break,
                        other => word.push(other),
                    }
                }
            }
            '"' => {
                started = true;
                loop {
                    match chars.next()? {
                        '"' => break,
                        '\\' => {
                            let next = chars.next()?;
                            if !matches!(next, '\\' | '"') {
                                word.push('\\');
                            }
                            word.push(next);
                        }
                        other => word.push(other),
                    }
                }
            }
            '\\' => {
                started = true;
                word.push(chars.next()?);
            }
            ch if ch.is_whitespace() => {
                if started {
                    words.push(std::mem::take(&mut word));
                    started = false;
                }
            }
            other => {
                started = true;
                word.push(other);
            }
        }
    }
    if started {
        words.push(word);
    }
    Some(words)
}

/// The fields of an `os-release` file.
#[must_use]
pub fn parse_os_release(text: &str) -> Map<String, Value> {
    let mut fields = Map::new();
    for line in python_lines(text) {
        let Some((name, value)) = line.trim().split_once('=') else {
            continue;
        };
        if name.starts_with('#') {
            continue;
        }
        let first = shell_split(value).map_or_else(
            || value.trim_matches(|ch| ch == '"' || ch == '\'').to_owned(),
            |parts| parts.into_iter().next().unwrap_or_default(),
        );
        fields.insert(name.to_owned(), json!(first));
    }
    fields
}

/// Python's `str.splitlines`, on the line boundaries a Dockerfile or `os-release` holds.
fn python_lines(text: &str) -> Vec<&str> {
    text.split_terminator('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect()
}

fn pattern(text: &'static str) -> Regex {
    #[expect(clippy::expect_used, reason = "a literal pattern")]
    Regex::new(text).expect("a pattern")
}

static PACKAGE: LazyLock<Regex> = LazyLock::new(|| pattern(r"^[A-Za-z0-9@][A-Za-z0-9+._:@=~-]*$"));
static ENV_NAME: LazyLock<Regex> = LazyLock::new(|| pattern(r"^[A-Za-z_][A-Za-z0-9_]*$"));
static SHA256: LazyLock<Regex> = LazyLock::new(|| pattern(r"^[0-9a-f]{64}$"));
static PLAIN_PATH: LazyLock<Regex> = LazyLock::new(|| pattern(r"^[A-Za-z0-9._/+@%:,=-]+$"));
static PPA: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"^[a-z0-9][a-z0-9.+-]*/[a-z0-9][a-z0-9.+-]*$"));
static BANNER: LazyLock<Regex> = LazyLock::new(|| pattern(r"[^A-Za-z0-9 ._:/@+,()-]"));
static SLUG: LazyLock<Regex> = LazyLock::new(|| pattern(r"[^a-z0-9]+"));
static VERSION: LazyLock<Regex> = LazyLock::new(|| pattern(r"^\d+\.\d+\.\d+$"));
static HEREDOC: LazyLock<Regex> = LazyLock::new(|| pattern(r#"<<-?\s*['"]?[A-Za-z_]"#));
static NO_PROXY: LazyLock<Regex> = LazyLock::new(|| pattern(r"[\s,]+"));

/// Line endings after which a shell command goes on, so no `&&` joins the next line to it.
const OPEN_ENDINGS: [&str; 9] = ["&&", "||", "|", ";", "then", "do", "else", "{", "("];
const CLOSERS: [&str; 7] = ["fi", "done", "esac", "}", "else", "elif", ")"];

/// A step's field as text, empty where it is none.
fn text<'a>(step: &'a Map<String, Value>, name: &str) -> &'a str {
    step.get(name).and_then(Value::as_str).unwrap_or_default()
}

fn flag_of(step: &Map<String, Value>, name: &str) -> bool {
    step.get(name).and_then(Value::as_bool).unwrap_or(false)
}

fn texts(step: &Map<String, Value>, name: &str) -> Vec<String> {
    step.get(name)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| item.as_str().map(str::to_owned))
        .collect()
}

/// The `echo` line a step announces itself with in the build log.
fn banner(text: &str) -> String {
    let kept = BANNER.replace_all(text, "");
    let kept = kept.trim();
    format!(
        "echo \"**** {} ****\"",
        if kept.is_empty() { "step" } else { kept }
    )
}

/// A `RUN` instruction of commands joined by `&&`, one per line; a command may hold several
/// lines, each already ending as it has to.
fn run(commands: &[String]) -> Vec<String> {
    let mut lines = vec!["RUN \\".to_owned()];
    for (index, command) in commands.iter().enumerate() {
        let last = index + 1 == commands.len();
        lines.push(format!("  {command}{}", if last { "" } else { " && \\" }));
    }
    lines
}

/// A command with its arguments one per line, as the linuxserver images write them.
fn listed(head: &str, items: &[String]) -> String {
    std::iter::once(head.to_owned())
        .chain(items.iter().cloned())
        .collect::<Vec<_>>()
        .join(" \\\n    ")
}

fn remove(paths: &[String]) -> String {
    listed("rm -rf", paths)
}

fn owned(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}

/// A `COPY` or `ADD` line, in JSON form where a path holds more than plain characters.
fn copy(instruction: &str, sources: &[String], dest: &str) -> String {
    let mut parts = sources.to_vec();
    parts.push(dest.to_owned());
    if parts.iter().all(|part| PLAIN_PATH.is_match(part)) {
        format!("{instruction} {}", parts.join(" "))
    } else {
        format!(
            "{instruction} {}",
            crate::audit::python_dumps(&json!(parts), false)
        )
    }
}

/// A step's destination, an absolute path inside the image.
fn dest(step: &Map<String, Value>, folder: bool) -> Rendered<String> {
    let mut dest = text(step, "dest").trim().to_owned();
    if !dest.starts_with('/') || dest.contains('\n') || dest.contains('\0') {
        return Err(StepError::new("destination"));
    }
    if folder && !dest.ends_with('/') {
        dest.push('/');
    }
    Ok(dest)
}

/// A step's files as paths in the build context.
fn context_files(step: &Map<String, Value>, recipe: &Map<String, Value>) -> Rendered<Vec<String>> {
    let known: Vec<&str> = recipe
        .get("files")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| item["name"].as_str())
        .collect();
    let files = texts(step, "files");
    if files.is_empty() {
        return Err(StepError::new("no_files"));
    }
    if let Some(missing) = files.iter().find(|name| !known.contains(&name.as_str())) {
        return Err(StepError::about("file_missing", missing));
    }
    Ok(files
        .iter()
        .map(|name| format!("{CONTEXT_FILES}/{name}"))
        .collect())
}

/// The family a step renders for.
fn family_named(family: &str, what: &str) -> Rendered<&'static Family> {
    FAMILIES
        .iter()
        .find(|(name, _)| *name == family)
        .map(|(_, found)| found)
        .ok_or_else(|| StepError::about("unknown_family", what))
}

/// An install command with its packages one per line.
fn install(command: &[&str], items: &[String]) -> String {
    let (last, first) = command.split_last().unwrap_or((&"", &[]));
    let mut parts = owned(first);
    parts.push(listed(last, items));
    parts.join(" \\\n  ")
}

fn cleanup(family: &Family, extra: &[&str]) -> Vec<String> {
    let mut commands = vec![banner("cleanup")];
    commands.extend(owned(family.cleanup));
    let mut paths = owned(extra);
    paths.extend(owned(family.leftovers));
    commands.push(remove(&paths));
    commands
}

/// The note of a step as the comment it leads its lines with, where it has one.
fn noted(step: &Map<String, Value>) -> Vec<String> {
    match text(step, "note") {
        "" => Vec::new(),
        note => vec![format!("# {note}")],
    }
}

fn banner_or(step: &Map<String, Value>, otherwise: &str) -> String {
    match text(step, "note") {
        "" => banner(otherwise),
        note => banner(note),
    }
}

/// A step's package names, sorted, each one a package manager takes.
fn packages_of(step: &Map<String, Value>) -> Rendered<Vec<String>> {
    let mut packages: Vec<String> = texts(step, "packages")
        .iter()
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty())
        .collect();
    packages.sort();
    packages.dedup();
    if let Some(refused) = packages.iter().find(|name| !PACKAGE.is_match(name)) {
        return Err(StepError::about("package_name", refused));
    }
    Ok(packages)
}

/// What a step renders from: the step, the family it renders for, the recipe, and the image's
/// `os-release` `ID`.
struct Context<'a> {
    step: &'a Map<String, Value>,
    family: &'a str,
    recipe: &'a Map<String, Value>,
    distro: &'a str,
}

impl Context<'_> {
    fn options(&self) -> Option<&Map<String, Value>> {
        self.step.get("options").and_then(Value::as_object)
    }

    /// A text option, trimmed: one line of `limit` characters at most.
    fn option(&self, name: &str, limit: usize) -> Rendered<String> {
        let value = self
            .options()
            .and_then(|options| options.get(name))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        if value.chars().count() > limit || value.contains(['\n', '\r', '\0']) {
            return Err(StepError::new("field_lines"));
        }
        Ok(value.to_owned())
    }

    fn flag(&self, name: &str, default: bool) -> bool {
        self.options()
            .and_then(|options| options.get(name))
            .and_then(Value::as_bool)
            .unwrap_or(default)
    }

    /// A list option, its entries trimmed, the empty and the repeated ones dropped.
    fn items(&self, name: &str) -> Rendered<Vec<String>> {
        let mut found: Vec<String> = Vec::new();
        let listed = self
            .options()
            .and_then(|options| options.get(name))
            .and_then(Value::as_array);
        for item in listed.into_iter().flatten().filter_map(Value::as_str) {
            let item = item.trim();
            if item.contains(['\n', '\r', '\0']) {
                return Err(StepError::new("entry_lines"));
            }
            if !item.is_empty() && !found.iter().any(|seen| seen == item) {
                found.push(item.to_owned());
            }
        }
        Ok(found)
    }
}

/// Python's `urlsplit` of what these steps check: the scheme (lowercased), the network location,
/// and the path.
fn split_url(url: &str) -> (String, &str, &str) {
    let scheme_end = url.find(':').filter(|end| {
        let scheme = &url[..*end];
        scheme
            .chars()
            .next()
            .is_some_and(|first| first.is_ascii_alphabetic())
            && scheme
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || "+-.".contains(ch))
    });
    let (scheme, rest) = scheme_end.map_or(("".to_owned(), url), |end| {
        (url[..end].to_ascii_lowercase(), &url[end + 1..])
    });
    let (netloc, rest) = match rest.strip_prefix("//") {
        Some(rest) => {
            let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
            (&rest[..end], &rest[end..])
        }
        None => ("", rest),
    };
    let path_end = rest.find(['?', '#']).unwrap_or(rest.len());
    (scheme, netloc, &rest[..path_end])
}

/// An `http` or `https` address as given.
fn web_address(value: &str, what: &str) -> Rendered<String> {
    let (scheme, netloc, _) = split_url(value);
    if !matches!(scheme.as_str(), "http" | "https")
        || netloc.is_empty()
        || value.chars().any(char::is_whitespace)
    {
        return Err(StepError::about("web_address", what));
    }
    Ok(value.to_owned())
}

fn slug(text: &str, fallback: &str) -> String {
    let lowered = text.to_lowercase();
    let slug = SLUG.replace_all(&lowered, "-");
    let slug: String = slug.trim_matches('-').chars().take(48).collect();
    if slug.is_empty() {
        fallback.to_owned()
    } else {
        slug
    }
}

/// The command that writes lines of text to a file of the image.
fn write(lines: &[String], path: &str) -> String {
    let quoted: Vec<String> = lines.iter().map(|line| quote(line)).collect();
    format!(
        "{} \\\n    > {}",
        listed("printf '%s\\n'", &quoted),
        quote(path)
    )
}

/// A step's script as the lines of a file.
fn script_lines(step: &Map<String, Value>) -> Rendered<Vec<String>> {
    let script = text(step, "script").replace("\r\n", "\n");
    let lines: Vec<String> = script
        .trim_matches('\n')
        .split('\n')
        .map(|line| line.trim_end().to_owned())
        .collect();
    if lines.iter().all(|line| line.trim().is_empty()) {
        return Err(StepError::new("no_commands"));
    }
    Ok(lines)
}

/// One `ENV` instruction of variables, their values quoted.
fn env_lines(pairs: &[(String, String)]) -> String {
    let quoted: Vec<String> = pairs
        .iter()
        .map(|(name, value)| {
            let value = value
                .replace('\\', "\\\\")
                .replace('"', "\\\"")
                .replace('$', "\\$");
            format!("{name}=\"{value}\"")
        })
        .collect();
    let mut parts = vec![format!("ENV {}", quoted.first().map_or("", String::as_str))];
    parts.extend(quoted.iter().skip(1).cloned());
    parts.join(" \\\n    ")
}

/// Python's `xml.sax.saxutils.escape`.
fn xml_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Python's `xml.sax.saxutils.quoteattr`.
fn quoteattr(text: &str) -> String {
    let escaped = xml_escape(text)
        .replace('\n', "&#10;")
        .replace('\r', "&#13;")
        .replace('\t', "&#9;");
    if escaped.contains('"') {
        if escaped.contains('\'') {
            format!("\"{}\"", escaped.replace('"', "&quot;"))
        } else {
            format!("'{escaped}'")
        }
    } else {
        format!("\"{escaped}\"")
    }
}

/// The command that lists a program in the right-click menu the image's sessions start with.
fn menu_item(label: &str, command: &str, icon: &str) -> String {
    let mut attributes = format!("label={}", quoteattr(label));
    if !icon.is_empty() {
        attributes.push_str(&format!(" icon={}", quoteattr(icon)));
    }
    let item = format!(
        "<item {attributes}><action name=\"Execute\"><command>{}</command></action></item>",
        xml_escape(command)
    );
    let script = format!("/<\\/menu>/i {}", item.replace('\\', "\\\\"));
    format!(
        "for menu in /defaults/menu.xml /defaults/menu_wayland.xml; do if [ -f \"$menu\" ]; then sed -i {} \"$menu\"; fi; done",
        quote(&script)
    )
}

fn render_packages(context: &Context<'_>) -> Rendered<Vec<String>> {
    let packages = packages_of(context.step)?;
    if packages.is_empty() {
        return Err(StepError::new("no_packages"));
    }
    let found = family_named(context.family, "a package install")?;
    let mut commands = vec![banner_or(context.step, "install packages")];
    commands.extend(owned(found.refresh));
    commands.push(install(found.install, &packages));
    commands.extend(cleanup(found, &[]));
    Ok(run(&commands))
}

fn render_files(context: &Context<'_>) -> Rendered<Vec<String>> {
    let step = context.step;
    let sources = context_files(step, context.recipe)?;
    let extract = flag_of(step, "extract");
    let several = sources.len() > 1 || extract;
    let dest = dest(step, several)?;
    let mut lines = noted(step);
    if extract {
        lines.extend(
            sources
                .iter()
                .map(|source| copy("ADD", std::slice::from_ref(source), &dest)),
        );
        return Ok(lines);
    }
    lines.push(copy("COPY", &sources, &dest));
    if flag_of(step, "executable") {
        let placed: Vec<String> = if dest.ends_with('/') {
            texts(step, "files")
                .iter()
                .map(|name| quote(&format!("{dest}{name}")))
                .collect()
        } else {
            vec![quote(&dest)]
        };
        lines.extend(run(&[listed("chmod +x", &placed)]));
    }
    Ok(lines)
}

fn dirname(path: &str) -> &str {
    match path.rfind('/') {
        Some(0) => "/",
        Some(index) => path[..index].trim_end_matches('/'),
        None => "",
    }
}

fn render_download(context: &Context<'_>) -> Rendered<Vec<String>> {
    let step = context.step;
    let url = text(step, "url").trim();
    let (scheme, netloc, path) = split_url(url);
    if !matches!(scheme.as_str(), "http" | "https")
        || netloc.is_empty()
        || url.chars().any(char::is_whitespace)
    {
        return Err(StepError::new("download_address"));
    }
    let checksum = text(step, "sha256").trim().to_lowercase();
    if !checksum.is_empty() && !SHA256.is_match(&checksum) {
        return Err(StepError::new("checksum"));
    }
    let mut name = crate::fsutil::basename(path).to_owned();
    if name.is_empty() || !PLAIN_PATH.is_match(&name) {
        "download".clone_into(&mut name);
    }
    let action = text(step, "action");
    let (target, folder) = match action {
        "save" => {
            let mut target = dest(step, false)?;
            if target.ends_with('/') {
                target.push_str(&name);
            }
            let folder = match dirname(&target) {
                "" => "/".to_owned(),
                folder => folder.to_owned(),
            };
            (target, folder)
        }
        "appimage" => {
            let folder = dest(step, false)?.trim_end_matches('/').to_owned();
            if folder.is_empty() || folder == "/config" || folder.matches('/').count() < 2 {
                return Err(StepError::new("appimage_folder"));
            }
            ("/tmp/app.AppImage".to_owned(), folder)
        }
        _ => {
            let folder = if action == "extract" {
                dest(step, true)?
            } else {
                String::new()
            };
            (format!("/tmp/{name}"), folder)
        }
    };
    let quoted = quote(&target);
    let mut commands = vec![banner_or(step, &format!("download {name}"))];
    if !folder.is_empty() && action != "appimage" {
        commands.push(format!("mkdir -p {}", quote(&folder)));
    }
    commands.push(listed("curl -fsSL -o", &[quoted.clone(), quote(url)]));
    if !checksum.is_empty() {
        commands.push(format!("echo \"{checksum}  {target}\" | sha256sum -c -"));
    }
    match action {
        "extract" => {
            commands.push(listed(
                "tar xf",
                &[quoted, format!("-C {}", quote(&folder))],
            ));
            commands.push(remove(&["/tmp/*".to_owned()]));
        }
        "appimage" => {
            let place = quote(&folder);
            commands.extend([
                format!("chmod +x {quoted}"),
                "cd /tmp".to_owned(),
                format!("{quoted} --appimage-extract >/dev/null"),
                format!("mkdir -p {}", quote(dirname(&folder))),
                format!("rm -rf {place}"),
                format!("mv squashfs-root {place}"),
                format!("chmod -R a+rX {place}"),
                remove(&["/tmp/*".to_owned()]),
            ]);
        }
        "install" => {
            let found = family_named(context.family, "a package file install")?;
            commands.extend(owned(found.refresh));
            commands.push(install(found.install_file, &[quoted]));
            commands.extend(cleanup(found, &[]));
        }
        _ if flag_of(step, "executable") => commands.push(format!("chmod +x {quoted}")),
        _ => {}
    }
    Ok(run(&commands))
}

fn render_certificates(context: &Context<'_>) -> Rendered<Vec<String>> {
    let step = context.step;
    let sources = context_files(step, context.recipe)?;
    let found = family_named(context.family, "trusting a certificate")?;
    let mut lines = noted(step);
    for (source, name) in sources.iter().zip(texts(step, "files")) {
        let stem = crate::fsutil::splitext(&name).0;
        lines.push(copy(
            "COPY",
            std::slice::from_ref(source),
            &format!("{}/{stem}.crt", found.cert_dir),
        ));
    }
    lines.extend(run(&[
        banner("trust certificates"),
        found.cert_command.to_owned(),
    ]));
    Ok(lines)
}

fn render_fonts(context: &Context<'_>) -> Rendered<Vec<String>> {
    let step = context.step;
    let chosen = context.items("packs")?;
    let files = texts(step, "files");
    if chosen.is_empty() && files.is_empty() {
        return Err(StepError::new("no_fonts"));
    }
    let mut lines = noted(step);
    if !files.is_empty() {
        lines.push(copy(
            "COPY",
            &context_files(step, context.recipe)?,
            "/usr/share/fonts/sealskin/",
        ));
    }
    let mut commands = vec![banner_or(step, "install fonts")];
    if !chosen.is_empty() {
        let found = family_named(context.family, "a font install")?;
        let mut packages: Vec<String> = Vec::new();
        let mut before: Vec<String> = Vec::new();
        let mut after: Vec<String> = Vec::new();
        let mut reinstall = false;
        for name in &chosen {
            let pack = named(kits::FONT_PACKS, name)
                .filter(|pack| of(pack.packages, context.family).is_some())
                .ok_or_else(|| StepError::about("fonts_unpackaged", name))?;
            if pack.eula && !context.flag("eula", false) {
                return Err(StepError::new("fonts_license"));
            }
            packages.extend(owned(of(pack.packages, context.family).unwrap_or_default()));
            before.extend(owned(of(pack.before, context.family).unwrap_or_default()));
            after.extend(owned(of(pack.after, context.family).unwrap_or_default()));
            reinstall = reinstall || pack.reinstall;
        }
        let mut command = owned(found.install);
        if reinstall
            && context.family == "debian"
            && let Some(last) = command.last_mut()
        {
            last.push_str(" --reinstall");
        }
        packages.sort();
        packages.dedup();
        commands.extend(before);
        commands.extend(owned(found.refresh));
        let command: Vec<&str> = command.iter().map(String::as_str).collect();
        commands.push(install(&command, &packages));
        commands.extend(after);
    }
    commands.push("if command -v fc-cache >/dev/null; then fc-cache -f; fi".to_owned());
    if !chosen.is_empty() {
        let found = family_named(context.family, "a font install")?;
        commands.extend(cleanup(found, &[]));
    }
    lines.extend(run(&commands));
    Ok(lines)
}

fn render_env(context: &Context<'_>) -> Rendered<Vec<String>> {
    let step = context.step;
    let pairs: Vec<(String, String)> = step
        .get("env")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|item| (text_of(item, "name"), text_of(item, "value")))
        .collect();
    if pairs.is_empty() {
        return Err(StepError::new("no_variables"));
    }
    for (name, value) in &pairs {
        if !ENV_NAME.is_match(name) {
            return Err(StepError::about("variable_name", name));
        }
        if value.contains('\n') {
            return Err(StepError::about("variable_lines", name));
        }
    }
    let mut lines = noted(step);
    lines.push(env_lines(&pairs));
    Ok(lines)
}

fn text_of(item: &Value, name: &str) -> String {
    item[name].as_str().unwrap_or_default().to_owned()
}

fn render_proxy(context: &Context<'_>) -> Rendered<Vec<String>> {
    let proxy = context.option("proxy", 512)?;
    let mut pairs: Vec<(String, String)> = Vec::new();
    if !proxy.is_empty() {
        web_address(&proxy, "The proxy")?;
        // Selkies and the session's own services answer on the loopback, which no proxy reaches.
        let no_proxy = context.option("no_proxy", 512)?;
        let mut skipped: Vec<&str> = vec!["localhost", "127.0.0.1"];
        for host in NO_PROXY.split(&no_proxy) {
            if !skipped.contains(&host) {
                skipped.push(host);
            }
        }
        let skipped = skipped.join(",").trim_matches(',').to_owned();
        for name in ["http_proxy", "https_proxy"] {
            pairs.push((name.to_owned(), proxy.clone()));
            pairs.push((name.to_uppercase(), proxy.clone()));
        }
        pairs.push(("no_proxy".into(), skipped.clone()));
        pairs.push(("NO_PROXY".into(), skipped));
    }
    for (option, name, what) in [
        ("pip", "PIP_INDEX_URL", "The Python index"),
        ("npm", "NPM_CONFIG_REGISTRY", "The npm registry"),
    ] {
        let value = context.option(option, 512)?;
        if !value.is_empty() {
            pairs.push((name.to_owned(), web_address(&value, what)?));
        }
    }
    if pairs.is_empty() {
        return Err(StepError::new("no_proxy"));
    }
    let mut lines = noted(context.step);
    lines.push(env_lines(&pairs));
    Ok(lines)
}

/// The commands that add a vendor's APT repository under a name.
fn repository(repository: &kits::Repository, name: &str) -> Vec<String> {
    let mut commands = vec![
        format!("mkdir -p {}", dirname(repository.key_file)),
        listed(
            "curl -fsSL -o",
            &[repository.key_file.to_owned(), quote(repository.key_url)],
        ),
        format!(
            "echo {} > /etc/apt/sources.list.d/{name}.list",
            quote(&repository.source.replace("{key}", repository.key_file))
        ),
    ];
    if !repository.pin.is_empty() {
        commands.push(write(
            &[
                "Package: *".to_owned(),
                format!("Pin: origin {}", repository.pin),
                "Pin-Priority: 1000".to_owned(),
            ],
            &format!("/etc/apt/preferences.d/{name}"),
        ));
    }
    commands
}

/// The commands that add personal package archives to an Ubuntu image.
fn archives(found: &Family, archives: &[String]) -> Vec<String> {
    let mut commands = owned(found.refresh);
    commands.push(install(
        found.install,
        &["software-properties-common".to_owned()],
    ));
    commands.extend(
        archives
            .iter()
            .map(|archive| format!("add-apt-repository -y ppa:{archive}")),
    );
    commands
}

fn debian() -> &'static Family {
    &FAMILIES[2].1
}

fn render_ppa(context: &Context<'_>) -> Rendered<Vec<String>> {
    if !kits::PPA_DISTROS.contains(&context.distro) {
        return Err(StepError::new("ppa_ubuntu"));
    }
    let named_archives: Vec<String> = context
        .items("ppas")?
        .into_iter()
        .map(|item| item.strip_prefix("ppa:").unwrap_or(&item).to_owned())
        .collect();
    if named_archives.is_empty() {
        return Err(StepError::new("no_archives"));
    }
    if let Some(refused) = named_archives.iter().find(|archive| !PPA.is_match(archive)) {
        return Err(StepError::about("archive_name", refused));
    }
    let packages = packages_of(context.step)?;
    if packages.is_empty() {
        return Err(StepError::new("no_archive_packages"));
    }
    let found = debian();
    let mut commands = vec![banner_or(context.step, "install from a package archive")];
    commands.extend(archives(found, &named_archives));
    commands.extend(owned(found.refresh));
    commands.push(install(found.install, &packages));
    commands.extend(cleanup(found, &[]));
    Ok(run(&commands))
}

fn render_app(context: &Context<'_>) -> Rendered<Vec<String>> {
    let family = context.family;
    let app =
        named(kits::APPS, &context.option("app", 512)?).ok_or_else(|| StepError::new("no_app"))?;
    let found = family_named(family, "an application install")?;
    if !app.offered(family, context.distro) {
        return Err(StepError::about("app_unoffered", app.name));
    }
    let mut commands = vec![banner_or(context.step, &format!("install {}", app.name))];
    if family == "debian"
        && let Some(vendor) = of(app.repository, context.distro)
    {
        commands.extend(repository(&vendor, &slug(app.name, "vendor")));
    } else if family == "debian"
        && let Some(archive) = of(app.ppa, context.distro)
    {
        commands.extend(archives(found, &[archive.to_owned()]));
    }
    // The entries the install adds are found by what was there before it, whatever the vendor
    // names them.
    commands.push("ls /usr/share/applications > /tmp/entries 2>/dev/null || true".to_owned());
    commands.extend(owned(found.refresh));
    commands.push(install(
        found.install,
        &owned(of(app.packages, family).unwrap_or_default()),
    ));
    let mut command = of(app.commands, family).unwrap_or(app.command).to_owned();
    let default = app.browser && context.flag("default", true);
    if app.sandbox || default {
        commands.push(format!(
            "ENTRIES=$(cd /usr/share/applications && for entry in *.desktop; do grep -qxF \"${{entry}}\" /tmp/entries || grep -lE '^Exec=[^ ]*{command}' \"${{entry}}\"; done || true)"
        ));
    }
    if app.sandbox {
        // A browser engine's own sandbox needs what a container's seccomp profile withholds.
        commands.push(
            "for entry in ${ENTRIES}; do sed -i -E 's|^(Exec=[^ ]+)|\\1 --no-sandbox|' \"/usr/share/applications/${entry}\"; done".to_owned(),
        );
        command.push_str(" --no-sandbox");
    }
    if default {
        commands.push("mkdir -p /etc/xdg".to_owned());
        commands.push(
            "if [ -n \"${ENTRIES}\" ]; then printf '[Default Applications]\\nx-scheme-handler/http=%s\\nx-scheme-handler/https=%s\\ntext/html=%s\\n' $(for kind in 1 2 3; do echo ${ENTRIES} | cut -d' ' -f1; done) > /etc/xdg/mimeapps.list; fi".to_owned(),
        );
    }
    if context.flag("menu", true) {
        commands.push(menu_item(app.name, &command, ""));
    }
    commands.extend(cleanup(found, &[]));
    Ok(run(&commands))
}

fn render_desktop(context: &Context<'_>) -> Rendered<Vec<String>> {
    let step = context.step;
    let name = context.option("name", 80)?;
    let mut command = context.option("command", 512)?;
    if name.is_empty() || command.is_empty() {
        return Err(StepError::new("desktop_entry"));
    }
    let category = match context.option("category", 512)?.as_str() {
        "" => kits::DESKTOP_CATEGORIES[0].to_owned(),
        category => category.to_owned(),
    };
    if !kits::DESKTOP_CATEGORIES.contains(&category.as_str()) {
        return Err(StepError::about("menu_category", &category));
    }
    let slug = slug(&name, text(step, "id"));
    let mut lines = noted(step);
    let mut icon = context.option("icon", 512)?;
    let files = texts(step, "files");
    if let Some(first) = files.first() {
        let source = context_files(step, context.recipe)?
            .into_iter()
            .next()
            .unwrap_or_default();
        icon = format!(
            "/usr/share/pixmaps/sealskin-{slug}{}",
            crate::fsutil::splitext(first).1.to_lowercase()
        );
        lines.push(copy("COPY", &[source], &icon));
    }
    if context.flag("sandbox", false) {
        command.push_str(" --no-sandbox");
    }
    let mut entry = vec![
        "[Desktop Entry]".to_owned(),
        "Type=Application".to_owned(),
        format!("Name={name}"),
        format!("Exec={command}"),
    ];
    if !icon.is_empty() {
        entry.push(format!("Icon={icon}"));
    }
    entry.push(format!("Categories={category};"));
    entry.push(format!(
        "Terminal={}",
        if context.flag("terminal", false) {
            "true"
        } else {
            "false"
        }
    ));
    let mut commands = vec![
        banner_or(step, &format!("desktop entry for {name}")),
        "mkdir -p /usr/share/applications".to_owned(),
        write(
            &entry,
            &format!("/usr/share/applications/sealskin-{slug}.desktop"),
        ),
    ];
    if context.flag("menu", true) {
        let icon = if icon.starts_with('/') {
            icon.as_str()
        } else {
            ""
        };
        commands.push(menu_item(&name, &command, icon));
    }
    lines.extend(run(&commands));
    Ok(lines)
}

fn render_docker(context: &Context<'_>) -> Rendered<Vec<String>> {
    let version = context.option("version", 512)?;
    if !version.is_empty() && !VERSION.is_match(&version) {
        return Err(StepError::new("docker_version"));
    }
    let latest = "$(curl -fsSL \"https://download.docker.com/linux/static/stable/${ARCH}/\" | grep -oE 'docker-[0-9]+\\.[0-9]+\\.[0-9]+\\.tgz' | sort -uV | tail -n1 | sed 's/^docker-//; s/\\.tgz$//')";
    let plugins = "/usr/local/lib/docker/cli-plugins";
    let mut commands = vec![
        banner_or(context.step, "install docker"),
        "ARCH=$(uname -m)".to_owned(),
        format!(
            "DOCKER_RELEASE={}",
            if version.is_empty() {
                latest
            } else {
                &version
            }
        ),
        "echo \"docker ${DOCKER_RELEASE}\"".to_owned(),
        "curl -fsSL --retry 5 \"https://download.docker.com/linux/static/stable/${ARCH}/docker-${DOCKER_RELEASE}.tgz\" \\\n    | tar -xzf - -C /usr/local/bin --strip-components=1".to_owned(),
    ];
    let buildx = context.flag("buildx", true);
    let compose = context.flag("compose", true);
    if buildx || compose {
        commands.push(format!("mkdir -p {plugins}"));
    }
    if buildx {
        commands.extend([
            "case \"${ARCH}\" in aarch64) GOARCH=arm64 ;; *) GOARCH=amd64 ;; esac".to_owned(),
            "BUILDX_RELEASE=$(curl -fsSLI -o /dev/null -w '%{url_effective}' https://github.com/docker/buildx/releases/latest | sed 's|.*/||')".to_owned(),
            listed(
                "curl -fsSL --retry 5 -o",
                &[
                    format!("{plugins}/docker-buildx"),
                    "\"https://github.com/docker/buildx/releases/download/${BUILDX_RELEASE}/buildx-${BUILDX_RELEASE}.linux-${GOARCH}\"".to_owned(),
                ],
            ),
        ]);
    }
    if compose {
        commands.push(listed(
            "curl -fsSL --retry 5 -o",
            &[
                format!("{plugins}/docker-compose"),
                "\"https://github.com/docker/compose/releases/latest/download/docker-compose-linux-${ARCH}\"".to_owned(),
            ],
        ));
    }
    if buildx || compose {
        commands.push(format!("chmod 755 {plugins}/*"));
    }
    commands.push("(getent group docker >/dev/null || groupadd docker)".to_owned());
    commands.push("usermod -aG docker abc".to_owned());
    Ok(run(&commands))
}

fn render_devkit(context: &Context<'_>) -> Rendered<Vec<String>> {
    let step = context.step;
    let family = context.family;
    let name = context.option("kit", 512)?;
    let kit = named(kits::DEV_KITS, &name).ok_or_else(|| StepError::new("no_language"))?;
    let found = family_named(family, "a toolchain install")?;
    let Some(packages) = of(kit.packages, family) else {
        return Err(StepError::new("toolchain_unpackaged"));
    };
    let mut wanted: Vec<String> = texts(step, "packages")
        .iter()
        .map(|item| item.trim().to_owned())
        .filter(|item| !item.is_empty())
        .collect();
    if !wanted.is_empty() && kit.install.is_empty() {
        return Err(StepError::new("toolchain_packages"));
    }
    let kit_pattern = Regex::new(kit.pattern).map_err(|_| StepError::new("no_language"))?;
    if let Some(refused) = wanted.iter().find(|item| !kit_pattern.is_match(item)) {
        return Err(StepError::about("package_name", refused));
    }
    if name == "go" {
        for item in &mut wanted {
            if !item.contains('@') {
                item.push_str("@latest");
            }
        }
    }
    let mut commands = vec![banner_or(step, &format!("install {name}"))];
    commands.extend(owned(found.refresh));
    commands.push(install(found.install, &owned(packages)));
    if let Some((program, extra)) = of(kit.completes, family) {
        commands.push(format!(
            "if ! command -v {program} >/dev/null; then \\\n  {}; \\\n  fi",
            install(found.install, &owned(extra))
        ));
    }
    if !wanted.is_empty() {
        commands.extend(owned(kit.before));
        let quoted: Vec<String> = wanted.iter().map(|item| quote(item)).collect();
        commands.push(listed(kit.install, &quoted));
    }
    let leftovers: &[&str] = if wanted.is_empty() {
        &[]
    } else {
        kit.leftovers
    };
    commands.extend(cleanup(found, leftovers));
    let mut lines = run(&commands);
    if !wanted.is_empty()
        && let Some(((first, value), rest)) = kit.env.split_first()
    {
        let mut parts = vec![format!("ENV {first}=\"{value}\"")];
        parts.extend(rest.iter().map(|(key, value)| format!("{key}=\"{value}\"")));
        lines.push(parts.join(" \\\n    "));
    }
    Ok(lines)
}

fn render_launch(context: &Context<'_>) -> Rendered<Vec<String>> {
    let lines = script_lines(context.step)?;
    let files = AUTOSTART_FILES.join(" ");
    let mut commands = vec![
        banner_or(context.step, "launch command"),
        "mkdir -p /defaults".to_owned(),
        write(&lines, "/tmp/autostart"),
    ];
    if context.option("placement", 512)? == "before" {
        commands.push(format!(
            "for file in {files}; do if [ -f \"$file\" ]; then cat /tmp/autostart \"$file\" > /tmp/autostart.new && cat /tmp/autostart.new > \"$file\"; else cp /tmp/autostart \"$file\"; fi; done"
        ));
    } else {
        commands.push(format!(
            "for file in {files}; do cp /tmp/autostart \"$file\"; done"
        ));
    }
    commands.push("rm -f /tmp/autostart /tmp/autostart.new".to_owned());
    Ok(run(&commands))
}

fn render_startup(context: &Context<'_>) -> Rendered<Vec<String>> {
    let step = context.step;
    let mut lines = script_lines(step)?;
    if !lines.first().is_some_and(|line| line.starts_with("#!")) {
        lines.insert(0, "#!/usr/bin/with-contenv bash".to_owned());
    }
    let service = context.option("mode", 512)? == "service";
    let folder = if service {
        "/custom-services.d"
    } else {
        "/custom-cont-init.d"
    };
    let title = match context.option("name", 48)?.as_str() {
        "" => text(step, "note").to_owned(),
        title => title.to_owned(),
    };
    let path = format!(
        "{folder}/{}",
        slug(&title, &format!("sealskin-{}", text(step, "id")))
    );
    Ok(run(&[
        banner_or(step, if service { "service" } else { "startup script" }),
        format!("mkdir -p {folder}"),
        write(&lines, &path),
        format!("chmod 755 {path}"),
    ]))
}

/// A shell script's lines as the commands of one `RUN`: blank lines and comments go; a line the
/// shell is not done with (one that ends in a backslash, an operator, or the opening word of a
/// block) runs into the next; a line before the closing word of a block ends in `;`.
#[must_use]
pub fn join_script(script: &str) -> Vec<String> {
    let script = script.replace("\r\n", "\n");
    let lines: Vec<&str> = script
        .split('\n')
        .map(str::trim_end)
        .filter(|line| !line.trim().is_empty() && !line.trim_start().starts_with('#'))
        .collect();
    let mut commands = Vec::new();
    let mut current = String::new();
    for (index, line) in lines.iter().enumerate() {
        let text = if current.is_empty() {
            line.trim()
        } else {
            line
        };
        let following = lines
            .get(index + 1)
            .and_then(|next| next.split_whitespace().next())
            .unwrap_or_default();
        let last_word = text.split_whitespace().last().unwrap_or_default();
        if text.ends_with('\\') {
            current.push_str(text);
            current.push_str("\n  ");
        } else if OPEN_ENDINGS[..4]
            .iter()
            .any(|ending| text.ends_with(ending))
            || OPEN_ENDINGS[4..].contains(&last_word)
        {
            current.push_str(text);
            current.push_str(" \\\n  ");
        } else if CLOSERS.contains(&following)
            || ["fi;", "done;", "esac;", "}"]
                .iter()
                .any(|closer| following.starts_with(closer))
        {
            current.push_str(text);
            current.push_str("; \\\n  ");
        } else {
            commands.push(format!("{current}{text}"));
            current.clear();
        }
    }
    if !current.is_empty() {
        commands.push(current.trim_end_matches([' ', '\\', '\n']).to_owned());
    }
    commands
}

fn render_run(context: &Context<'_>) -> Rendered<Vec<String>> {
    let commands = join_script(text(context.step, "script"));
    if commands.is_empty() {
        return Err(StepError::new("no_commands"));
    }
    let mut all = vec![banner_or(context.step, "run commands")];
    all.extend(commands);
    Ok(run(&all))
}

fn render_raw(context: &Context<'_>) -> Rendered<Vec<String>> {
    let raw = text(context.step, "text").replace("\r\n", "\n");
    let raw = raw.trim_matches('\n');
    if raw.trim().is_empty() {
        return Err(StepError::new("no_instructions"));
    }
    if instructions(raw)
        .iter()
        .any(|(_, keyword, _)| keyword == "FROM")
    {
        return Err(StepError::new("guided_from"));
    }
    Ok(raw.split('\n').map(str::to_owned).collect())
}

/// The renderer of a kind of step.
type Renderer = fn(&Context<'_>) -> Rendered<Vec<String>>;

const RENDERERS: &[(&str, Renderer)] = &[
    ("packages", render_packages),
    ("app", render_app),
    ("ppa", render_ppa),
    ("download", render_download),
    ("desktop", render_desktop),
    ("files", render_files),
    ("fonts", render_fonts),
    ("certificates", render_certificates),
    ("env", render_env),
    ("proxy", render_proxy),
    ("docker", render_docker),
    ("devkit", render_devkit),
    ("launch", render_launch),
    ("startup", render_startup),
    ("run", render_run),
    ("raw", render_raw),
];

/// A Dockerfile's instructions as `(line, KEYWORD, arguments)`, continuation lines joined.
#[must_use]
pub fn instructions(text: &str) -> Vec<(usize, String, String)> {
    let mut found = Vec::new();
    let mut start = 0;
    let mut pending = String::new();
    let split = |line: &str| {
        let line = line.trim();
        let (keyword, arguments) = line.split_once(' ').unwrap_or((line, ""));
        (keyword.to_uppercase(), arguments.trim().to_owned())
    };
    for (number, raw) in text.replace("\r\n", "\n").split('\n').enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if pending.is_empty() {
            start = number + 1;
        }
        if let Some(head) = line.strip_suffix('\\') {
            pending.push_str(head);
            pending.push(' ');
            continue;
        }
        let (keyword, arguments) = split(&format!("{pending}{line}"));
        found.push((start, keyword, arguments));
        pending.clear();
    }
    if !pending.trim().is_empty() {
        let (keyword, arguments) = split(&pending);
        found.push((start, keyword, arguments));
    }
    found
}

fn problem(level: &str, message: &str, line: Option<usize>, step: Option<&str>) -> Value {
    json!({ "level": level, "message": message, "line": line, "step": step })
}

fn uses_base(image: &str, reference: &str) -> bool {
    reference == format!("${{{BASE_ARG}}}")
        || reference == format!("${BASE_ARG}")
        || reference == image
}

/// What a Dockerfile written by hand would do that a session, or this node's builder, does not
/// take: an `error` is a build that cannot start; a `warning` builds. `home` is where a session
/// mounts its home directory (`container_config_path`).
#[must_use]
pub fn lint(text: &str, image: &str, recipe: &Map<String, Value>, home: &str) -> Vec<Value> {
    let mut problems = Vec::new();
    let known: Vec<String> = recipe
        .get("files")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| item["name"].as_str())
        .map(|name| format!("{CONTEXT_FILES}/{name}"))
        .collect();
    let (braced, plain) = (format!("${{{BASE_ARG}}}"), format!("${BASE_ARG}"));
    let mut declared = false;
    let mut stages: Vec<(String, bool)> = Vec::new();
    let mut final_from_base = false;
    let mut seen_from = false;
    let mut last: Vec<(usize, String, String)> = Vec::new();
    for (line, keyword, arguments) in instructions(text) {
        if keyword == "ARG"
            && !seen_from
            && arguments.split('=').next().unwrap_or_default().trim() == BASE_ARG
        {
            declared = true;
        }
        if keyword == "FROM" {
            seen_from = true;
            let words: Vec<&str> = arguments
                .split_whitespace()
                .filter(|word| !word.starts_with("--"))
                .collect();
            let reference = words.first().copied().unwrap_or_default();
            let lowered = reference.to_lowercase();
            let based = uses_base(image, reference)
                || stages
                    .iter()
                    .rev()
                    .find(|(name, _)| *name == lowered)
                    .is_some_and(|(_, based)| *based);
            if (reference == braced || reference == plain) && !declared {
                problems.push(problem(
                    "error",
                    &format!("FROM names {BASE_ARG} before an ARG {BASE_ARG} line declares it."),
                    Some(line),
                    None,
                ));
            }
            if words.len() >= 3 && words[1].eq_ignore_ascii_case("AS") {
                stages.push((words[2].to_lowercase(), based));
            }
            final_from_base = based;
            last.clear();
            continue;
        }
        last.push((line, keyword.clone(), arguments.clone()));
        let flags: Vec<&str> = arguments
            .split_whitespace()
            .filter(|word| word.starts_with("--"))
            .collect();
        let buildkit = flags.iter().any(|flag| {
            ["--mount", "--chmod", "--link", "--network", "--security"]
                .iter()
                .any(|prefix| flag.starts_with(prefix))
        }) || (keyword != "ADD" && HEREDOC.is_match(&arguments));
        if matches!(keyword.as_str(), "RUN" | "COPY" | "ADD") && buildkit {
            problems.push(problem(
                "warning",
                "This line needs BuildKit; a node builds with Docker's classic builder, which refuses it.",
                Some(line),
                None,
            ));
        }
        if matches!(keyword.as_str(), "COPY" | "ADD")
            && !flags.iter().any(|flag| flag.starts_with("--from"))
        {
            let parts: Vec<Value> = if arguments.starts_with('[') {
                serde_json::from_str::<Vec<Value>>(&arguments).unwrap_or_default()
            } else {
                arguments
                    .split_whitespace()
                    .filter(|word| !word.starts_with("--"))
                    .map(|word| json!(word))
                    .collect()
            };
            let sources = parts.split_last().map_or(&[][..], |(_, sources)| sources);
            for source in sources.iter().filter_map(Value::as_str) {
                if source.starts_with(&format!("{CONTEXT_FILES}/"))
                    && !known.iter().any(|name| name == source)
                {
                    problems.push(problem(
                        "error",
                        &format!("{source} is not among the recipe's files."),
                        Some(line),
                        None,
                    ));
                }
            }
        }
    }
    if !seen_from {
        problems.push(problem(
            "error",
            &format!(
                "A Dockerfile starts from an image: ARG {BASE_ARG}, then FROM ${{{BASE_ARG}}}."
            ),
            None,
            None,
        ));
        return problems;
    }
    if !final_from_base {
        problems.push(problem(
            "warning",
            &format!(
                "The last stage is not built on ${{{BASE_ARG}}}: the image is not a layer on the application's."
            ),
            None,
            None,
        ));
    }
    let mut user = String::new();
    let mut user_line = None;
    for (line, keyword, arguments) in last {
        match keyword.as_str() {
            "ENTRYPOINT" | "CMD" => problems.push(problem(
                "warning",
                &format!("{keyword} replaces the image's init, which starts the desktop."),
                Some(line),
                None,
            )),
            "USER" => {
                arguments
                    .split(':')
                    .next()
                    .unwrap_or_default()
                    .trim()
                    .clone_into(&mut user);
                user_line = Some(line);
            }
            "COPY" | "ADD" | "WORKDIR" => {
                let target = arguments
                    .split_whitespace()
                    .last()
                    .unwrap_or_default()
                    .trim_matches(|ch| ch == '"' || ch == ']' || ch == ',');
                if target == home || target.starts_with(&format!("{home}/")) {
                    problems.push(problem(
                        "warning",
                        &format!(
                            "A session mounts its home directory at {home}, over what the image holds there."
                        ),
                        Some(line),
                        None,
                    ));
                }
            }
            _ => {}
        }
    }
    if !user.is_empty() && user != "root" && user != "0" {
        problems.push(problem(
            "warning",
            "The image's init runs as root; end on USER root.",
            user_line,
            None,
        ));
    }
    problems
}

/// A recipe as a Dockerfile for one base image: `dockerfile`, `buildargs`, `blocks` (each
/// rendered step's `step`, `start`, and `end` line, one-based), and `problems` (`level`,
/// `message`, `line`, `step`).
///
/// `image` is the application's image on this node; `family` the image's distribution family, or
/// empty; `portable` writes a guided recipe's `FROM` through [`BASE_ARG`], as developer mode
/// starts from; `distro` is the `ID` of the image's `os-release`; `home` is where sessions mount
/// their home directory.
#[must_use]
pub fn render(
    recipe: &Map<String, Value>,
    image: &str,
    family: &str,
    portable: bool,
    distro: &str,
    home: &str,
) -> Value {
    if text(recipe, "mode") == "dockerfile" {
        let mut dockerfile = text(recipe, "dockerfile").replace("\r\n", "\n");
        if !dockerfile.ends_with('\n') {
            dockerfile.push('\n');
        }
        let problems = lint(&dockerfile, image, recipe, home);
        return json!({
            "dockerfile": dockerfile,
            "buildargs": { BASE_ARG: image },
            "blocks": [],
            "problems": problems,
        });
    }
    let mut lines: Vec<String> = if portable {
        vec![format!("ARG {BASE_ARG}"), format!("FROM ${{{BASE_ARG}}}")]
    } else {
        vec![format!("FROM {image}")]
    };
    let family = match text(recipe, "family") {
        "" => family,
        chosen => chosen,
    };
    let mut blocks = Vec::new();
    let mut problems = Vec::new();
    for step in recipe
        .get("steps")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_object)
    {
        if !step.get("enabled").and_then(Value::as_bool).unwrap_or(true) {
            continue;
        }
        let context = Context {
            step,
            family,
            recipe,
            distro,
        };
        let Some(renderer) = named(RENDERERS, text(step, "kind")) else {
            continue;
        };
        match renderer(&context) {
            Ok(block) => {
                let block: Vec<String> = block.join("\n").split('\n').map(str::to_owned).collect();
                lines.push(String::new());
                blocks.push(json!({
                    "step": step.get("id"),
                    "start": lines.len() + 1,
                    "end": lines.len() + block.len(),
                }));
                lines.extend(block);
            }
            Err(error) => problems.push(problem(
                "error",
                &error.message(),
                None,
                step.get("id").and_then(Value::as_str),
            )),
        }
    }
    json!({
        "dockerfile": format!("{}\n", lines.join("\n")),
        "buildargs": {},
        "blocks": blocks,
        "problems": problems,
    })
}

#[cfg(test)]
mod tests;
