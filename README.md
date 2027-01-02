[![Protected by Tracebit Community Edition](https://raw.githubusercontent.com/tracebit-com/tracebit-community-action/main/assets/badges/tracebit-badge.svg)](https://community.tracebit.com/supplychainattacks)

<p align="center">
  <img src="https://raw.githubusercontent.com/selkies-project/sealskin/main/assets/logo.svg" alt="SealSkin" width="160">
</p>

<h1 align="center">SealSkin</h1>

<p align="center">Part of <a href="https://www.linuxserver.io"><img src="https://raw.githubusercontent.com/selkies-project/sealskin/main/assets/linuxserver.svg" alt="LinuxServer.io" title="LinuxServer.io" width="182" align="middle"></a></p>

<p align="center"><strong>Your browser is your new computer.</strong><br>
Self-hosted browser isolation and remote application streaming.</p>

<p align="center"><a href="https://github.com/selkies-project/sealskin/actions/workflows/ci.yml"><img src="https://github.com/selkies-project/sealskin/actions/workflows/ci.yml/badge.svg" alt="CI"></a> <a href="https://codecov.io/gh/selkies-project/sealskin"><img src="https://codecov.io/gh/selkies-project/sealskin/graph/badge.svg" alt="Coverage"></a> <a href="https://github.com/selkies-project/sealskin/actions/workflows/prerelease.yml"><img src="https://github.com/selkies-project/sealskin/actions/workflows/prerelease.yml/badge.svg" alt="Pre-release"></a> <a href="https://github.com/selkies-project/sealskin/actions/workflows/docs.yml"><img src="https://github.com/selkies-project/sealskin/actions/workflows/docs.yml/badge.svg" alt="Docs"></a> <a href="https://github.com/selkies-project/sealskin/releases/latest"><img src="https://img.shields.io/github/v/release/selkies-project/sealskin?label=release" alt="Latest release"></a> <a href="https://opensource.org/licenses/MPL-2.0"><img src="https://img.shields.io/badge/License-MPL%202.0-brightgreen.svg" alt="License: MPL 2.0"></a> <a href="https://discord.com/invite/linuxserver"><img src="https://img.shields.io/discord/354974912613449730?logo=discord&label=Discord" alt="Discord"></a> <a href="https://deepwiki.com/selkies-project/sealskin"><img src="https://img.shields.io/badge/Ask-DeepWiki-blue" alt="Ask DeepWiki"></a> <a href="https://chromewebstore.google.com/detail/sealskin-isolation/lclgfmnljgacfdpmmmjmfpdelndbbfhk"><img src="https://img.shields.io/chrome-web-store/v/lclgfmnljgacfdpmmmjmfpdelndbbfhk?logo=googlechrome&logoColor=white&label=Chrome%20Web%20Store" alt="Chrome Web Store"></a> <a href="https://addons.mozilla.org/en-US/firefox/addon/sealskin-isolation/"><img src="https://img.shields.io/amo/v/sealskin-isolation?logo=firefox&logoColor=white&label=Firefox%20Add-on" alt="Firefox Add-on"></a> <a href="https://apps.apple.com/us/app/sealskin/id6758210210"><img src="https://img.shields.io/badge/App%20Store-iOS-black?logo=apple&logoColor=white" alt="App Store"></a> <a href="https://play.google.com/store/apps/details?id=io.linuxserver.sealskin"><img src="https://img.shields.io/badge/Google%20Play-Android-3DDC84?logo=googleplay&logoColor=white" alt="Google Play"></a> <a href="https://github.com/linuxserver/docker-sealskin"><img src="https://img.shields.io/docker/pulls/linuxserver/sealskin?logo=docker&logoColor=white&label=linuxserver%2Fsealskin" alt="Docker pulls"></a></p>

SealSkin runs desktop applications in isolated containers on a server you
control and streams them to any browser or phone. A browser extension turns
every link, file, download, and text selection into something you open
remotely instead of locally, so nothing from the web ever runs on the device
in front of you. With nothing installed, the server's own web app does the
same from any browser. It is built on [Selkies](https://github.com/selkies-project/selkies)
and the [LinuxServer.io](https://www.linuxserver.io) application images.

**[Read the documentation](https://docs.sealskin.app/)** or
visit **[sealskin.app](https://sealskin.app)**.

## Install

### Clients

| | |
| --- | --- |
| **Chrome, Edge, Brave**, and other Chromium browsers | [Chrome Web Store](https://chromewebstore.google.com/detail/sealskin-isolation/lclgfmnljgacfdpmmmjmfpdelndbbfhk) |
| **Firefox** | [Firefox Add-ons](https://addons.mozilla.org/en-US/firefox/addon/sealskin-isolation/) |
| **iPhone and iPad** | [App Store](https://apps.apple.com/us/app/sealskin/id6758210210) |
| **Android** | [Google Play](https://play.google.com/store/apps/details?id=io.linuxserver.sealskin) |
| **Any browser**, nothing to install | the web app at `https://<server>:8443/` |

Every [release](https://github.com/selkies-project/sealskin/releases) also
carries the extension zips, the APK, the IPA, and the server as a static
executable for Linux on x86_64 and ARM64.

### Server

The server ships as the
[linuxserver/sealskin](https://github.com/linuxserver/docker-sealskin)
container. The quickest path to a working server with a trusted certificate
is its installer, which needs Docker, a free [Duck DNS](https://www.duckdns.org/)
subdomain, and its token:

```bash
mkdir sealskin && cd sealskin
bash <(curl -sSL https://raw.githubusercontent.com/linuxserver/docker-sealskin/refs/heads/master/install.sh)
```

Then open `https://<server>:8443/` and sign in with the root key the server
wrote to `config/root_key`, or import the generated `config/admin.json` into
the extension or the app, and launch your first application. The
[Getting Started](https://docs.sealskin.app/start) guide
covers the installer, the plain `docker compose` alternative, certificates,
and the first sign-in.

On the web, the root key is the only sign-in the server handles itself.
Everyone else is authenticated externally, by an identity provider (OpenID
Connect or SAML) or a reverse proxy that signs users in, whose groups make
administrators and carry limits. Plan on one of those before inviting a
second person. [Signing in](https://docs.sealskin.app/signin)
and [Behind a reverse proxy](https://docs.sealskin.app/reverse-proxy)
show how, with tested configurations for Authelia, Authentik, Keycloak,
Pocket ID, VoidAuth, Tinyauth, oauth2-proxy, SWAG, Traefik, Nginx Proxy
Manager, and Caddy.

On Kubernetes, one manifest installs the server in any namespace you
administer, with no cluster-scoped objects, and every session runs as a pod
beside it ([Kubernetes](https://docs.sealskin.app/kubernetes)):

```bash
curl -LO https://raw.githubusercontent.com/selkies-project/sealskin/main/kubernetes/sealskin.yml
# set HOST_URL, and a ReadWriteMany class for the storage to use more than one node
kubectl apply -n <namespace> -f sealskin.yml
```

## What it does

* **Isolation.** Links, files, downloads, and searches open in a fresh
  container on the server. Cleanroom sessions leave nothing behind,
  and persistent home directories keep what you choose.
* **Any application.** Browsers, office suites, IDEs, media editors,
  emulators, and 3D tools from the app stores, or any Selkies-compatible image
  you add, with NVIDIA and DRI3 GPU acceleration.
* **Files stay on the server.** A file manager, chunked uploads, intercepted
  downloads, and password-protected public share links.
* **Collaboration rooms.** Launch any app into a room with chat, voice and
  video, gamepad slots, and hand-over of mouse and keyboard control.
* **Sign in with what you have.** The web app signs users in through OpenID
  Connect, SAML, or the reverse proxy in front of it, with groups that carry
  permissions, session and storage limits, and time allowances. The extension
  and the app sign in with an application key made on the web, or, on a single
  server, with a key file and an end-to-end encrypted API that needs no
  trusted certificate.
* **VPN exits.** Administrators import WireGuard or OpenVPN profiles, or join a
  Tailscale or Headscale mesh, and a user picks one at launch: a session on a
  provider's profile leaves through that tunnel and nothing else, on Docker and
  on Kubernetes.
* **One server or many.** Servers join into a cluster with shared users and
  applications and no master: pools of nodes, placement, GPU slots, and home
  directories that move between nodes.
* **One UI, served by the server.** The extension and the app are thin
  shells, and any browser can use the same pages as a web app. The launcher,
  dashboard, and admin panels ship with the server image, so UI updates never
  wait for a store review.

## Documentation

| | |
| --- | --- |
| [Getting Started](https://docs.sealskin.app/start) | Install the server, connect a client, launch an application. |
| [Signing in](https://docs.sealskin.app/signin) | The web sign-in, identity providers, groups and limits, reverse proxies. |
| [Behind a reverse proxy](https://docs.sealskin.app/reverse-proxy) | What a proxy in front needs, with guides for SWAG, Traefik, Nginx Proxy Manager, and Caddy. |
| [External authentication](https://docs.sealskin.app/reverse-proxy/sign-in) | Forward-auth and identity providers: Authelia, Authentik, Keycloak, Pocket ID, VoidAuth, Tinyauth, oauth2-proxy. |
| [Clusters](https://docs.sealskin.app/cluster) | Several servers as one: nodes, the shared store, pools, and a lab to try it. |
| [Object store](https://docs.sealskin.app/object-store) | The shared records of a cluster in an S3 bucket. |
| [VPN profiles](https://docs.sealskin.app/vpn) | Sessions through a provider's servers or into a mesh. |
| [Kubernetes](https://docs.sealskin.app/kubernetes) | Run the server in any namespace, with sessions as pods beside it. |
| [Podman](https://docs.sealskin.app/podman) | What differs on Podman, rootful or rootless, and on SteamOS. |
| [Registries and proxies](https://docs.sealskin.app/registries) | Private registries, mirrors, proxies, and certificate authorities. |
| [Usage](https://docs.sealskin.app/usage) | The launcher, context menus, sessions, storage, files, and rooms. |
| [Dashboards](https://docs.sealskin.app/dashboards) | Home pages with applications, links, and widgets. |
| [Administration](https://docs.sealskin.app/administration) | Users, groups, app stores, templates, the App Laboratory, GPUs. |
| [Configuration](https://docs.sealskin.app/configuration) | What lives in `/config` and `/storage`, keys, hand-editing the YAML. |
| [Settings Reference](https://docs.sealskin.app/settings) | Every environment variable the server reads. |
| [Architecture](https://docs.sealskin.app/architecture) | Control and data planes, encryption, the served UI, and the shells. |
| [HTTP API](https://docs.sealskin.app/api) | Every endpoint and how requests are wrapped. |
| [Development](https://docs.sealskin.app/development) | Running from source, building the client, the mobile shells, this site. |
| [Releasing](https://docs.sealskin.app/releasing) | Versioning, release notes, and the workflows. |
| [Troubleshooting](https://docs.sealskin.app/faq) | Certificates, Firefox, mobile, GPUs, and Docker. |

The pages live in [`docs/content`](docs/content) and can be edited on GitHub, and
the site is rebuilt on every push to `main`.

## Repository

```
VERSION              the one version number for server, UI, extension and app
assets/              the logo tile the README shows
crates/              the server (crates/sealskin), its YAML (crates/yaml), the policy catalog tool
client/              web UI source and build (dist/ui, dist/extension, dist/mobile)
browser_extension/   manifests, icons and packaging for the extension shell
mobile/              Capacitor project for the iOS and Android shells
kubernetes/          manifest for running the server in a Kubernetes namespace
vpn/                 the VPN gateway image sessions leave through
docs/                the documentation site
release-notes/       one file per stable release
```

```bash
cd client && npm install && npm run build   # served UI + extension + mobile web dir
cargo test --workspace                      # the server's tests, from the repository root
cd docs && npm install && npm run dev       # documentation at http://localhost:3000
```

## Community

* [Issues](https://github.com/selkies-project/sealskin/issues) for bugs and feature requests
* [LinuxServer.io Discord](https://discord.com/invite/linuxserver) for questions and support
* [linuxserver/sealskin-apps](https://github.com/linuxserver/sealskin-apps), the default application catalogue

SealSkin is licensed under the [Mozilla Public License 2.0](LICENSE). The
privacy policy for the published clients is [PRIVACY.md](PRIVACY.md).
