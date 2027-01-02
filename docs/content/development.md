---
title: Development
description: Running the server from source, building the client, loading the extension, the mobile shells, tests, conventions, and this documentation site.
---

## Repository layout

```
VERSION              the one version number: server, UI, extension, app
crates/              the server (sealskin), its YAML (yaml), the policy catalog tool (policy-catalog)
client/              web UI source and the esbuild pipeline (dist/ui, dist/extension, dist/mobile)
browser_extension/   manifests, icons and the zip script for the extension shell
mobile/              Capacitor project for the iOS and Android shells
kubernetes/          the manifest that installs the server in a namespace
vpn/                 the VPN gateway image, and its tests against real servers
tests/parity/        the recorded scenarios a server is held to over its sockets, and their runner
tests/live/          the server and gateway images on a real Docker engine, beside the release before
docs/                this site (Fumadocs) with the pages under docs/content
release-notes/       one Markdown file per stable release
.github/workflows/   CI, Pre-release, Release, Mobile, Mobile Unsigned Validation and Docs
```

The server is Rust (axum on tokio), the `sealskin` executable of
`crates/sealskin` in the Cargo workspace at the repository root;
`crates/sealskin/assets` holds the files it compiles in or reads: the Caddyfile
template, the share password page, the template schema, and the browser policy
catalogs. The client is TypeScript (`client/src`),
bundled by esbuild (`client/build.ts`) with no framework; the shells are the same sources
packaged for Chrome, Firefox, and Capacitor.

## Prerequisites

* A Rust toolchain, a C compiler, CMake, and NASM (libjpeg-turbo, the JPEG
  codec the server decodes with, is built from its source with its SIMD code)
* Node.js 22.18 or newer, which runs the client's build and tests as the TypeScript they are
  (26 for the parity harness)
* Caddy on the `PATH` (the server starts it as a child process)
* Docker, with your user able to reach `/var/run/docker.sock`
* For the mobile shells: Android Studio with a JDK 21, or Xcode 27

## The server

From the repository root:

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

The tests put every path setting in a temporary directory and speak to no
real Docker engine (the cases that need images use a stand-in engine on a
loopback port), so they run anywhere. Inside a Kubernetes pod, run them under
`env -u KUBERNETES_SERVICE_HOST`, or the server takes the pod's cluster for
its backend. The handshake tests of the node's TLS
(`crates/sealskin/src/cluster/peer/tls_tests.rs`) need OpenSSL 3.5 or later
and Caddy on the `PATH` and skip without them; `SEALSKIN_TLS_TESTS=required`
makes a missing tool a failure, which is how CI's `tls-groups` job runs them,
built static, on the Alpine of the image's base and the release after it.

The release archives carry `crates/sealskin/THIRD-PARTY-NOTICES.txt`, the
licenses and notices of everything the executable links in, rendered by
cargo-about from `Cargo.lock` with `about.toml` and `about.hbs` beside it.
After a change to the server's dependencies, render it again with the command
in `about.toml`; CI's `notices` job fails while it differs.

CI uploads the coverage and the results of the client's tests to Codecov.

### Running it locally

The defaults assume the container's `/config` and `/storage`. To run on a
workstation, point the paths at a scratch directory and supply the two key
files the server refuses to start without:

```bash
mkdir -p ~/sealskin-dev/config/ssl ~/sealskin-dev/config/.config/sealskin ~/sealskin-dev/storage
cd ~/sealskin-dev/config/ssl
openssl genpkey -algorithm RSA -out server_key.pem -pkeyopt rsa_keygen_bits:4096
openssl req -new -x509 -days 365 -nodes -out proxy_cert.pem -keyout proxy_key.pem -subj "/CN=localhost"
```

Then, from the repository root, lay the state out as the container does:

```bash
state=~/sealskin-dev/config/.config/sealskin
export SEALSKIN_SERVER_PRIVATE_KEY_PATH=~/sealskin-dev/config/ssl/server_key.pem
export SEALSKIN_PROXY_CERT_PATH=~/sealskin-dev/config/ssl/proxy_cert.pem
export SEALSKIN_PROXY_KEY_PATH=~/sealskin-dev/config/ssl/proxy_key.pem
export SEALSKIN_CADDYFILE_PATH=$state/Caddyfile
export SEALSKIN_INSTALLED_APPS_PATH=$state/installed_apps.yml
export SEALSKIN_APP_STORES_PATH=$state/app_stores.yml
export SEALSKIN_APP_TEMPLATES_PATH=$state/app_templates
export SEALSKIN_KEYS_BASE_PATH=$state/keys
export SEALSKIN_GROUPS_BASE_PATH=$state/groups
export SEALSKIN_SESSIONS_DB_PATH=$state/sessions.yml
export SEALSKIN_PUBLIC_SHARES_METADATA_PATH=$state/public_shares.yml
export SEALSKIN_AUTOSTART_CACHE_PATH=$state/autostart_cache
export SEALSKIN_APP_STORE_CACHE_PATH=$state/app_stores_cache
export SEALSKIN_BROWSER_POLICIES_PATH=$state/browser_policies.yml
export SEALSKIN_COLLABORATION_PROFILES_PATH=$state/collaboration_profiles.yml
export SEALSKIN_PROOT_CATALOGS_PATH=$state/proot_catalogs.yml
export SEALSKIN_BAKERY_PATH=$state/bakery
export SEALSKIN_VPN_PROFILES_PATH=$state/vpn_profiles.yml
export SEALSKIN_BRANDING_PATH=$state/branding
export SEALSKIN_DASHBOARDS_PATH=$state/dashboards
export SEALSKIN_WIDGET_SECRETS_PATH=$state/widget_secrets
export SEALSKIN_REGISTRY_AUTH_PATH=~/sealskin-dev/config/.docker/config.json
export SEALSKIN_NETRC_PATH=~/sealskin-dev/config/.netrc
export SEALSKIN_STORAGE_PATH=~/sealskin-dev/storage
export SEALSKIN_UPLOAD_DIR=~/sealskin-dev/storage/uploads
export SEALSKIN_PUBLIC_STORAGE_PATH=~/sealskin-dev/storage/public
export SEALSKIN_HOME_TEMPLATES_PATH=~/sealskin-dev/storage/home_templates
export SEALSKIN_APP_ICONS_PATH=~/sealskin-dev/storage/app_icons
export SEALSKIN_CLUSTER_PATH=$state/cluster
export SEALSKIN_NODE_STATE_PATH=$state/node
export SEALSKIN_SSO_KEYS_PATH=$state/sso_keys.yml
export SEALSKIN_ROOT_KEY_PATH=~/sealskin-dev/config/root_key
export SEALSKIN_SHARED_FILES_PATH=~/sealskin-dev/storage/shared_store
export SEALSKIN_PROOT_APPS_PATH=~/sealskin-dev/storage/proot_apps
export SEALSKIN_BROWSER_POLICY_FILES_PATH=~/sealskin-dev/storage/browser_policies
export HOST_URL=localhost
cargo build --release -p sealskin
target/release/sealskin
```

Built in the checkout, it serves `client/dist/ui` and reads
`crates/sealskin/assets/template_schema.yml` from it. The same environment
runs `sealskin` from the folder of a release's
`sealskin-server-v<VERSION>-linux-<arch>.tar.gz`, which reads the UI, the
template schema, and the browser policy translations from beside itself.

The first start writes the key file of the built-in administrator `admin`,
`admin.json`, into `~/sealskin-dev/config`, three levels above the keys
directory, and the root key for the [web sign-in](signin.md) as the same
account beside it. Build the
client first (below) or the server has no UI to serve; `SEALSKIN_UI_PATH`
overrides where it looks. The [Settings Reference](settings.md) lists every
variable.

Outside a container the server cannot inspect itself, so host path
translation is the identity and the discovered ports are the configured
ones. Sessions are still started through Docker on the local daemon, and
the container has to be able to reach the session's IP on the default bridge
network, which is the case on a Linux host.

### The parity harness

`tests/parity` holds what the server answers, recorded first from the Python
server that came before it and now from the server of this tree, so that a
build can be held to the same answers. It starts the
server under test as an operator does, on a state directory of its own with
no container engine, no Kubernetes, and no address outside the run, and
speaks to it over HTTP and WebSocket alone: as a key-file client through the
E2EE handshake, with the modules the shells ship (`client/src/lib/e2ee.ts`,
`crypto-utils.ts`), and as the proxy, whose place the harness takes with the
secret the server wrote into its Caddyfile. The module docblocks under
`tests/parity/lib` say how each part works.

```bash
cd client && npm ci --ignore-scripts
npm run parity                        # every scenario, and the count of routes driven
SEALSKIN_PARITY_ONLY=shares npm run parity    # the scenarios whose file names contain a word
npm run parity:record -- shares       # record them again from the server of this tree
```

It needs Node 26, whose WebCrypto has the ML-KEM-768 the hybrid handshake
uses, and what the server builds with (above): without
`SEALSKIN_TEST_SERVER`, which names another executable to hold to the
recordings, it builds the server of this tree with Cargo's `iterate` profile,
under `CARGO_TARGET_DIR` where that is set, and starts it.
`SEALSKIN_PARITY_KEEP_STATE` leaves every state directory, the server's log in
it, where the run made it.

The server checks a SAML Response and a logout by form with its own XML
signature verifier (`crates/sealskin/src/sso/xmldsig.rs`), held case by case
to what signxml and lxml decided in the Python server. The record of those
decisions, under `crates/sealskin/tests/fixtures/saml`, was written with the
Python server and stays as the specification: canonical forms of hand-written
and random documents under the six canonicalization methods, base64 texts, and
signed Responses and logout requests (Keycloak, Okta and Azure AD shapes, every
signature and digest method, key info, schema breaks, and the signature
wrapping corpus; ML-DSA under a `SignatureContext` in a file of its own), each
with the Python server's verdict, the bytes it signs, and `xmlsec1`'s verdict
where `xmlsec1` was there to ask. `cargo test` reads it. `cargo +nightly fuzz
run xmldsig` in `crates/sealskin/fuzz` fuzzes the parser, the canonicalizer,
and the verifier from the seeds under `fuzz/seeds` (the targets `jpeg` and
`png` fuzz the reading of pictures), and `cargo bench -p
sealskin --bench xmldsig` times a check. In CI, ClusterFuzzLite (`fuzz.yml`,
`.clusterfuzzlite/`) fuzzes the changed code of a pull request that touches
them for five minutes and every target for an hour a day, and CodSpeed
(`codspeed.yml`) counts the instructions of the benchmarks under
`crates/sealskin/benches` (`xmldsig`, and `hot_paths`: the E2EE envelope, a
credential compared, a home's path joined, a user record read, a template's
settings brought up to date) under `cargo codspeed`.

A scenario is a JSON file under `tests/parity/scenarios`: ordered steps, each
a request and the answer recorded for it, with `${name}` for a value an
earlier step captured and `<<kind>>` for one no run repeats. Recording runs a
scenario twice on servers of their own and keeps what both answered, so a
recording never holds an id, a time, or a key of one run. A change to what a
route answers is recorded again in the commit that makes it, and the
recording's diff is the change to the contract.

`tests/parity/routes.json` lists the server's routes, by method and path
template in the order the server matches them; the server's test
`the_parity_harness_lists_every_route` (`crates/sealskin/src/api/tests.rs`)
fails where it and the router differ. Every route is driven by a scenario, and
one the scenarios can only see refused (it needs a container engine, a second
node, an identity provider) is named in `tests/parity/refusals.json` with what
it would take to have more of it: the run fails on a route no scenario drives,
on one only refused and not named there, and on one named there that a
scenario gets an answer from.

### In a container, and as a cluster

The released image brings Caddy and the init scripts; a static build of the
server from the checkout replaces the one it runs, `/app/sealskin/sealskin`,
so a change can be run the way it ships. From the repository root, build it as
`server-binaries.yml` does:

```bash
docker run --rm -v "$PWD:/src" -w /src rust:alpine sh -c \
  'apk add musl-dev cmake make nasm && cargo build --release -p sealskin'
```

and lay it over the image:

```dockerfile
FROM lscr.io/linuxserver/sealskin:latest
COPY target/release/sealskin /app/sealskin/sealskin
```

A change to what nodes say to each other is tried as a
[cluster](cluster.md#a-lab-on-one-machine), with two nodes at least.

### On a real engine

`tests/live/live.sh` runs a server image and a gateway image as an operator does,
on a host with Docker, `curl`, `jq` and OpenSSL, beside an earlier release, 0.5.3 in CI:
the upgrade of a used server with a session running, the hosts where the
router of the sessions' networks cannot run, and two sessions that must not reach
each other, over crashes of the router and the server too. The Live workflow
(`live.yml`) builds the images and runs it on every change to the code that
drives the engine. Everything it makes is named after `SEALSKIN_LIVE_NAME`, on
the networks `SEALSKIN_LIVE_NET` starts, and removed at the end:

```bash
tests/live/live.sh sealskin:live sealskin-vpn:live \
  lscr.io/linuxserver/sealskin:0.5.3 ghcr.io/selkies-project/sealskin-vpn:0.5.3
```

### The VPN gateway image

`vpn/` is the image of the [VPN](vpn.md) gateway, hub and spoke. Its tests
run it as the server does, against real servers, on a Linux host with
Docker, `/dev/net/tun` and the kernel's WireGuard:

```bash
docker build -t sealskin-vpn:test vpn
vpn/tests/image.sh sealskin-vpn:test
# kind, kubectl and jq on the PATH, and what the server builds with
vpn/tests/kind.sh sealskin-vpn:test ghcr.io/selkies-project/sealskin-vpn:0.5.3
```

A gateway connects to an OpenVPN 2.6 and an OpenVPN 2.7 server and serves a
session behind it, the router and a session's resolver answer a session's
names, and a hub carries spokes over WireGuard, with a preshared key and
without one. On a kind cluster, the server's own code, signed in as
the service account `kubernetes/sealskin.yml` grants, starts hubs of the
image and of 0.5.3, whose hub takes no preshared keys, adds spokes over
`pods/exec` with their preshared keys, and starts a deleted hub again (the kind tests of
`crates/sealskin/src/vpn/hubs/tests.rs`, which skip anywhere else). The VPN gateway image workflow runs both on every
change to `vpn/` or to the server's code that runs the image on Kubernetes,
and publishes the image only once they pass: as `main` and `main-<commit>`
from every push to `main`, the image to name in `SEALSKIN_VPN_IMAGE` when
trying a server built from `main`, and as `<version>` and `latest` from the
push that brings a new version alone (`vpn/tags.sh`, tested by
`crates/sealskin/tests/vpn_image_tags.rs`). `crates/sealskin/tests/vpn_entrypoint.rs`
checks the entrypoint's commands with stand-ins and needs none of this.

## The client

```bash
cd client
npm install
npm install --prefix test/browserstack  # the BrowserStack driver, whose types the checks read
npm run build                         # dist/ui, dist/extension, dist/mobile
npm run build -- --target ui          # one target
npm run watch                         # rebuild on change under src/
SEALSKIN_BUILD_STRICT=1 npm run build # fail if any page or entry is missing
npm test                              # the tests under test/, over the build
npm run test:ci                       # the same with lcov.info and junit.xml, which CI uploads
npm run typecheck                     # tsc, without emitting: src, the build and tests, the parity harness
npm run lint                          # ESLint over the same TypeScript
```

The modules under `src`, the build and the tests are TypeScript, checked strictly and held to the
typed ESLint rules [Selkies](https://github.com/selkies-project/selkies)' web
core is: no `any`, no type assertion that narrows (a value of unknown shape
is `unknown` and narrowed, `lib/narrow.ts`), no promise left unhandled, and
no inline configuration. They keep to erasable syntax, so Node runs them for
the tests with the types stripped and esbuild bundles them as they are; what
the build defines and what a shell's runtime puts on the page are declared in
`lib/build-defines.d.ts` and `lib/shell-globals.d.ts`. `build.ts` hands
esbuild no `tsconfig.json`: the type check's options are not the build's.
The build and the tests are checked as Node runs them, with Node's types, by
`tsconfig.node.json`, which `src`'s own project leaves out.

The E2EE tests (`test/e2ee.test.ts`) also run in the real browsers BrowserStack provides, each against its
own WebCrypto: nightly, and on a change to the handshake, its tests or the vector it shares with the server
(`.github/workflows/browserstack.yml`; the credentials are the organization's, so a fork skips it).
`test/browserstack/` bundles the file for a page with esbuild, stands in for Node's test runner, `assert` and
`fs`, and drives Edge and Firefox on Windows, Safari on macOS and Chrome on Android, and Firefox with its
`dom.webcrypto.encapsulation.enabled` preference on and in its beta channel. The ML-KEM-768 cases skip in a
browser whose WebCrypto has none; the run's summary and annotations say which browsers have it, so a browser
gaining it, in release, beta or behind a preference, shows there with its ML-KEM cases already run. After `npm ci` in `client/` and in
`client/test/browserstack/`, with `BROWSERSTACK_USERNAME` and `BROWSERSTACK_ACCESS_KEY` set,
`node test/browserstack/run.ts` runs it (`BROWSERSTACK_CASES=safari-macos` picks platforms).

| Output | Consumer | Hashed | Minified |
| --- | --- | --- | --- |
| `dist/ui` | served by the server under `/ui/`, the web app's page at `/` | yes | yes |
| `dist/extension` | contents of the extension zip | no | no (store review friendly) |
| `dist/mobile` | Capacitor web directory (`mobile/www`) | no | no |

The build reads every HTML page of a target and turns each local
`<script src>` and `<link rel="stylesheet" href>` into an esbuild entry,
then rewrites the tag to the emitted file name:

* `<script type="module">` is bundled as ESM; a plain `<script>` becomes a
  classic IIFE bundle (the extension background script and anything loaded
  without module support).
* `src/shell/background.ts` is always bundled for the extension and mobile
  targets even though no page references it.
* Anything under `vendor/` is copied verbatim, never bundled.
  `browser_extension/icons` is copied to every target.
* The served UI also gets the connection page, the web app's service worker
  (`sw.js`, unhashed: its address is its scope), and `mobile/assets/logo.png`
  as the installed web app's large icon.
* `{{PLACEHOLDER}}` tokens in HTML (the room page) are left for the server to
  substitute.
* Pages that import `lib/i18n.ts` must sit at the target root, because the
  language files are addressed relative to the page.

Bundled code can use these compile-time defines: `__UI_VERSION__` (the
`VERSION` string), `__BRIDGE_VERSION__` (`1`), `__SHELL_TARGET__` (`"ui"`,
`"extension"`, or `"mobile"`), and `__I18N_FILES__` (language code to language
file path, hashed for the served UI). The background script imports the
context menu titles from `sealskin-i18n/context-menu`, a module the build
generates under `dist/.generated/` from `background.contextMenu` of every
language, because the menus are registered before any page could load a
language file.

### Translations

`src/i18n/<code>.json` holds one language and is the single source for every
target. At build time each is deep-merged over English and written as an ES
module whose default export is the dictionary, so a page loads one file with
`import()`, as a script its own policy allows, rather than as fetched data; a
missing key falls back to English, and so does a language whose file fails to
load. To add a language, drop in a file and rebuild.

The served UI gets the full dictionaries, minified and content-hashed. The
extension and the mobile app must read in the user's language before any
server is configured, so they bundle their own copy, generated at build time
from the same source files: the build scans the HTML pages and scripts
that ended up in the shell bundle for `data-i18n*` attributes and quoted
dotted keys, adds the blocks listed whole in `src/shell/i18n-namespaces.json`
(needed for keys assembled at runtime, such as `shell.host.*`), and writes
one pretty-printed `i18n/<code>.js` per language holding only those keys.
Nothing is mirrored by hand: a string added to the connection page or the
host panel is picked up on the next build, and strings the shells never show
stay out of the store packages. The collaboration room keeps its own bundled
translations in `src/ui/room/translation.ts` since it is served on its own
route.

Update the translations whenever user-facing strings change.

### Loading the extension unpacked

After `npm run build`:

* **Chrome**: copy `client/dist/extension/manifest.chrome.json` to
  `client/dist/extension/manifest.json`, open `chrome://extensions`, enable
  Developer mode, and **Load unpacked** on `client/dist/extension`.
* **Firefox**: copy `manifest.firefox.json` to `manifest.json`, open
  `about:debugging#/runtime/this-firefox`, and **Load Temporary Add-on**,
  picking that `manifest.json`.

`browser_extension/build.sh` runs the client build and zips the Chrome and
Firefox packages with the version from `VERSION`; that is what the release
workflows upload and what gets submitted to the stores.

With a self-signed certificate on the server, the extension falls back to
plain HTTP on the API port until you accept the certificate; the host's
**Open server** button opens the right page for that, and a notice above a
page framed over plain HTTP says so. Once a server has answered over HTTPS
the extension no longer falls back on its own: a later failure (the browser
forgot the accepted certificate, or something blocks the port) shows a panel
that asks before it continues without TLS for the rest of the browser
session. Firefox requires a trusted certificate for extension traffic.

## The mobile shells

```bash
cd mobile
npm install
npm run android    # builds dist/mobile, copies it to www/, cap sync, opens Android Studio
npm run ios        # same, then opens Xcode
```

`mobile/ios/` is committed; `mobile/android/` is generated by `build.sh`,
which also produces a signed APK and AAB when the keystore variables are set
(see [Releasing](releasing.md)) and a debug APK otherwise. `gen-assets.mjs`
draws every icon and splash from `assets/logo.png`, the Android launcher icons
into the generated project included, so a sideloaded APK looks like the store's. Android's
`versionCode` is derived from `VERSION` locally and overridden by a build
number in CI. Native plugins: Browser (sessions in a Custom Tab or Safari
view), App (back button), Filesystem, blob writer, and file opener
(downloads), and the barcode scanner (the application key's QR code on the
connection page), which needs the camera: `NSCameraUsageDescription` is in
`Info.plist`, and `build.sh` adds the permission to the generated Android
manifest. The WebView needs a trusted certificate.

Pull requests run **Mobile Unsigned Validation** against the exact head
commit. To validate another branch or commit without release credentials, run
it from the Actions tab and enter its ref. The workflow performs clean npm
installs, the strict mobile client build, an Android debug
build without release signing material, and an iOS simulator Debug build with
code signing disabled. It opens the iOS build in a simulator and uploads a
picture of it as `ios-opened`, and the three dependency resolution text files
as `mobile-resolutions-<commit>`. Select **refresh_dependencies** when
intentionally regenerating those files through the supported Capacitor and npm
commands; review and commit the results before running the normal validation.

The workflow also runs Capacitor 8.6.0's own HTTP-interceptor navigation
regression fixtures from the pinned upstream commit. Android runs the
instrumented `HttpInterceptorNavigationTest` in a dedicated software-rendered
emulator with its guest network interface disabled. iOS runs
`HttpInterceptorNavigationTests` through the official `Capacitor` scheme in a
simulator. Their navigation inputs are in memory and load no session data or
remote payload.

## Versioning

`VERSION` at the repository root is read by the client build (stamped into
the served UI manifest, both extension manifests, and the mobile package), by
the packaging scripts (artifact names, Android `versionCode`), and by the
server, which compiles it in (`crates/sealskin/src/server.rs`; the API and
`/api/ui/version`). [Releasing](releasing.md) explains how a version becomes a release.

## This documentation

The pages are plain Markdown under `docs/content` and are what the Docs
workflow publishes to GitHub Pages. Editing one on GitHub is enough to change
the site: the **Edit on GitHub** button beside every page opens the file it
was built from. A page begins with front matter:

```yaml
---
title: Getting Started
description: One sentence, shown under the title and in search results.
---
```

`docs/content/meta.json` lists the pages in sidebar order; a new page has to
be added there to appear. Links between pages are written the way GitHub
resolves them (`start.md`, `administration.md#gpus`) and rewritten to site
URLs at build time. Images live in `docs/content/assets`.

Previewing the site needs Node.js:

```bash
cd docs
npm install
npm run dev            # http://localhost:3000
npm run build          # static site in docs/out
npm run build:versions # every version in docs/out, as published
npm run check-links    # every link and anchor in docs/out must resolve
```

The published site carries every version: `npm run build:versions`, which is
what the Docs workflow uploads, builds one copy per release tag from the first
that shipped the site and one for `main`. The newest release is built as
`latest`, which its own version segment and the site root redirect to. The
sidebar's version dropdown switches between them. Every version is rendered by the current `docs/`
tooling over that version's own `docs/content`, so a fix to
the site reaches every version the next time it is published. The releases up
to 0.5.3 carried the Python server and a Server Reference generated from its
modules; their own `docs/scripts/generate-python-docs.mjs` generates it again
from their own tree, which takes `python3` and PyPI for `build:versions`.

One page is generated: **the Settings Reference** (`docs/content/settings.md`)
is rendered from the server's settings table, `DEFINITIONS` in
`crates/sealskin/src/settings.rs`, by the server's test
`settings::tests::the_settings_reference_is_the_tables`. It is committed so it
reads on GitHub; run `npm run generate:settings` in `docs/` (which runs that
test with the Rust toolchain) after changing a setting and commit the page.
The test fails when the page is stale, so `cargo test` in CI does too.

The site is served from the custom domain named in `docs/public/CNAME`
(`docs.sealskin.app`), so the workflow leaves `NEXT_PUBLIC_BASE_PATH` empty.
Without that file it would fall back to the GitHub Pages project path and set
the base path to `/sealskin`, which breaks every asset URL on the custom
domain. The domain configured in the repository's Pages settings must match
the file.
