# Threat model

## What this project does and where untrusted input enters
- SealSkin is a self-hosted platform that launches desktop applications as per-session containers (Selkies
  images) on Docker or Kubernetes, on one server or a cluster of them, and streams them to browsers: a Rust (axum)
  control plane (`crates/sealskin`), a Caddy data plane on :8443 with a peer listener on :8444 (`Caddyfile.tpl`), and
  clients built from `client/` (the web app the server serves at `/`, an MV3 browser extension, a Capacitor
  mobile shell).
- Principals, weakest first: an anonymous internet client (the web app's pages, the sign-in flows, public shares,
  the key-file handshake, the template schema and version); a user signed in on the web (a cookie naming a
  record, from the root key, OpenID Connect, SAML, or a trusted reverse proxy's header, who reaches the
  applications, VPN profiles, and pools whose lists name `all`, one of their groups, or `default` for a user in
  no group, and nothing but the status route while held for an administrator); a companion app holding
  an application key (a bearer over `/companion/`); a key-file client (an RS256 JWT the client signs, under
  `SEALSKIN_LEGACY_AUTH`); a template editor (may edit templates but not their `DOCKER_*` and `KUBERNETES_*` settings,
  the session's identity variables, nor their session limits); session collaborators (controller, viewer and read-only invite tokens); an
  admin (who also lays out the dashboards and defines their widgets, any address the node reaches included);
  another node of the cluster (a signed peer request, acting for a user it signed in); the session
  container workload; a VPN gateway; the node's router on Docker (`provider::networks`); the page inside the shell's iframe (no key material, a postMessage bridge
  only); an administrator's frame widget and the site an embed widget shows (a sandboxed frame inside the home
  page, an origin of its own, one message channel that carries the widget's data in); the documents widgets read
  (feeds, calendars, API answers: a stranger's text).
- Entry points (modules under `crates/sealskin/src`): the sign-in routes (`api/auth.rs`, `api/providers.rs`, `api/proxy_auth.rs`, `application_keys.rs`), the key-file
  handshake (`api.rs`, `e2ee.rs`: an anonymous opening and exchange, each body bounded, the
  waiting handshakes capped and kept a minute at most), every other
  `/api` route behind `verify_token` (`api/credentials.rs`, which decides the lane: web cookie, application key, proxy
  header, key file, or peer), the admin and template routes (`api/accounts.rs`, `api/apps.rs`), app stores and PRoot Apps catalogs
  fetched from configured URLs and parsed as YAML (`catalog.rs`, `prootapps.rs`), session launch
  (`launch.rs`, `provider.rs`, `kubernetes.rs`), the pod overlays an administrator keeps in SealSkin for session pods on
  Kubernetes (`pod_overlays.rs`: `KUBERNETES_POD_OVERLAY` in a template, `kubernetes_session_overlay` and
  `kubernetes_gpu_options` in the cluster's settings), the file manager, uploads, and public shares, the object store a cluster shares
  (`store.rs`, S3 or a file emulation, with users' files under `filesync.rs`/`filecrypt.rs`), the peer routes
  (`api/cluster/peers.rs`, `cluster.rs`), VPN profiles an administrator uploads, and the coordination plane
  and join key of a mesh profile they enter instead (`vpn.rs`, `vpn/hubs.rs`, `vpn/entrypoint.sh`), the node's router a session
  sends its names, its traffic for the server's network, and its broadcast and multicast to (`vpn/entrypoint.sh`'s
  `router`, `vpn/relay`), the one-shot `hostroute` helper the server runs on the host's network with `NET_ADMIN` to
  route `session_subnets` through the router (it replaces or removes its own route alone, protocol 246), a session's resolver (`resolver`), the web client exported from an image (`webclient.rs`), the credential files a node
  reads and the pull secrets it reads on Kubernetes (`registries.rs`: a Docker `config.json` and a netrc under
  `/config`, sent to the registries and hosts they name and nowhere else, never to the store or a client),
  the Bakery (`bakery.rs`, `bakery/kits.rs`, `api/bakery.rs`: an administrator's recipe and its kept versions, steps or a Dockerfile of their own,
  built by the node's Docker daemon on an image it already pulled, with the files the administrator uploaded
  as its whole build context, no mount of the node, and no registry credential; the package list of an image,
  read by a fixed command in a throwaway container of it and searched on the server, the query never reaching
  a shell; a recipe is an administrator's alone to write, and the only word a user's launch has in it is which
  application it starts),
  browser policies (`browser_policies.rs`, `api/policies.rs`: an administrator's map of policy names
  to JSON values per browser engine, held to the catalogs under `browser_policy_catalog/` and kept in the shared
  record; `build_launch_spec` writes it as files under the node's `browser_policy_files_path` and mounts each
  read-only at the fixed paths the browsers read, never at a path a request names; a user's launch has no word
  in which policy applies or in its content, and an application naming a policy the node lacks does not launch),
  collaboration profiles (`collaboration_profiles.rs`, `api/profiles.rs`: an administrator's
  switches over a room's features, kept in the shared record and copied into a room's session record from its
  owner's effective settings at launch; neither the owner nor a guest has a word in which profile applies or
  in what it allows),
  Caddy's `forward_auth` to `/internal/resolve_session`, which takes only a request with the proxy's secret, the
  address a user hands one of their own running sessions (`POST /api/sessions/<id>/open_url`: an `http`, `https`,
  `ftp`, or `magnet:` address by pattern, passed to a fixed
  script inside the session's container as an argument, run as the session's own user), the brand a page request
  wears (`api/ui.rs`: picked by the `Host` the browser named and, for a web sign-in, the groups of the user
  its cookie names; a brand's name and pictures are public, so the choice gives a stranger nothing but which
  brand a host name wears), the dashboards and the widget library (`dashboards.rs`, `api/dashboards.rs`:
  links held to `http`, `https`, and the schemes `dashboard_link_schemes` lists, never one a browser runs in
  the page), the widgets' fetches (`widgets.rs` through `fetch.rs`: an administrator's address is fetched as
  given, a user's only when every address it resolves to is public, pinned, at every redirect, with no
  credential; a site's own icon for a tile is read the same way and re-encoded as a PNG, as is every icon an
  administrator uploads; icon pack names resolve to fixed hosts alone; whether a link's address answers is
  checked for an administrator's link that asks for it and told to the users its dashboard names alone, never
  for a user's own link), and the widget secrets a node reads from `widget_secrets_path` and
  `SEALSKIN_WIDGET_SECRET_*` (filled in on the server, never sent to a client or written to the store).
- Rules the entry points are held to: a SAML Response or logout request by form is read only from the
  canonical bytes the one reference of its signature covers, that reference resolved by ID with an ambiguous ID
  refused, the signature held to the XML Signature schema and checked against a certificate of the provider's
  metadata valid at the time (a key value beside it naming the same key; an ML-DSA one under the
  `SignatureContext` the signed `SignatureMethod` carries, so one made for another context is refused; one no
  certificate verifies has the server read that metadata again, once a minute at most whoever sends it), SHA-1
  and HMAC refused, and no
  document type or entity read; any XML the server parses (provider metadata and messages, a widget's feed, a
  store's listing) costs time near-linear in its size and memory bounded by `xml::NAMESPACES_LIMIT` namespace
  bindings, whatever its declarations and attributes (a feed's recovery from broken markup, before it is parsed,
  is one linear pass, and no entity of a feed's document type is expanded), and the aliases of a YAML document,
  a store's listing too, repeat at most 64 MiB of it and nest 512 deep; a user's name is never one of the server's own directories under
  `storage_path` (`sealskin_*` is refused, whoever names the user); whatever the server writes into a home
  directory or a user's shared files goes through a descriptor checked inside it, since a session leaves links
  there; a store's YAML sets no variable of the session's identity nor one the image's init or loader runs
  (`config_store::STORE_ENV_DENIED`), nor names one in other characters than letters, digits, `_`, `.`, and `-`;
  a request's body is read only once its caller is known, or up to a bound of the route's own where anyone may
  send one; an OpenVPN profile's options are read by the names OpenVPN gives them
  (quotes and leading dashes removed, `setenv opt` unwrapped) before the ones that run a program are dropped;
  a room message carries a participant's alias, never their token; a room does only what the rules its session
  record keeps allow (`collaboration::action_allowed`, the media packets, the invites, the limit of people), refused
  by the room's routes whatever a guest's page or the controller's sends, a viewer
  holds a token in the session's table only while the room has them, or lost them within a minute where it has no
  limit of people, and at no other time is any request of theirs passed on to the session's container, a participant sends the others no more than an allowance, over all of their connections, goes by a name nobody else in the
  room has, and a room media packet names its own sender, a room is not started under a profile no longer kept, and a read-only viewer is never handed
  mouse, keyboard, a gamepad slot, or the cursor switch; a proxy's mark counts only on a request
  that came through this node's proxy; the server publishes no OpenAPI description; a session's container
  sets no cookie on the origin it is served from, and a session whose container serves its own page on the
  web app's origin (a key-file client's, of an image with no client to export) answers no request that
  carries a web sign-in; where an administrator turns `session_isolation` on, by a `session_domain`, a `session_host`,
  or itself, a session of a web sign-in opens on an origin apart from the web app's, so the web client an image carries
  never runs there; without it, the default, every installed image's publisher is trusted with its viewers' sign-ins;
  on Docker with a range in `session_subnets`, which is `none` by default, every session's containers
  start on a network of their own (`provider::networks`), a VPN session's an internal one its gateway joins, that
  the server's container joins with forwarding off and its default route kept, so a session, even as root with raw
  sockets, shares no segment with another and cannot read, spoof, or redirect another session's traffic, the
  server's credentials to it included; the node's router and a VPN gateway, each on every session network it
  serves, forward from a session only out through the server's network or the tunnel, and from the session's own
  addresses alone, never to another session's network, one of another server on the same Docker network included
  (a router marks what its sessions start, and takes nothing so marked in), the server network's containers reach a session as they did on the network they shared, through the host's route
  and the router, the router's relay carries broadcast and multicast between a session's network and the server's alone (a session's answers out, none naming a session's address in)
  and none that names an address of the sessions' range, and neither the router nor a session's resolver (a
  template's `DOCKER_DNS`) answers a name with another session's address; that holds unless a template names a
  network of its own (`DOCKER_NETWORK_MODE`), the session runs on the host's network, `session_subnets` is left at `none`,
  the server runs on the host rather than in a container, or the engine is Podman or refuses a macvlan network,
  where sessions share the server's network not isolated from one another (the log says so, and warns where a range was
  set); a node that only runs sessions rewrites its own record but not its roles, pool, or
  approval in it (`api/cluster/peers.rs`), so it never makes itself a frontend, which acts for users, hands a user's
  upload over only as a frontend, and places or removes a copy of a home only as the node the records name as
  holding it; a store's or a PRoot Apps remote's logo address is fetched as a user's address is (public hosts
  alone, pinned, at every redirect, with no credential), an administrator's as given; a session's VPN spoke key
  and preshared key are a Secret its pod owns, never a value in the pod's specification, and the hub takes a spoke's
  preshared key from its own Secret or an exec's stdin, never from a command line; a mesh profile's join key is kept
  as a profile's other secrets are and is never shown again or sent to a client, and it is a key that
  enrolls members of the administrator's mesh rather than one that spends a provider's connection, so a
  profile open to a user lets that user's session reach that mesh and the gateway holding the key reach
  the plane's relays on `443/tcp`, `3478/udp`, and, where the profile allows direct paths, outbound UDP
  with the peer port open inbound, which is wider than the one endpoint the other kinds pin a gateway to; a mesh
  profile also says where a session goes for what the mesh does not answer for, and unlike the other kinds its
  default is not the tunnel: `direct` lets that traffic leave by the node the session runs on, with the node's
  own address, which is what a mesh client does for the machine it runs on and is the one case where a session
  on a VPN profile is seen as the node rather than as the tunnel; the private ranges are dropped there all the
  same, and so are the node's own addresses, which the server reads in the node's own namespace and names for
  the gateway, a gateway seeing only its own and a hub being told its node's by the cluster, because a packet
  to one of them never leaves the node and a session would otherwise reach every service the node listens on,
  the ones a firewall in front of the node keeps from the internet included, and be seen there as the node;
  where the server cannot read them it says so in the log and holds the sessions off the private ranges and
  the address the node is reached on alone, which is what is left of this; so the networks the node sits on,
  and the node itself, are no more reachable than they were; `mesh` holds the session to the
  mesh's members, with nothing to leave by and public names refused rather than answered; and `exit` sends it
  all through the tunnel and out at a named peer, as that peer, while the gateway's own egress stays what it
  was, since the traffic rides the tunnel it already has, and the gateway takes such a node with LAN access
  off, so neither the exit node's network nor the gateway's own is a way around what the profile grants;
  a route a peer advertises and the plane approves reaches a session as the mesh's own addresses do, so a
  profile's reach is the mesh and what that plane's administrators route, and a gateway holds the networks it
  serves ahead of the client's own routing rule, so no route the plane approves takes the network the sessions
  are on or a hub's cluster away from them; an E2EE session key a version 2
  handshake agrees on depends on both its RSA and its ML-KEM-768 secret and on a transcript of the whole exchange,
  which the server confirms before the client uses it, and a client that has completed version 2 with a server, or
  whose key file says `"e2ee": 2`, takes no version 1 answer from that server (`client/src/lib/e2ee.ts`) until the
  user imports a key file for it again, so neither a replayed signature nor a server of an older release brings it
  back to RSA alone (a client's first handshake with a server, from a key file written before `e2ee`, can still be
  answered in version 1 by a replay); a template editor sets none of the variables a store may not (`S6_*`, `LD_*`,
  `FILE__*`, `BASH_ENV`, `SHELLOPTS`, `ENV`, `PATH`,
  `HOME`, `IFS`, or a name in other characters), nor deletes a template that holds one; a template's session limits take the place of its
  sessions' users' own, so a template editor neither sets nor changes them, nor deletes a template that sets one,
  and a session is held to those of the application it shows, a room's swap included, as its template held them
  when that application's container started; a user's hardening switches are applied after the
  template and the application's environment, the Selkies values their base image presets derive included
  (`launch.HARDENING_ENV`), so neither turns back on what the switch turned off; a pod overlay kept in SealSkin
  takes only the fields `pod_overlays` lists, in the shapes it lists, checked where it is saved and again at
  launch, so its spec names no Secret, ConfigMap, claim, service account, volume, or other container for a
  session to read or run (labels and annotations pass as they are, and what a cluster's admission webhooks
  do on them is the cluster's), while a PodTemplate, which only the cluster's RBAC lets someone write, is held
  to no list.

## Components that matter most / least
- Most: anything that lets a lower principal reach a higher one: an anonymous client reaching the API, a session
  or a share; a user reaching another user's home, sessions, files in the store, or keys; a session page or
  container reaching the web sign-in's cookie, a proxy's cookie, or the control plane; a template editor or a
  store's YAML reaching Docker or Kubernetes authority (mounts, privileges, devices, networks, the session's
  user); a node, or something posing as one, acting for users or reading the store's secrets; a key-file client
  taken back to an E2EE key RSA alone protects where it and the server both do better; a VPN profile's
  file reaching the gateway's shell; a page in the iframe reaching the key or the extension's privileges; a
  user's link, widget, or imported page, a widget's frame, or a document a widget read running script on the web
  app's origin or reaching its storage; a user's widget making the server fetch an address inside its network; a
  widget's secret or a widget's data reaching a user the widget does not name.
- In scope but lower: the Caddy configuration, the mobile shell, the Kubernetes manifests, CI workflows.
- Out of scope: `docs/` (the documentation site) and the Selkies images the sessions run.

## How to exercise it
- `cargo test --workspace` (`env -u KUBERNETES_SERVICE_HOST` inside a pod) runs offline: the sign-in flows,
  application keys, the handshake, JWT and AES-GCM lanes through the router, the peer protocol and store
  conflicts, file sync, launch specifications on both providers with stand-ins, VPN gateways, public routes,
  every route's guard against the list of public ones (`every_route_takes_a_credential_but_the_public_ones`)
  and the prefixes Caddy refuses clients, path traversal and scrypt checks; Docker and Kubernetes are never
  touched.
- The same tests hold the XML signature checks to what the Python server decided on the signed corpora
  recorded in `crates/sealskin/tests/fixtures/saml` (signature wrapping and ML-DSA contexts included), and
  `cargo +nightly fuzz run xmldsig` in `crates/sealskin/fuzz` fuzzes them.
- `cd client && npm run build` builds the three client targets, and `npm test` runs the handshake against a
  server written in its test (the ML-KEM-768 cases on Node 26 or later) and the shell host's panels for a refused
  one.

## How you rate severity
- Critical: an anonymous client gaining an account, a session, files or Docker or Kubernetes authority; any path
  from a user, a template editor, a store's YAML, or a VPN profile to that authority; a stranger acting as a node.
- High: one user reaching another's files, sessions, store objects or keys; a session container, a session page,
  or an iframe page reaching the web sign-in, the control plane or the user's private key; authentication bypass
  of a collaboration role; a secret of the store readable by a node that should not hold it; a node's registry
  or host credential reaching a client, the store, another node, or a host the file does not name; a widget
  secret reaching a client or the store; script from a dashboard link, a widget's data, or a widget frame
  running on the web app's origin; a user's widget fetching an address that is not of the public internet.
- Medium: a room doing what its collaboration profile turns off; denial of service by an authenticated user; cross-origin reads of non-secret data; secrets in logs.
- Low: hardening without a demonstrated crossing.

## Anything to leave alone
- An admin controls the host's Docker by design, and on Kubernetes the session pods within what the namespace
  admits, the run options of templates and the pod overlays included. An overlay whose spec names an object of
  the namespace for a session to read (outside the list in `pod_overlays`) is a finding; an admission webhook
  of the cluster acting on an overlay's labels or annotations is not. A Bakery recipe runs the
  administrator's commands as root in a build on the node, with the network a session has: that is the
  authority an administrator already has by installing an image of their choosing.
- A browser policy configures the browsers an image holds and is no containment of the session: root in the
  container (a session whose user keeps `sudo`, or a privileged template) can move a policy directory aside,
  and a browser the user brings that reads another path is outside it. A user without root changing or
  removing the mounted policy files is a finding. The shared record holds no credential, so a policy that
  carries one (`CloudManagementEnrollmentToken`) is refused. The translations of the catalogs are fetched
  from the browser projects when the server is packaged, at pinned revisions, and reach an administrator's
  page as text alone.
- An admin's widget may fetch any address the node reaches, and an admin's frame widget may run any script
  inside its sandbox, by design. The dashboard lock and the `dashboard_*` user settings shape the page a user
  sees alone and are no boundary; the server's checks on widget data and on a user's own widgets are.
- The bootstrap key file in `/config/admin.json` and the root key in `/config/root_key`, both credentials of the
  built-in administrator `admin`, are documented and meant to be copied and removed by the operator.
- A web sign-in with the root key has no time limit by design, for a server with one administrator, and its
  cookie outlives the browser. It ends at its sign-out, while the node's `root_sign_in` is off, and when the key
  it was made with is revoked, replaced, or expires: at once on the node that revoked it, within a minute on the
  others while they can read the shared record. A root sign-in that outlives any of those is a finding. The
  cookie handed out again carries a token the server minted, at most once a day, never the value a request
  sent; the token it replaces answers until the new one is first used and a minute after, and signing out
  with either ends both.
- A node with the bucket's credentials is a member of the cluster by design ("the bucket keys are the master
  key"); a file-store cluster approves nodes by hand.
- Reports should name the file and line, give a reproducer (a cargo test against the router is ideal), and
  propose a patch.
