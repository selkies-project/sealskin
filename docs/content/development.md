---
title: Development
description: Running the server from source, building the client, loading the extension, the mobile shells, tests, conventions, and this documentation site.
---

## Repository layout

```
VERSION              the one version number: server, UI, extension, app
server/              Python API server, Caddy template, tests, wheel packaging
client/              web UI source and the esbuild pipeline (dist/ui, dist/extension, dist/mobile)
browser_extension/   manifests, icons and the zip script for the extension shell
mobile/              Capacitor project for the iOS and Android shells
kubernetes/          the manifest that installs the server in a namespace
vpn/                 the VPN gateway image, and its tests against real servers
tests/parity/        the recorded scenarios a server is held to over its sockets, and their runner
docs/                this site (Fumadocs) with the pages under docs/content
release-notes/       one Markdown file per stable release
.github/workflows/   CI, Pre-release, Release, Mobile, Mobile Unsigned Validation and Docs
```

The server is a FastAPI application; the client is TypeScript (`client/src`),
bundled by esbuild (`client/build.ts`) with no framework; the shells are the same sources
packaged for Chrome, Firefox, and Capacitor.

## Prerequisites

* Python 3.11 or newer (3.13 in CI)
* Node.js 22.18 or newer, which runs the client's build and tests as the TypeScript they are
* Caddy on the `PATH` (the server starts it as a child process)
* Docker, with your user able to reach `/var/run/docker.sock`
* For the Rust server: a Rust toolchain, a C compiler, CMake, and NASM (libjpeg-turbo, the JPEG
  codec Pillow decodes with, is built from its source with its SIMD code)
* For the mobile shells: Android Studio with a JDK 21, or Xcode

## The server

```bash
cd server
python -m venv .venv && . .venv/bin/activate
pip install -r requirements.txt ruff pytest pytest-asyncio
ruff check .
pytest
```

The tests redirect every path setting into a temporary directory and never
touch Docker, so they run anywhere.

CI runs them from the repository root with `--cov=server/app --cov-report=xml --junitxml=junit.xml` and uploads the
coverage and the results of the server's and the client's tests to Codecov.

### Running it locally

The defaults assume the container's `/config` and `/storage`. To run on a
workstation, point the paths at a scratch directory and supply the two key
files the server refuses to start without:

```bash
mkdir -p ~/sealskin-dev/config/ssl ~/sealskin-dev/storage
cd ~/sealskin-dev/config/ssl
openssl genpkey -algorithm RSA -out server_key.pem -pkeyopt rsa_keygen_bits:4096
openssl req -new -x509 -days 365 -nodes -out proxy_cert.pem -keyout proxy_key.pem -subj "/CN=localhost"
```

Then, from `server/` with the venv active:

```bash
export SEALSKIN_SERVER_PRIVATE_KEY_PATH=~/sealskin-dev/config/ssl/server_key.pem
export SEALSKIN_PROXY_CERT_PATH=~/sealskin-dev/config/ssl/proxy_cert.pem
export SEALSKIN_PROXY_KEY_PATH=~/sealskin-dev/config/ssl/proxy_key.pem
export SEALSKIN_CADDYFILE_PATH=~/sealskin-dev/config/Caddyfile
export SEALSKIN_INSTALLED_APPS_PATH=~/sealskin-dev/config/installed_apps.yml
export SEALSKIN_APP_STORES_PATH=~/sealskin-dev/config/app_stores.yml
export SEALSKIN_APP_TEMPLATES_PATH=~/sealskin-dev/config/app_templates
export SEALSKIN_KEYS_BASE_PATH=~/sealskin-dev/config/keys
export SEALSKIN_GROUPS_BASE_PATH=~/sealskin-dev/config/groups
export SEALSKIN_SESSIONS_DB_PATH=~/sealskin-dev/config/sessions.yml
export SEALSKIN_PUBLIC_SHARES_METADATA_PATH=~/sealskin-dev/config/public_shares.yml
export SEALSKIN_AUTOSTART_CACHE_PATH=~/sealskin-dev/config/autostart_cache
export SEALSKIN_APP_STORE_CACHE_PATH=~/sealskin-dev/config/app_stores_cache
export SEALSKIN_STORAGE_PATH=~/sealskin-dev/storage
export SEALSKIN_UPLOAD_DIR=~/sealskin-dev/storage/uploads
export SEALSKIN_PUBLIC_STORAGE_PATH=~/sealskin-dev/storage/public
export SEALSKIN_HOME_TEMPLATES_PATH=~/sealskin-dev/storage/home_templates
export SEALSKIN_APP_ICONS_PATH=~/sealskin-dev/storage/app_icons
export SEALSKIN_CLUSTER_PATH=~/sealskin-dev/config/cluster
export SEALSKIN_NODE_STATE_PATH=~/sealskin-dev/config/node
export SEALSKIN_SSO_KEYS_PATH=~/sealskin-dev/config/sso_keys.yml
export SEALSKIN_ROOT_KEY_PATH=~/sealskin-dev/config/root_key
export SEALSKIN_SHARED_FILES_PATH=~/sealskin-dev/storage/shared_store
export HOST_URL=localhost
python main.py          # or: python -m app
```

The same works from the release wheel: `pip install
sealskin_server-<VERSION>-py3-none-any.whl` installs the `sealskin-server`
command with the built UI, the Caddyfile template, and all dependencies
inside the package, so only the environment above and the key files are
needed.

The Rust server takes the same environment: run `target/release/sealskin`
after `cargo build --release -p sealskin` from the repository root, which
serves `client/dist/ui` and reads `server/app/template_schema.yml` from the
checkout, or `sealskin` from the folder of a release's
`sealskin-server-v<VERSION>-linux-<arch>.tar.gz`, which reads them from beside
itself.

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

`tests/parity` holds what a server answers, recorded from this one, so that
another implementation of it can be held to the same answers. It starts the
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
npm run parity:record -- shares       # record them again from the server under test
```

It needs Node 26, whose WebCrypto has the ML-KEM-768 the hybrid handshake
uses, and the server's Python (`SEALSKIN_TEST_PYTHON`, else `python3` on the
`PATH`); `SEALSKIN_TEST_SERVER` names another executable to hold to the
recordings in place of this tree's server. `npm run parity:rust` builds the
Rust server of `crates/sealskin` and holds it to the scenarios it declares in
`crates/sealskin/parity.json`, each whole or its leading steps, the rest
skipped; a declared step that differs fails the run, so a step is declared in
the commit that makes it pass.

The Rust server checks a SAML Response and a logout by form with its own XML
signature verifier (`crates/sealskin/src/sso/xmldsig.rs`), held case by case
to what signxml and lxml decide in the Python server.
`crates/sealskin/tests/fixtures/write_saml.py`, run with the server's Python,
writes that record: canonical forms of hand-written and random documents under
the six canonicalization methods, base64 texts, and signed Responses and
logout requests (Keycloak, Okta and Azure AD shapes, every signature and digest
method, key info, schema breaks, and the signature wrapping corpus; ML-DSA under
a `SignatureContext` in a file of its own), each with Python's verdict, the
bytes it signs, and `xmlsec1`'s verdict where `xmlsec1` is on the `PATH`
(conda-forge's `xmlsec`, for this only); naming a fixture writes only that one.
`cargo test` reads them without Python. `cargo +nightly fuzz run xmldsig` in
`crates/sealskin/fuzz` fuzzes the parser, the canonicalizer, and the verifier
from the seeds under `fuzz/seeds`, and `cargo bench -p sealskin --bench
xmldsig` times a check beside `tests/fixtures/time_saml.py`'s timing of the
Python server's. In CI, ClusterFuzzLite (`fuzz.yml`, `.clusterfuzzlite/`)
fuzzes the changed code of a pull request that touches them for five minutes
and every target for an hour a day, and CodSpeed (`codspeed.yml`) counts the
benchmark's instructions under `cargo codspeed` beside the Python ones.

A scenario is a JSON file under `tests/parity/scenarios`: ordered steps, each
a request and the answer recorded for it, with `${name}` for a value an
earlier step captured and `<<kind>>` for one no run repeats. Recording runs a
scenario twice on servers of their own and keeps what both answered, so a
recording never holds an id, a time, or a key of one run. A change to what a
route answers is recorded again in the commit that makes it, and the
recording's diff is the change to the contract.

`tests/parity/routes.json` lists the server's routes
(`python server/scripts/dump_routes.py` writes it, and
`server/tests/test_parity_routes.py` fails when it is stale). A route is
driven by a scenario or named in `tests/parity/undriven.json` with the reason
it cannot be here; the run fails on a route in neither.

### In a container, and as a cluster

The released image brings Caddy and the init scripts; a wheel built from a
checkout lays the server and the served UI over it, so a change can be run
the way it ships. From the repository root, with the UI built:

```dockerfile
FROM lscr.io/linuxserver/sealskin:latest
COPY server/dist/*.whl /tmp/
RUN apk add --no-cache --virtual=build-dependencies py3-pip && \
    pip3 uninstall -y --break-system-packages sealskin-server && \
    pip3 install --break-system-packages /tmp/*.whl && \
    apk del --purge build-dependencies && rm -rf /tmp/*.whl
```

(`cp -r client/dist/ui server/app/ui && cp VERSION server/app/VERSION &&
python -m build --wheel server/` makes the wheel, as the release workflow
does.) That replaces the Python server, which the image runs with
`SEALSKIN_SERVER=python`; the Rust server it runs by default is
`/app/sealskin/sealskin`, which a static build from the checkout replaces
(`docker run --rm -v "$PWD:/src" -w /src rust:alpine sh -c 'apk add musl-dev
cmake make nasm && cargo build --release -p sealskin'`, as `server-binaries.yml` builds it,
then `COPY target/release/sealskin /app/sealskin/sealskin` over the image). A change to what nodes say to each other is tried as a
[cluster](cluster.md#a-lab-on-one-machine), with two nodes at least.

### The VPN gateway image

`vpn/` is the image of the [VPN](vpn.md) gateway, hub and spoke. Its tests
run it as the server does, against real servers, on a Linux host with
Docker, `/dev/net/tun` and the kernel's WireGuard:

```bash
docker build -t sealskin-vpn:test vpn
vpn/tests/image.sh sealskin-vpn:test
# kind and kubectl on the PATH, the server's requirements in PYTHON (python3)
vpn/tests/kind.sh sealskin-vpn:test ghcr.io/selkies-project/sealskin-vpn:0.5.3
```

A gateway connects to an OpenVPN 2.6 and an OpenVPN 2.7 server and serves a
session behind it, and a hub carries spokes over WireGuard, with a preshared
key and without one. On a kind cluster, the server's own code, signed in as
the service account `kubernetes/sealskin.yml` grants, starts hubs of the
image and of the release before it, adds spokes over `pods/exec` with their
preshared keys, and starts a deleted hub again (`test_vpn_kind.py`, which
skips anywhere else). The VPN gateway image workflow runs both on every
change to `vpn/` or to the server's code that runs the image on Kubernetes,
and publishes the image only once they pass: as `main` and `main-<commit>`
from every push to `main`, the image to name in `SEALSKIN_VPN_IMAGE` when
trying a server built from `main`, and as `<version>` and `latest` from the
push that brings a new version alone (`vpn/tags.sh`, tested by
`server/tests/test_vpn_image_tags.py`). `server/tests/test_vpn_entrypoint.py`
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
* `src/shell/background.js` is always bundled for the extension and mobile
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
from the same source files: the build scans the HTML pages and JavaScript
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
code signing disabled. It uploads only the three dependency resolution text
files as `mobile-resolutions-<commit>`. Select **refresh_dependencies** when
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
the packaging scripts (artifact names, Android `versionCode`), by
`server/app/version.py` (the API and `/api/ui/version`), and by the wheel
build. [Releasing](releasing.md) explains how a version becomes a release.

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

Previewing the site needs Node.js and, for the Server Reference, `python3`:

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
tooling over that version's own `docs/content` and server source, so a fix to
the site reaches every version the next time it is published.

Two parts of the site are generated:

* **The Server Reference** is rendered from the docstrings of `server/app`
  by [fumadocs-python](https://fumadocs.dev/docs/integrations/python). It is
  never committed: `docs/content/reference` is gitignored, and `npm run dev`
  and `npm run build` regenerate it, so the published site always matches
  the code that built it. `npm run generate:api` regenerates it on its own.
  The generator bootstraps a private Python venv in `docs/.venv-docs` on
  first use; delete that directory to rebuild it.
* **The Settings Reference** (`docs/content/settings.md`) is rendered from
  `SETTING_DEFINITIONS` by `docs/scripts/generate-settings-doc.py`. Unlike
  the reference it is committed so it reads on GitHub; run
  `npm run generate:settings` after changing a setting and commit the page.
  The Docs workflow runs the script with `--check` and fails when the page
  is stale.

The site is served from the custom domain named in `docs/public/CNAME`
(`docs.sealskin.app`), so the workflow leaves `NEXT_PUBLIC_BASE_PATH` empty.
Without that file it would fall back to the GitHub Pages project path and set
the base path to `/sealskin`, which breaks every asset URL on the custom
domain. The domain configured in the repository's Pages settings must match
the file.
