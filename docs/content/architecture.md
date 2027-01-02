---
title: Architecture
description: The control and data planes, the encryption and authentication model, how a launch works, the served UI and the thin shells, and the persistence model.
---

## Components

A SealSkin installation is one server container and any number of clients.

```
 browser extension / mobile app                      server container (sealskin)
 ┌──────────────────────────────┐                   ┌─────────────────────────────────┐
 │ shell: connect page, host,   │  E2EE + JWT       │  Caddy  :8443  (data plane)     │
 │ background (keys, E2EE, JWT) │ ───────────────►  │   /ui/*, /api/*  ─► API         │
 │                              │                   │   /<session>/*   ─► forward_auth│
 │ iframe: UI served by server  │ ◄───────────────  │                     then proxy  │
 │  launcher, files, options    │  streamed session │   /room/*, /public/*            │
 └──────────────────────────────┘                   │                                 │
                                                    │  API    :8000 (control plane)   │
                                                    │   handshake, launch, admin, ... │
                                                    │   Docker API ─► session         │
                                                    │                 containers      │
                                                    └─────────────────────────────────┘
```

* **The API server** (`sealskin`, the server in `crates/sealskin`) is the
  control plane: handshake, authentication, launching, sessions, files,
  shares, the collaboration WebSocket, and everything administrative. It
  listens on the API port (`8000`) over plain HTTP.
* **Caddy** is the data plane. It listens on the session port (`8443`) with
  the proxy certificate, forwards the API and the served UI to the API
  server, and reverse-proxies every session path to the right container
  after asking the API server whether the request may pass. It is the
  server's child process; one that outlives a killed server is ended at the
  next start.
* **Session containers** are Selkies-based application images started
  through the Docker socket on the server's network, or as pods in the
  server's namespace on [Kubernetes](kubernetes.md). They are never published
  on a host port; clients reach them through Caddy alone. With
  `SEALSKIN_SESSION_SUBNETS` set, each session gets an internal network of its
  own that the server's container joins: no session shares a network segment
  with another, so none can read or spoof another's traffic, and the rest of
  this is about that. What a session reached on the
  server's Docker network (its containers by name and address, over any IP
  protocol, and their UDP broadcast and multicast, mDNS and SSDP among it)
  it reaches through the node's **router**, the VPN gateway image run as
  `router` on the server's network and on every session's, and the server's
  network reaches it back the same way: its containers find a session's
  services by mDNS and SSDP and connect to them, through a route the host
  holds to the sessions' range by the router.
* **Clients** hold the user's private key and the server's public key,
  perform the handshake, sign tokens, and frame the web UI the server
  serves.

Both ports carry the same API. Caddy forwards `/api/*` on the session port
to the API server, so a client normally only needs `8443`; the API port is
published separately for the Chrome self-signed-certificate fallback, where
the extension talks plain HTTP to `8000` until the certificate has been
accepted. Even over plain HTTP the API payloads are encrypted end to end;
the served pages themselves are not, so the extension shows a notice above a
page framed over plain HTTP, and once a server has answered over HTTPS it
does not fall back to `8000` without asking. Chrome takes a certificate the
user accepted for the requests of pages alone, so where it refuses the
extension's service worker, an open page of the extension makes the request
for it. The Firefox extension keeps to HTTPS and never falls back.

## Two lanes

The API is one set of routes that two kinds of client reach differently.

**The plain lane** carries the web sign-in and the calls nodes make to each
other. Requests and answers are JSON as it is, protected by TLS, and only on
a request that came through the node's own proxy: Caddy adds a secret to
everything it passes on, which a request made to the API port directly cannot
carry. The web app's requests authenticate by the cookie of a sign-in
(`sso`), a companion app's by the application key it sends as a bearer
with the name it gives itself (`application_keys`), a proxy's by the
header a trusted address sets, a node's by a signature of its server key.
A key is not ambient, so its requests skip the origin check that follows,
and a key cannot manage keys. The apps use the same pages and API under
`/companion/`, which Caddy strips and marks: there a key is the one
credential taken and the sign-in and handshake routes answer 404, so a
reverse proxy in front can pass the path unguarded.
A cookie travels with any request the browser
makes to the origin, so each of these routes also asks the browser's own
account of where the request came from (`Sec-Fetch-Site`, else `Origin`) and
refuses anything but the web app's pages. With session isolation a web
sign-in's session is served on an origin of its own (`session_domain`), or on
the one all sessions share (`session_host`), so the
web client its image carries, the image publisher's code, never runs on the
origin that holds the cookie. Without it, the default, the page is the
server's own copy of that client (`webclient`), never the container's,
and its script runs on the web app's origin.

**The encrypted lane** is the key-file clients', described next. The
browser extension and the mobile app take the plain lane instead when they
hold an application key, and the encrypted lane with a key file. A request
that names a crypto session takes it; a request to the API port always does.

## Encryption and authentication

**Handshake.** A client starts a crypto session with two unauthenticated
calls. `POST /api/handshake/initiate` returns a nonce and its RSA-PSS
signature, which the client verifies with the stored server public key, so a
server that does not hold the private key is rejected before anything is
sent. The session's AES-256-GCM key is then agreed in one of two versions
(`crates/sealskin/src/e2ee.rs`):

* **Version 2.** The client opens the initiate with 32 random bytes and the
  key encapsulation mechanisms it can use, ML-KEM-768 where the browser's
  WebCrypto has it. The signed nonce binds that opening, the server's own
  random, a handshake id, what the server took, and the hash of an
  ML-KEM-768 key made for this handshake alone, which comes beside it. The
  client wraps a 32-byte secret with RSA-OAEP, encapsulates a second to the
  ML-KEM key, and sends both to `POST /api/handshake/exchange`. Both ends
  derive the session key with HKDF-SHA256 over the two secrets, salted with
  the hash of a transcript of the whole exchange, and the server answers with
  a confirmation the client checks before it uses the session. A recording
  of the session opens only to someone who breaks both RSA and ML-KEM-768. The
  ML-KEM is the browser's own, which the client asks WebCrypto to prove it has
  before offering it, and the client carries no implementation of its own: a
  browser without ML-KEM-768 (Safari and iOS, Chrome on Android, Firefox unless
  its `dom.webcrypto.encapsulation.enabled` preference is on) takes version 2
  over RSA alone, and takes ML-KEM from the day its WebCrypto has it.
* **Version 1.** The client wraps an AES-256 key of its own with RSA-OAEP and
  sends it; that key is the session's. Older clients keep using it. A
  version 2 client takes it only from a server whose nonce does not carry
  version 2's mark, and never from a server it has completed version 2 with
  (it remembers the server's key) nor from one its key file says
  `"e2ee": 2` for, so a replay of an old signature cannot bring it back to
  RSA alone. The client refuses such an answer on a panel of its own, and
  importing a key file for the server again makes it forget the server's
  key: from then on the file's `e2ee` says what it takes.

Session keys live in server memory and are dropped after a day of inactivity
(`SEALSKIN_CRYPTO_SESSION_TTL_SECONDS`); a version 2 handshake's ML-KEM key
lives there for a minute at most and serves one exchange.

**Encrypted routes.** On this lane every endpoint but the handshake and the
public ones is served through the `sealed` layer of `api.rs`. Requests carry
the crypto session id in `X-Session-ID` and a body of the form
`{"iv": ..., "ciphertext": ...}` (base64, AES-GCM). The response body is
wrapped the same way. A JSON response for a request without
a valid crypto session is refused rather than sent in the clear. Non-JSON
responses (the served UI, file downloads, redirects) pass through untouched.

**Idempotency.** A non-GET request with an `X-Idempotency-Key` header is
executed at most once per crypto session, or, on the plain lane, per
credential, for ten minutes. A retry after a network failure, for example
while a container was being created, receives the stored result; a retry that
arrives while the first attempt is still running waits for it. A refusal or a
server error is not kept: the retry runs again.

**Users.** A key-file client authenticates with a JWT (`RS256`) it signs with
its private key and sends as `Authorization: Bearer`. The `sub` claim names the
user, `exp` is required, and one minute of clock skew is tolerated. The
server verifies the signature against the public key stored for that user
and refuses inactive accounts. The token travels outside the encrypted
envelope, in cleartext on the plain HTTP API port, so its `sid` claim names
the crypto session it was signed for, and the server takes it only with that
`X-Session-ID`: a token read off the wire is no use with a session its reader
made. A token naming no session is taken only over the node's own TLS proxy.
A key-file client has no password and no session on the server to steal; the
private key never leaves the client, and on the extension it never leaves the
background script.

**Sessions.** A launch returns a URL with a one-time `access_token`. Opening
`https://<server>:8443/<session id>/?access_token=...` hits the API server,
which sets an `HttpOnly`, `Secure` cookie scoped to `/<session id>` and
redirects to the clean URL. From then on Caddy's `forward_auth` sends every
request under that path to `/internal/resolve_session/<id>` on the API port,
which takes it only with Caddy's secret; the handler checks the cookie (or,
for rooms, a collaboration token), and answers with the container's address and the HTTP basic-auth
credentials the container was started with, which Caddy injects upstream,
and, for a session whose web client the node exported, the directory of
that client: Caddy then serves the client's files itself, answers the
session's manifest and icon from the API, and sends the container only what
is under `/<session id>/api/` and `/<session id>/pelorus/`, with none of the
browser's cookies but Selkies' own token, and with a content security policy
that lets nothing it answers run as a page. `/internal/*` is refused on the public
listener. Other origins get CORS
answers without `Access-Control-Allow-Credentials`, so no page elsewhere can
read what the cookie authenticates.

**Shares.** Public share passwords are stored as salted scrypt hashes. A
correct password yields a one-time download token, which stops working when
the share expires; the file itself is served from a directory that holds
copies, never from the user's home. Five wrong passwords within a minute
close a share's form with 429 until the oldest ages out, which bounds both
guessing and the scrypt work it costs the server.

## A launch, step by step

1. The client sends `POST /api/launch/simple`, `/url`, `/file`, or
   `/file_path` with the app, storage choice, language, time zone, GPU, and
   mode flags. For `/file`, the file was first uploaded in chunks to
   `/api/upload/*` under the user's own upload directory.
2. The server resolves the installed app (store entry merged with
   overrides), checks the user may see it, and decides the storage: the home
   directory the request names, a meta-app's own, made from its template, or
   a fresh ephemeral directory. For **Auto** the client names `auto-<app>`,
   which it makes first. Every persistent session also gets the user's
   shared files directory mounted at `Desktop/files`.
3. It builds the launch spec: the session environment (`SUBFOLDER`, `PUID`,
   `PGID`, `TZ`, the per-session basic-auth credentials, `PIXELFLUX_WAYLAND`,
   `LC_ALL`), the template's variables, the request's `SEALSKIN_URL` or
   `SEALSKIN_FILE`, the app's environment overrides, the GPU device, the
   volumes, and Docker run options merged from the store entry and the
   template's `DOCKER_*` settings, with the PodTemplate its
   `KUBERNETES_POD_TEMPLATE` names and the overlay its
   `KUBERNETES_POD_OVERLAY` holds on Kubernetes. If the app has an autostart script, it is
   written into the home directory as the `openbox` or `labwc` autostart.
4. The provider starts the instance: the Docker provider pulls the image if
   needed and runs the container on the server's network. Where
   `session_subnets` names a range, it first makes the session's own internal
   network (a `/27` of that range: a macvlan one on a dummy link, so the session's routed
   packets cross no host bridge whose `br_netfilter` would drop them, and the
   host holds no address on it), which the node's router joins
   at `.2` and the server's container joins with forwarding off there, and
   runs the container (removed on exit) on it with the router as its default
   route, which the reconcile pass sets again for a container that was started
   again. The router, the gateway image run as `router` on the server's
   network and every session's, forwards a session's traffic out to the
   server's network and beyond, masqueraded, never from one session's network
   to another's, and answers the session's names as Docker does on the
   server's network, refusing another session's address. Docker's resolver
   passes them on to it; where it does not (Docker 23.0 from 23.0.11, 25.0
   from 25.0.5, and 26 before 26.1.3 ask no server for a container on an
   internal network), the session's `/etc/resolv.conf` names the router. Its relay
   (`sealskin-relay`) carries UDP broadcast and multicast between each
   session's network and the server's, following the groups IGMP reports
   join: a session's datagrams, its answers and announcements included, out to
   the server's network alone from the router's address, with their replies
   proxied back; the server network's into every session, with the unicast
   answers of a session's mDNS and LLMNR responders proxied back to the
   querier, and none coming in that names a session's address, so no session
   hears another's. The host holds a route to `session_subnets` through the
   router (set by the image run once as `hostroute` on the host's network,
   and removed with the router, after a crash on the next start; left out on
   an engine that may not set it, as rootless Docker with a network namespace
   apart from the host's), and the
   router lets the server network's containers open connections to the
   sessions, never one session's network another's. A session whose template names DNS servers
   (`DOCKER_DNS`) asks a resolver of its own instead, the same image run as
   `resolver` on the server's network with those servers, which answers the
   server network's names and asks them the rest, as Docker's resolver did
   for the session there. A session on a VPN profile gets an internal network
   of its own in `vpn_subnets` that its gateway joins instead. A template's
   own network mode and the host's network are kept as they are, and a server
   on the host (not a container) keeps its sessions on its network, since it
   holds no address on an internal network to reach them; so do Podman and an
   engine that refuses a macvlan network, whose session networks would be
   bridges the host routes to itself, cutting the server network's other
   containers off the sessions. Sessions are isolated only where all of it
   holds, and the log warns where they were asked to be and are not. The networks go
   with the session's last container, and the reconcile pass joins the server
   and the router to the networks of running sessions again after a restart
   (the router also after its image changes), removes those no running
   container uses, and the router with the last of them. Docker starts the
   router and the resolvers again only until they are up: started as Docker
   starts, beside the server's container, one could be given the address a
   compose file fixes for the server, which then does not start. The server
   looks every two seconds while sessions run, and starts one that ended.
   A program on the host that takes down links it does not know, as TrueNAS
   does when its network settings are saved, cuts off the sessions whose
   networks hang off them: the pass asks each session for an answer, and
   raises the link of one that gives none, with a line in the log;
   the Kubernetes provider creates a pod and waits for it to be scheduled and
   pull its image. Either then polls it over HTTP with the session
   credentials until it answers, up to a minute.
5. The session is recorded in `sessions.yml`, with the session limits the
   app's template sets, and the one-time URL returned.
   Rooms get a controller token and invite tokens as well, and the container
   is told the initial token table.

Stopping reverses it: containers are stopped, ephemeral directories deleted,
the record removed, and room participants notified. The server does the same
for a session whose container ended on its own, which it checks every 30
seconds, and removes containers it labelled that no session references.

## Served UI and thin shells

The launcher, options and admin dashboard, file manager, upload page, and
collaboration room are one web application built from `client/` and served by
the API server under `/ui/`, the web app's own page at `/`. The browser
extension and the mobile app bundle only what cannot be served:

* the **connection page**, the one page that works with no server,
* the **background script**: context menus, download interception, the
  handshake and encrypted fetch, JWT signing, the session-to-tab map, and
  Chrome's streaming download handler,
* the **host page**, which frames the served UI and relays its requests to
  the background,
* the **translations** of these pages.

The [web app](#web-app) is a third shell that the server serves itself, so it
needs no store at all.

Updating the server image therefore updates the UI everywhere; a store
release is needed only when the manifest, the native plugins, or the bridge
protocol change. A file whose name, or whose vendored package's directory,
carries the build's content hash is cached for a year; everything else, the
pages that name those files included, is served with `Cache-Control: no-cache`,
so browsers pick up a new UI on the next load.

### Host states

The host page owns one iframe and cycles through these states:

1. **No configuration**: the bundled connection page is framed.
2. **Configured**: the host asks the background for the served UI base
   (`https://<server>:<session port>` first, then the `http://<server>:<api
   port>` fallback), points the iframe at `<base>/ui/<page>.html` and waits
   for the page's `hello`. A page framed over plain HTTP has a notice above
   it with **Open server**. For a server that has answered over HTTPS before,
   the fallback waits for the user: a **Secure connection failed** panel
   offers **Open server**, **Retry**, and **Continue without TLS** (for the
   rest of the browser session).
3. **No `hello` within eight seconds**, or the manifest fetch failed: the
   unreachable panel, with **Retry**, **Open server** (opens the web app at `<base>/` in
   a top-level tab so a self-signed certificate can be accepted), and
   **Change connection**.
4. **The E2EE handshake refused the server's answer**, an older handshake
   than the client takes from it or one that fails a check: a panel that
   says so, names the likely causes (a server rolled back to an older
   release, a new server key, or tampering on the way), and offers
   **Change connection**, where importing the server's current key file
   takes it back, and **Retry**. It gives no certificate advice and no
   **Open server**: the server answered, and its answer is the problem. A
   refusal under a served page takes the frame over the same way.
5. **The server refused the application key**: **Sign in on the web to
   continue** for a dormant key, and **This key no longer signs you in** for
   one refused for any other reason.

If the page's bridge version differs from the shell's, the host shows an
**Update required** panel instead of a broken UI.

### The bridge

Served pages never call `chrome.*`. They send `postMessage` requests to the
host, `{sealskin: 1, id, type, payload}`, and receive `{sealskin: 1, id, ok,
data}` or an error. The host accepts only messages from its own iframe whose
origin matches the base it loaded; the page accepts only replies from its
parent, and only when that parent is a shell: an extension page, the mobile
app's `capacitor://localhost` (iOS) or `https://localhost` (Android), or the web
app on the page's own origin. Structured
clone carries `File` and `Blob` objects. The private key
never crosses the bridge: signing and encryption stay in the background.

| Request | Payload | Reply | Notes |
| --- | --- | --- | --- |
| `hello` | `{bridge, uiVersion}` | shell, platform, shell version, locale, capabilities, connection config | The first message; the host treats it as the ready signal. |
| `secureFetch` | `{url, options}` | decrypted JSON | The host adds the JWT, encrypts the body, and decrypts the response. |
| `getContext` | | pending launch context or `null` | Clears it. `{action: 'url' \| 'file' \| 'search' \| 'server-file', targetUrl?, filename?, selectionText?, file?}`. |
| `setContext` | `{context, openPopup}` | | Used by the files and upload pages. |
| `fetchBlob` | `{url}` | `Blob` | Fetched with extension privileges; link targets and media. |
| `hold` | `{held}` | once the page may be left, or let go | The page is sending a file: the host asks the user before it turns the frame, and waits for `{held: false}`. |
| `openSession` / `focusSession` / `closeSession` | session | | Open, focus, or close the tracked tab; close also deletes the session. If the extension's popup closed during a launch, the background opens the session. |
| `leaving` | `{leaving}` | | Web app: the page is about to take the tab to a session, or gave up. |
| `reserveTab` | `{reserve, launch?}` | | Web app: opens a blank tab during the **Launch** click for `openSession` to fill, or closes it when the launch fails. |
| `checkSessionOrigin` | | | Web app: asked before a launch with session isolation. Fails with `noSessionOrigin` when this browser reaches no name sessions open on. |
| `openPage` | `{page, params?}` | | `popup`, `home`, `options`, `files`, `upload`, `connect`. |
| `openExternal` | `{url}` | | New tab or Custom Tab. |
| `downloadFile` | `{home, path, filename}` | | Chrome only (`capabilities.streamDownload`): the service worker streams the file. |
| `saveBlob` | `{blob, filename}` | | Mobile only (`capabilities.nativeFileOpen`). |
| `scanCode` | `{instructions}` | `{text}` | Mobile only (`capabilities.scanCode`), and only from the connection page: the camera reads a QR code. |
| `storageGet` / `storageSet` / `storageRemove` | keys | | Limited to the launch profiles and the home page's layout; the pending connection config only while the connection page is framed. |
| `updateConfig` | `{searchEngineUrl?, userSettings?}` | | Only these fields; keys and the server address belong to the connection page. |
| `close` | | | Closes the popup; a no-op on mobile. |
| `saveConfig` / `getConnectConfig` / `clearConfig` | | | Honoured only while the bundled connection page is framed. |

`File` contexts are parked in IndexedDB inside the shell origin so that
Chrome's JSON-only service worker messaging never has to carry them.

### Mobile

The Capacitor app's `index.html` is the host. It installs a small `chrome.*`
polyfill (`chrome.storage.local` over `localStorage`, `chrome.tabs.create`
over the Browser plugin, `chrome.action.openPopup` setting the iframe) and
runs the same background script as the extension in the outer window.
Native file opening, the QR code scanner, and the back button stay outside
the iframe. The WebView requires a trusted certificate.

### Web app

The web app at `/` (`client/src/ui/index.html` and `app.ts`) is a host: like the
mobile app it installs the `chrome.*` polyfill and runs the background script
in the page, and frames the served pages. It talks only to the server that
serves it, and only on the plain lane: its `secureFetch` is a same-origin
`fetch` that carries the sign-in's cookie, with no handshake, key, or token.
It draws the sign-in panel itself (the provider buttons `/api/auth/config`
offers and the root key field), exchanges the grant a finished provider
flow leaves in the URL fragment, and shows the panel again whenever a call
answers 401. Where a reverse proxy signed the user in, there is no panel:
the web app reloads when the proxy's sign-in runs out, so the proxy sends
the browser to its own page, and `/#root` asks for the root key
regardless.

The host draws the frame around the pages: the rail of destinations and the
signed-in user. Its launcher is `home.html`, a full page, where the extension
and the mobile app frame `popup.html`.

A launch names itself (`launch_id`) and reserves its tab at the click on
`launching.html`, a page of the web app's own origin that asks
`/api/launch/progress/<id>` what stage the launch is at (`running`),
shows it, and navigates itself to the session when it is ready. The tab is
never navigated by the page that opened it, so nothing depends on keeping a
handle to it.

A session opens at `/<id>/` on the web app's origin (see
[Session origins](configuration.md#session-origins)). With session
isolation it opens on an origin of its own instead: the shells probe a
random `<id>.<session domain>`, `<id>.<server name>`, and `<id>.<parent
name>`, and open the session under the first that answers, and the server
refuses the session anywhere else (`on_session_origin`). Caddy refuses other
origins' requests and WebSockets on a session path, so sessions on sibling
origins, which are same-site, cannot reach one another, and the API refuses
a cookie's request that the browser does not mark as the web app's own.

* **Isolation.** The page is sent with `Cross-Origin-Opener-Policy:
  same-origin-allow-popups` and `frame-ancestors 'none'`, so a session page
  that opens or frames it gets no handle on it. The page opens every session
  tab itself (a `reserveTab` at the click, since a tab opened when a long
  launch ends is blocked as a popup), clears its `opener`, and keeps the
  handle to focus and close it; it never looks a tab up by name, which would
  make it the tab's opener. WebKit severs every tab a page with that COOP
  opens, and Chrome lets no page close a cross-origin tab it gave no opener,
  so a stopped session's tab closes itself instead: its page reloads to
  reconnect, and Caddy's check answers a page load of a session that is not
  running with a page that closes its tab (`stopped_page`). Caddy
  drops `Service-Worker-Allowed` from session responses, so a session's
  service worker cannot claim `/ui/`, and the web app's, registered with the scope `/ui/`, never claims a session.

`/ui/manifest.webmanifest` makes it installable. Its share target posts to
`/ui/share`, where the service worker (`sw.js`, which caches nothing) parks
the link, text, or file for the launcher; its file handlers list the
extensions of the installed applications that have a MIME type, since Linux
desktops register the pair; and it handles `web+sealskin:` links.
`/ui/opensearch.xml` offers the app as a search engine. `?url=` and `?q=` open
the launcher with a link or a search, which is also how the dashboard's
bookmarklet sends a page or a selection.

## Clusters

[Clusters](cluster.md) describes what an administrator sees. Underneath:

* **Shared records** are objects under fixed keys (`store::MOUNTS`) in a
  store: a node's own files (`FileStore`), a bucket (`S3Store`), or another
  node's files over the peer listener (`PeerStore`), either of the last two
  mirrored into the node's files. `persistence` routes a path under a mount to the store,
  writes it on the condition that it is as this node last read it, and
  reloads what another node changed.
* **Peer calls** go to a node's peer listener, a second Caddy site that
  serves the certificates the node issued itself, an ML-DSA one first where its
  Caddy loads the key and an ECDSA one for every client without ML-DSA. A caller trusts the
  certificates in the approved nodes' records and signs each request with its
  server key, binding method, path, and body; a frontend's signature may
  carry the user the call acts for.
* **Forwarding.** A frontend answers what it can and sends the rest on
  unchanged: the routes find the node a session or home directory is on, or
  the node placement picks for a launch, and `forward` (`api/cluster/peers.rs`)
  returns that node's answer.
* **Session traffic.** Caddy asks the API where a session path goes
  (`/internal/resolve_session`, `/internal/route`). For a session on another
  node the answer is that node's peer listener, and the node authorizes the
  request itself with the session's cookie, so a session's credentials stay
  where it runs.
* **Live state** is not shared: every node asks every other for its sessions
  and load on a timer, and a node rebuilds its own sessions from its backend.

## Persistence

All state is YAML and flat files under `/config`, described in
[Configuration](configuration.md). The `persistence` module is the single
reader and writer: atomic replacement through a temporary file renamed over
the old one, so concurrent writers never interleave and a reader never sees
half a file, and a hash of the last write so the file watcher can tell the
server's own writes from an administrator's edits. The watcher (`notify`, in
`api.rs`) reloads the affected file on change. The files the
nodes of a cluster share go through the object store the same way, wherever
it keeps them.

Installed apps are stored as references plus overrides and resolved against
the cached store entry on every load, so the file stays small and store
updates apply without reinstalling. Sessions are saved at launch and
reconciled with the backend at start-up and every 30 seconds after.

## Server modules

The server is the `sealskin` crate, a library and the `sealskin` executable;
the doc comment at the head of each module says how it works. Under
`crates/sealskin/src`:

```
main.rs                the executable: the settings, the start, the API until SIGINT or SIGTERM
server.rs              the start: server key, state directories, Caddyfile, Caddy, admin.json, root key
settings.rs            setting definitions (environment variables), UI and template schema paths
api.rs, api/           the router, one module per area (accounts, applications, apps, auth, bakery,
                       branding, cluster, dashboards, entry, policies, profiles, proot, providers,
                       proxy_auth, sessions, ui, vpn); the sealed lane; the file watcher
api/credentials.rs     who a request is, the companion lane, the same-origin check
e2ee.rs                handshake key agreement, crypto sessions, AES-256-GCM envelopes
persistence.rs         atomic file and YAML read/write, the hash of the last write, store routing
store.rs, store/       the object store: files, S3, another node's files, and the local mirror
cluster.rs, cluster/   node identity, registry, peer calls and certificates, placement, joining, leases
quota.rs               session, storage, and time limits; usage records
running.rs             launches a client follows, uploads being written, public shares' tokens
homes.rs               where each user's home directories are
filesync.rs            the users' shared files kept in the store
sso.rs, sso/           web sign-ins: OpenID Connect, SAML and its XML signature check, the root key
application_keys.rs    application keys and the root key
keys.rs, jwt.rs        RSA keys; the tokens key-file clients sign
users.rs               users, admins and groups; the settings a user's requests run under
audit.rs               the audit log
storage_usage.rs       how much each user's directories hold
filecrypt.rs           secrets a shared record keeps sealed
config_store.rs        application templates
catalog.rs             app stores, the catalogs they publish, installed applications
app_icons.rs, logos.rs  the icons uploaded for applications; this node's copies of other pictures
prootapps.rs           PRoot Apps catalogs: the shared records and this node's copies of them
bakery.rs, bakery/     recipes, and the images this node builds from them
browser_policies.rs    browser policies and the files sessions mount
branding.rs            the brand the web app wears
dashboards.rs, widgets.rs  dashboards and the widget library; the data the server reads for widgets
fetch.rs               what the server fetches from the web
registries.rs          image references, mirrors, and registry credentials
launch.rs              build_launch_spec(): environment, volumes, GPU, autostart, Docker run options
backend.rs             the backend in use, Docker or Kubernetes
provider.rs, provider/  the Docker provider, the sessions' own networks, one-shot helpers
docker.rs              the Docker Engine API client
kubernetes.rs, kubernetes/  the Kubernetes provider: session pods, images, GPUs
pod_overlays.rs        pod overlays an administrator keeps for sessions on Kubernetes
collaboration.rs       rooms, their WebSocket, and the token table
collaboration_profiles.rs  what the rooms of users and groups may do
vpn.rs, vpn/           VPN profiles, gateways on Docker, hubs on Kubernetes
webclient.rs           an image's web client, exported once per digest and served by this node
form.rs, check.rs      request bodies and hand-written records checked field by field
logging.rs             the log, `[time] [LEVEL] [logger] message`
```

Beside them:

```
crates/sealskin/assets/Caddyfile.tpl            Caddy configuration template
crates/sealskin/assets/template_schema.yml      template editor variable definitions
crates/sealskin/assets/public_password.html     the share password page
crates/sealskin/assets/browser_policy_catalog/  browser policy catalogs, written by policy-catalog
crates/sealskin/tests/                          integration tests, and the fixtures the tests read
crates/sealskin/benches/, fuzz/                 benchmarks and fuzz targets
crates/yaml/                                    the YAML the server reads and writes
crates/policy-catalog/                          the tool that writes the browser policy catalogs
```

## Client layout

```
client/build.ts               esbuild pipeline; writes client/dist/{ui,extension,mobile}
client/src/ui/                served pages: popup, home, options, files, upload, launching, open, receive,
                              widget-frame, css/, room/; the web app (index, app, sw)
client/src/shell/             host, connect page, background script, mobile host
client/src/lib/               bridge, host-bridge, api, crypto-utils, i18n, dom, languages
client/src/i18n/<lang>.json   one file per language, merged over English at build time
client/vendor/                vendored Font Awesome; no CDN
browser_extension/            manifests, icons, build.sh (zips client/dist/extension)
mobile/                       Capacitor project; www/ is copied from client/dist/mobile
```

[Development](development.md) covers the build.
