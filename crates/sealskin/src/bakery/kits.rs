// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The Bakery's catalog, as the Python server's `bakekits` holds it: what the guided steps offer
//! by name, per distribution family.
//!
//! Each table maps a choice of a step to the packages, addresses, and paths it stands for on each
//! family (`alpine`, `arch`, `debian`, `fedora`). A family a choice has no entry for is one the
//! editor does not offer it on, and the renderer refuses it there; [`offers`] is what the editor
//! reads.

use serde_json::{Map, Value, json};

/// Per family, what a choice stands for there.
pub type PerFamily<T> = &'static [(&'static str, T)];

/// The entry of a family in a table, none where the choice is not offered there.
#[must_use]
pub fn of<T: Copy>(table: PerFamily<T>, family: &str) -> Option<T> {
    table
        .iter()
        .find(|(name, _)| *name == family)
        .map(|(_, value)| *value)
}

/// The `ID` of `os-release` on the images a personal package archive installs on.
pub const PPA_DISTROS: [&str; 1] = ["ubuntu"];

/// Named sets of packages the package step adds in one click.
pub const BUNDLES: &[(&str, PerFamily<&[&str]>)] = &[
    (
        "companions",
        &[
            (
                "alpine",
                &["galculator", "mousepad", "ristretto", "xarchiver"],
            ),
            (
                "arch",
                &["galculator", "mousepad", "ristretto", "xarchiver"],
            ),
            (
                "debian",
                &["galculator", "mousepad", "ristretto", "xarchiver"],
            ),
            (
                "fedora",
                &["galculator", "mousepad", "ristretto", "xarchiver"],
            ),
        ],
    ),
    (
        "shell",
        &[
            ("alpine", &["git", "htop", "less", "neovim", "tmux", "zsh"]),
            ("arch", &["git", "htop", "less", "neovim", "tmux", "zsh"]),
            ("debian", &["git", "htop", "less", "neovim", "tmux", "zsh"]),
            ("fedora", &["git", "htop", "less", "neovim", "tmux", "zsh"]),
        ],
    ),
    (
        "build",
        &[
            ("alpine", &["build-base", "cmake", "git", "pkgconf"]),
            ("arch", &["base-devel", "cmake", "git"]),
            ("debian", &["build-essential", "cmake", "git", "pkg-config"]),
            (
                "fedora",
                &[
                    "cmake",
                    "gcc",
                    "gcc-c++",
                    "git",
                    "make",
                    "pkgconf-pkg-config",
                ],
            ),
        ],
    ),
    (
        "archives",
        &[
            ("alpine", &["7zip", "unzip", "xz", "zip"]),
            ("arch", &["7zip", "unrar", "unzip", "xz", "zip"]),
            (
                "debian",
                &["7zip", "unrar-free", "unzip", "xz-utils", "zip"],
            ),
            ("fedora", &["7zip", "unzip", "xz", "zip"]),
        ],
    ),
];

/// A set of fonts a distribution packages.
pub struct FontPack {
    /// The packages per family.
    pub packages: PerFamily<&'static [&'static str]>,
    /// Commands run before the install, per family.
    pub before: PerFamily<&'static [&'static str]>,
    /// Commands run after it, per family.
    pub after: PerFamily<&'static [&'static str]>,
    /// Install the packages over the copy the image holds.
    pub reinstall: bool,
    /// The pack has a license the administrator accepts in the step.
    pub eula: bool,
}

/// The font packs a fonts step offers.
pub const FONT_PACKS: &[(&str, FontPack)] = &[
    (
        "office",
        FontPack {
            packages: &[
                ("alpine", &["font-carlito", "font-liberation"]),
                ("arch", &["ttf-caladea", "ttf-carlito", "ttf-liberation"]),
                (
                    "debian",
                    &[
                        "fonts-crosextra-caladea",
                        "fonts-crosextra-carlito",
                        "fonts-liberation",
                    ],
                ),
                (
                    "fedora",
                    &[
                        "google-carlito-fonts",
                        "google-crosextra-caladea-fonts",
                        "liberation-fonts-all",
                    ],
                ),
            ],
            before: &[],
            after: &[],
            reinstall: false,
            eula: false,
        },
    ),
    (
        "cjk",
        FontPack {
            packages: &[
                ("alpine", &["font-noto-cjk", "font-noto-cjk-extra"]),
                ("arch", &["noto-fonts-cjk"]),
                ("debian", &["fonts-noto-cjk", "fonts-noto-cjk-extra"]),
                (
                    "fedora",
                    &["google-noto-sans-cjk-fonts", "google-noto-serif-cjk-fonts"],
                ),
            ],
            // The base image keeps the serif and bold CJK files out of its install.
            before: &[("debian", &["rm -f /etc/dpkg/dpkg.cfg.d/selkies-fonts"])],
            after: &[],
            reinstall: true,
            eula: false,
        },
    ),
    (
        "noto",
        FontPack {
            packages: &[
                ("alpine", &["font-noto", "font-noto-extra"]),
                ("arch", &["noto-fonts", "noto-fonts-extra"]),
                ("debian", &["fonts-noto-extra", "fonts-noto-ui-core"]),
                (
                    "fedora",
                    &["google-noto-sans-fonts", "google-noto-serif-fonts"],
                ),
            ],
            before: &[],
            after: &[],
            reinstall: false,
            eula: false,
        },
    ),
    (
        "microsoft",
        FontPack {
            packages: &[
                ("alpine", &["msttcorefonts-installer"]),
                ("debian", &["ttf-mscorefonts-installer"]),
            ],
            before: &[(
                "debian",
                &[
                    "echo \"ttf-mscorefonts-installer msttcorefonts/accepted-mscorefonts-eula select true\" | debconf-set-selections",
                ],
            )],
            after: &[("alpine", &["update-ms-fonts"])],
            reinstall: false,
            eula: true,
        },
    ),
];

/// A language's toolchain and how its own packages are installed outside the home directory.
pub struct DevKit {
    /// The toolchain's packages per family.
    pub packages: PerFamily<&'static [&'static str]>,
    /// Per family, a program and the packages installed when the toolchain's own did not bring it.
    pub completes: PerFamily<(&'static str, &'static [&'static str])>,
    /// The command that installs the language's packages, their names following it; empty for a
    /// kit with none.
    pub install: &'static str,
    /// Commands run before `install`.
    pub before: &'static [&'static str],
    /// Paths removed after it.
    pub leftovers: &'static [&'static str],
    /// Variables the image keeps.
    pub env: &'static [(&'static str, &'static str)],
    /// What one of the language's package names looks like.
    pub pattern: &'static str,
}

/// What a package name of most languages looks like.
const NAME_PATTERN: &str = r"^[A-Za-z0-9@][A-Za-z0-9+._:@=~<>!/\[\],-]*$";

/// The virtual environment a Python kit's packages are installed in; its `bin` goes last on
/// `PATH`.
pub const PYTHON_VENV: &str = "/opt/venv";

/// The toolchains a devkit step offers.
pub const DEV_KITS: &[(&str, DevKit)] = &[
    (
        "python",
        DevKit {
            packages: &[
                ("alpine", &["py3-pip", "python3", "python3-dev"]),
                ("arch", &["python", "python-pip"]),
                (
                    "debian",
                    &["python3", "python3-dev", "python3-pip", "python3-venv"],
                ),
                ("fedora", &["python3", "python3-devel", "python3-pip"]),
            ],
            completes: &[],
            install: "/opt/venv/bin/pip install --no-cache-dir",
            before: &["python3 -m venv --system-site-packages /opt/venv"],
            leftovers: &["/root/.cache"],
            env: &[("PATH", "${PATH}:/opt/venv/bin")],
            pattern: NAME_PATTERN,
        },
    ),
    (
        "node",
        DevKit {
            packages: &[
                ("alpine", &["nodejs", "npm"]),
                ("arch", &["nodejs", "npm"]),
                ("debian", &["nodejs"]),
                ("fedora", &["nodejs", "nodejs-npm"]),
            ],
            // Node from its vendor's repository, which a base image may name, brings npm and
            // conflicts with the distribution's.
            completes: &[("debian", ("npm", &["npm"]))],
            install: "npm install -g --prefix /usr/local",
            before: &[],
            leftovers: &["/root/.npm"],
            env: &[],
            pattern: NAME_PATTERN,
        },
    ),
    (
        "rust",
        DevKit {
            packages: &[
                ("alpine", &["build-base", "cargo"]),
                ("arch", &["base-devel", "rust"]),
                ("debian", &["build-essential", "cargo"]),
                ("fedora", &["cargo", "gcc"]),
            ],
            completes: &[],
            install: "CARGO_HOME=/tmp/cargo cargo install --root /usr/local",
            before: &[],
            leftovers: &["/tmp/cargo"],
            env: &[],
            pattern: NAME_PATTERN,
        },
    ),
    (
        "go",
        DevKit {
            packages: &[
                ("alpine", &["go"]),
                ("arch", &["go"]),
                ("debian", &["golang"]),
                ("fedora", &["golang"]),
            ],
            completes: &[],
            install: "GOBIN=/usr/local/bin GOPATH=/tmp/go GOCACHE=/tmp/go-cache GOFLAGS=-modcacherw go install",
            before: &[],
            leftovers: &["/tmp/go", "/tmp/go-cache"],
            env: &[],
            pattern: NAME_PATTERN,
        },
    ),
    (
        "java",
        DevKit {
            packages: &[
                ("alpine", &["openjdk21"]),
                ("arch", &["jdk-openjdk"]),
                ("debian", &["default-jdk"]),
                ("fedora", &["java-latest-openjdk-devel"]),
            ],
            completes: &[],
            install: "",
            before: &[],
            leftovers: &[],
            env: &[],
            pattern: NAME_PATTERN,
        },
    ),
];

/// An APT repository a vendor publishes its application in.
#[derive(Clone, Copy)]
pub struct Repository {
    /// Where the signing key is fetched from.
    pub key_url: &'static str,
    /// Where it is kept; `.asc` for an armored key, `.gpg` for a binary one.
    pub key_file: &'static str,
    /// The line of the `sources.list.d` file, `{key}` standing for `key_file`.
    pub source: &'static str,
    /// The origin whose packages win over the distribution's, or empty.
    pub pin: &'static str,
}

/// An application the curated step installs.
pub struct App {
    /// The name the editor shows.
    pub name: &'static str,
    /// The packages per family, from the distribution or from `repository`.
    pub packages: PerFamily<&'static [&'static str]>,
    /// The program that starts it, which its desktop entries name.
    pub command: &'static str,
    /// The vendor's APT repository per `os-release` `ID`; a distribution with an entry installs
    /// from it.
    pub repository: PerFamily<Repository>,
    /// The personal package archive per `os-release` `ID` the packages come from there.
    pub ppa: PerFamily<&'static str>,
    /// The program on the families that name it differently.
    pub commands: PerFamily<&'static str>,
    /// The program needs `--no-sandbox` inside a container.
    pub sandbox: bool,
    /// The application opens web links.
    pub browser: bool,
}

impl App {
    /// Whether the application installs on a family, a vendor's repository only on the
    /// distributions it names.
    #[must_use]
    pub fn offered(&self, family: &str, distro: &str) -> bool {
        if of(self.packages, family).is_none() {
            return false;
        }
        self.repository.is_empty() || of(self.repository, distro).is_some() || family != "debian"
    }
}

const MOZILLA: Repository = Repository {
    key_url: "https://packages.mozilla.org/apt/repo-signing-key.gpg",
    key_file: "/etc/apt/keyrings/packages.mozilla.org.asc",
    source: "deb [signed-by={key}] https://packages.mozilla.org/apt mozilla main",
    pin: "packages.mozilla.org",
};
const GOOGLE: Repository = Repository {
    key_url: "https://dl.google.com/linux/linux_signing_key.pub",
    key_file: "/etc/apt/keyrings/google-chrome.asc",
    source: "deb [arch=amd64 signed-by={key}] https://dl.google.com/linux/chrome/deb/ stable main",
    pin: "",
};
const BRAVE: Repository = Repository {
    key_url: "https://brave-browser-apt-release.s3.brave.com/brave-browser-archive-keyring.gpg",
    key_file: "/etc/apt/keyrings/brave-browser.gpg",
    source: "deb [signed-by={key}] https://brave-browser-apt-release.s3.brave.com/ stable main",
    pin: "",
};
const MICROSOFT: Repository = Repository {
    key_url: "https://packages.microsoft.com/keys/microsoft.asc",
    key_file: "/etc/apt/keyrings/microsoft.asc",
    source: "deb [arch=amd64,arm64,armhf signed-by={key}] https://packages.microsoft.com/repos/code stable main",
    pin: "",
};

/// The applications an app step offers.
pub const APPS: &[(&str, App)] = &[
    (
        "chromium",
        App {
            name: "Chromium",
            packages: &[
                ("alpine", &["chromium"]),
                ("arch", &["chromium"]),
                ("debian", &["chromium"]),
                ("fedora", &["chromium"]),
            ],
            command: "chromium",
            repository: &[],
            ppa: &[("ubuntu", "xtradeb/apps")],
            commands: &[("fedora", "chromium-browser")],
            sandbox: true,
            browser: true,
        },
    ),
    (
        "firefox",
        App {
            name: "Firefox",
            packages: &[
                ("alpine", &["firefox"]),
                ("arch", &["firefox"]),
                ("debian", &["firefox"]),
                ("fedora", &["firefox"]),
            ],
            command: "firefox",
            repository: &[("debian", MOZILLA), ("ubuntu", MOZILLA), ("kali", MOZILLA)],
            ppa: &[],
            commands: &[],
            sandbox: false,
            browser: true,
        },
    ),
    (
        "chrome",
        App {
            name: "Google Chrome",
            packages: &[("debian", &["google-chrome-stable"])],
            command: "google-chrome-stable",
            repository: &[("debian", GOOGLE), ("ubuntu", GOOGLE), ("kali", GOOGLE)],
            ppa: &[],
            commands: &[],
            sandbox: true,
            browser: true,
        },
    ),
    (
        "brave",
        App {
            name: "Brave",
            packages: &[("debian", &["brave-browser"])],
            command: "brave-browser-stable",
            repository: &[("debian", BRAVE), ("ubuntu", BRAVE), ("kali", BRAVE)],
            ppa: &[],
            commands: &[],
            sandbox: true,
            browser: true,
        },
    ),
    (
        "vscode",
        App {
            name: "Visual Studio Code",
            packages: &[("debian", &["code"])],
            command: "code",
            repository: &[
                ("debian", MICROSOFT),
                ("ubuntu", MICROSOFT),
                ("kali", MICROSOFT),
            ],
            ppa: &[],
            commands: &[],
            sandbox: true,
            browser: false,
        },
    ),
];

/// The menu a desktop entry is listed under.
pub const DESKTOP_CATEGORIES: [&str; 9] = [
    "Utility",
    "Development",
    "Graphics",
    "Network",
    "Office",
    "AudioVideo",
    "Game",
    "Education",
    "System",
];

/// The entry of a named table, none for a name it lacks.
#[must_use]
pub fn named<'a, T>(table: &'a [(&str, T)], name: &str) -> Option<&'a T> {
    table
        .iter()
        .find(|(key, _)| *key == name)
        .map(|(_, value)| value)
}

/// What the guided steps offer on an image of a family and an `os-release` `ID`: `bundles`,
/// `fonts` (whether each pack has a license to accept), `devkits` (whether each kit installs
/// packages of its language), `apps` (`name` and `browser`), `categories`, and `hidden`, the
/// kinds of step the image cannot take.
#[must_use]
pub fn offers(family: &str, distro: &str) -> Value {
    let mut bundles = Map::new();
    for (name, packs) in BUNDLES {
        if let Some(packages) = of(packs, family) {
            bundles.insert((*name).into(), json!(packages));
        }
    }
    let mut fonts = Map::new();
    for (name, pack) in FONT_PACKS {
        if of(pack.packages, family).is_some() {
            fonts.insert((*name).into(), json!(pack.eula));
        }
    }
    let mut devkits = Map::new();
    for (name, kit) in DEV_KITS {
        if of(kit.packages, family).is_some() {
            devkits.insert((*name).into(), json!(!kit.install.is_empty()));
        }
    }
    let mut apps = Map::new();
    for (name, app) in APPS {
        if app.offered(family, distro) {
            apps.insert(
                (*name).into(),
                json!({ "name": app.name, "browser": app.browser }),
            );
        }
    }
    let hidden: Vec<&str> = if PPA_DISTROS.contains(&distro) {
        Vec::new()
    } else {
        vec!["ppa"]
    };
    json!({
        "bundles": bundles,
        "fonts": fonts,
        "devkits": devkits,
        "apps": apps,
        "categories": DESKTOP_CATEGORIES,
        "hidden": hidden,
    })
}
