---
title: HTTP API
description: How requests are wrapped and authenticated, and every endpoint the server exposes.
---

The API is what the served UI and the shells speak; it is documented here for
people writing their own client or automation. The server publishes no
OpenAPI description or interactive explorer: nothing answers a client that
has not signed in but the routes listed as public here.

## Conventions

**Base URL.** `https://<server>:8443` (through Caddy) or
`http://<server>:8000` (the API server directly). Both serve the same
routes.

**Handshake.** Before anything else, establish a crypto session:

```
POST /api/handshake/initiate         -> {"nonce": b64, "signature": b64}
   verify: RSA-PSS(SHA-256, salt 32) over the nonce with the server public key
POST /api/handshake/exchange         {"encrypted_session_key": b64}
   RSA-OAEP(SHA-256) of a 32-byte AES key under the server public key
                                     -> {"session_id": hex}
```

That is the first version, which the server keeps answering. The second
agrees on the key over ML-KEM-768 beside RSA (`crates/sealskin/src/e2ee.rs` describes
it, and `client/src/lib/e2ee.ts` is a client of it):

```
POST /api/handshake/initiate         {"client_random": b64(32 bytes), "kem": ["ML-KEM-768"]}
   -> {"nonce": b64, "signature": b64, "handshake_id": b64, "kem_public_key": b64}
   the nonce: "SealSkin E2EE v2" | client_random | server random (32) |
   handshake id (16) | offered (1 byte) | selected (1 byte) | SHA-256(kem_public_key)
POST /api/handshake/exchange         {"handshake_id": b64, "encrypted_session_key": b64,
                                      "kem_ciphertext": b64}
   RSA-OAEP(SHA-256) of a 32-byte secret, and ML-KEM-768 encapsulated to the key
                                     -> {"session_id": hex, "confirm": b64}
   key = HKDF-SHA256(ML-KEM secret | RSA secret, salt = SHA-256(transcript),
                     info = "SealSkin E2EE v2 session key")
```

Every nonce the server signs starts with `SealSkin E2EE v2`; a client that
offers no mechanism gets no `kem_public_key` and sends no `kem_ciphertext`.

**Envelope.** Every endpoint marked *encrypted* below expects the header
`X-Session-ID: <session_id>` and, for requests with a body,
`{"iv": b64, "ciphertext": b64}` where the ciphertext is AES-256-GCM of the
JSON body with a 12-byte IV and no additional data. JSON responses come back
in the same envelope. Optionally add `X-Idempotency-Key: <random>` to a
non-GET request to make a retry safe.

**Authentication.** Endpoints marked *user* or *admin* require
`Authorization: Bearer <jwt>`, an `RS256` token signed with the user's
private key whose claims include `sub` (the username), `exp`, and `sid`, the
`X-Session-ID` it is sent with (a token without `sid` is refused on the API
port itself and taken only through the node's TLS proxy), or, on the
plain lane, `Authorization: Bearer ssk_<id>_<secret>`, an
[application key](signin.md#application-keys) with the client's name in
`X-SealSkin-App` (`chrome`, `firefox`, `android`, `ios`, else `other`).
A refused key answers `401` with the code in `detail`: `unknown`, `expired`,
`disabled`, `client`, or `dormant`. The companion apps call every endpoint
under `/companion/`, as `/companion/api/...`, where a key is the one
credential taken. *admin* endpoints additionally require
an administrator account.

**The plain lane.** A request through Caddy that names no crypto session is
taken and answered as plain JSON, with no envelope: it is how the web app,
the companion apps with an application key, and the nodes of a cluster call
every endpoint below. It authenticates with the cookie of a
[web sign-in](signin.md) or the header of a trusted proxy, both of which are
honored only on a request the browser marks as coming from the web app's own
pages (`Sec-Fetch-Site: same-origin`, else a matching `Origin`), with an
application key, or with another node's signature. `409` answers a write another node got in
ahead of, and `503` one the shared store could not take.

**Errors.** Standard HTTP status codes with a JSON `{"detail": ...}` body:
`400` for a bad envelope or crypto session, `401` for a bad token, `403` for
a permission the account lacks, `404`, `422` for a body that fails
validation, `500` for provider errors.

## Handshake and status

| Method and path | Auth | Purpose |
| --- | --- | --- |
| `POST /api/handshake/initiate` | none | Signed nonce for server verification; with a client's opening, its handshake and ML-KEM-768 key. |
| `POST /api/handshake/exchange` | none | Register the wrapped AES key, or a handshake's wrapped secret and ML-KEM ciphertext; returns the crypto session id, and for the second version the server's confirmation. |
| `POST /api/admin/status` | encrypted, user | The caller's role, effective settings, detected GPUs, CPU model, disk usage, and proxy certificate expiry. |
| `GET /api/ui/version` | none | `{"version", "bridge"}`: server version and bridge protocol version. |
| `GET /api/ui/template_schema` | none | The template editor's variable definitions. |

## Web sign-in

| Method and path | Purpose |
| --- | --- |
| `GET /api/auth/config` | Which sign-ins the server offers: `oidc`, `saml`, `proxy`, `root` (the root key), `key` (key files); `auto` names the provider a signed-out browser is sent to at once, or is empty. |
| `GET /api/auth/oidc/login`, `GET /api/auth/saml/login` | Start a provider flow; it ends at `/#sso=<grant>` or `/#sso-error=<code>`. |
| `POST /api/auth/register` | Body `{grant}`: start the sign-in and set its cookie. |
| `POST /api/auth/key` | Body `{key}`: sign the built-in administrator `admin` in with one of their application keys, the root key; `403 disabled` where the node has `SEALSKIN_ROOT_SIGN_IN=false`, `403 notRoot` for another user's key, `403 refused`, `429 locked` after five wrong keys from one address within a minute. |
| `POST /api/auth/signout` | End the sign-in the caller's cookie names and clear the cookie. |
| `GET /api/auth/proxy` | What the request's [sign-in headers](reverse-proxy/sign-in.md) held when it arrived and whether a trusted proxy passed it on: the path the server asks through its own public address to check the proxy. It signs nobody in. |
| `GET /api/auth/saml/metadata` | The service provider metadata to register with a SAML provider. |

The provider's callbacks and logout notices (`/api/auth/oidc/callback`,
`/api/auth/oidc/backchannel-logout`, `/api/auth/oidc/frontchannel-logout`,
`/api/auth/saml/acs`, `/api/auth/saml/slo`) are for the provider.

## Application keys

The user's own routes answer a web sign-in alone, the cookie's or the
proxy's: a key, or a key-file client, cannot manage keys.

| Method and path | Auth | Purpose |
| --- | --- | --- |
| `GET /api/keys` | web | The caller's keys (`id`, `name`, `created`, `expires`, `last_used`, `client`, `state` of `active`, `dormant`, or `expired`) and the `policy` over them: `allowed`, `clients`, `max_days`, `dormant_hours`, `follow_sign_in`, `web_sign_in`. |
| `POST /api/keys` | web | Body `{name, days?}`: make a key, returned once as `key`, `ssk_<id>_<secret>@<host>:<port>` with the node's public address for the app to read, with its `record`; `403 disabled`, `400 days` over the longest lifetime. |
| `DELETE /api/keys/{id}` | web | Revoke one of the caller's keys. |
| `POST /api/keys/wake` | web | Count the caller's sign-in as happening now, which wakes dormant keys; returns the listing. |
| `GET /api/admin/users/{username}/keys` | admin | A user's keys. |
| `DELETE /api/admin/users/{username}/keys/{id}`, `DELETE /api/admin/users/{username}/keys` | admin | Revoke one, or every, key of a user. |

## Applications and launching

| Method and path | Auth | Purpose |
| --- | --- | --- |
| `POST /api/applications` | encrypted, user | Applications the caller may launch, with their capabilities and extensions. |
| `GET /api/app_icon/{app_id}` | encrypted, user | An application's uploaded icon as base64 JSON, to anyone the application is listed for. |
| `GET /api/logos/{name}` | none | A picture a store, a PRoot Apps remote, or a home link named, from this node's copy; the pages load every such picture here and never from its origin. `404` for a name the server never handed out. |
| `POST /api/launch/simple` | encrypted, user | Launch with no context. Body: `application_id`, `home_name?`, `language?`, `timezone?`, `selected_gpu?`, `vpn?` (a profile's id), `vpn_endpoint?`, `launch_in_room_mode?`, `wayland_mode?`. |
| `POST /api/launch/url` | encrypted, user | As above plus `url`; the container receives `SEALSKIN_URL`. |
| `POST /api/launch/file` | encrypted, user | As above plus `filename`, `upload_id`, `total_chunks`, `open_file_on_launch?`; the uploaded file is placed in `Desktop/files` and, if requested, `SEALSKIN_FILE` points at it. |
| `POST /api/launch/file_path` | encrypted, user, persistent storage | Launch with a file already in the caller's shared files (`filename`). |
| `GET /api/launch/progress/{launch_id}` | encrypted, user | Where a launch is. Any launch request may carry `launch_id`, a UUID the client makes up; this answers `stage` (`placing`, `forwarding`, `storage`, `files`, `baking`, `image`, `starting`, `waiting`, `ready`, or `failed`), `detail` (`node`, `image`), `elapsed`, and, at the end, `session_url`, `session_id`, `own_origin`, and any `low_limits`, or `error`. A launch runs to its end though its client goes away; its session is ended 5 minutes later if the client has not asked here how the launch ended and nobody has opened the session. |

A launch returns `{"session_url", "session_id", "own_origin"}`; `session_url`
is relative to the session port and contains the one-time access token, and
`own_origin` says whether only an [origin of its own](configuration.md)
serves the session. On Kubernetes it may carry `low_limits` as well, the
`cpu` and `memory` limits the cluster set [too low for a
desktop](kubernetes.md#the-session-template).

| Method and path | Auth | Purpose |
| --- | --- | --- |
| `GET /app/{app_id}/?home=&gpu=&room=&lang=&wayland=&where=` | web | The pinned address of an application: attaches to the oldest running session of it with the same `home` and room-or-not, else launches with the start-only options; `/app/{app_id}` without the slash redirects here. |
| `GET /app/{app_id}/manifest.json` | web | The web app manifest that installs the address as its own app, with the same query. |
| `GET /app/{app_id}/icon.png` | none | The application's icon, which an installing browser asks for without the sign-in. |
| `GET /{session_id}/manifest.json`, `icon.png`, `icon-512.png`, `favicon.ico` | session | A running session's own manifest and icons, built from its record. |

## Sessions

| Method and path | Auth | Purpose |
| --- | --- | --- |
| `GET /api/sessions` | encrypted, user | The caller's sessions, newest first. |
| `DELETE /api/sessions/{session_id}` | encrypted, user | Stop one of the caller's sessions. |
| `POST /api/sessions/{session_id}/end_unopened` | encrypted, user | Stop one of the caller's sessions unless it was opened, which answers `409`. |
| `GET /api/sessions/{session_id}/screenshot` | encrypted, user | A thumbnail of the session's desktop, `{"image", "width", "height", "taken_at"}`, with `image` a JPEG data URI, a recent capture unless `?fresh=1` asks for a new one; 404 while the container has none to give. |
| `POST /api/sessions/{session_id}/open_url` | encrypted, user | Body `{url}`, a web address: the session's application opens it beside what it has open. `409` where the application takes no addresses or none is running in the session. |
| `POST /api/sessions/{session_id}/send_file` | encrypted, user | Move a finished upload (`filename`, `upload_id`, `total_chunks`) into the session's files directory. |
| `GET /{session_id}/` | access token | Exchange `?access_token=` for the session cookie and redirect. Add `&embedded=true` for a `SameSite=None` cookie. |
| `GET /room/{session_id}` | access or collaboration token | The collaboration room page. |
| `WS /ws/room/{session_id}` | collaboration token | The room's WebSocket. |

Everything under `/{session_id}/` other than the initial exchange is proxied
by Caddy to the container after `forward_auth`.

## Home directories

| Method and path | Auth | Purpose |
| --- | --- | --- |
| `GET /api/homedirs` | encrypted, user, persistent storage | The caller's home directories. |
| `POST /api/homedirs` | encrypted, user, persistent storage | Create one (`home_name`, letters, digits, `_`, `-`). |
| `DELETE /api/homedirs/{home_name}` | encrypted, user, persistent storage | Delete one and its contents. |

## Uploads

Uploads are chunked so that large files fit within the encrypted envelope.
Upload ids are lowercase UUIDs scoped to the uploading user.

| Method and path | Auth | Purpose |
| --- | --- | --- |
| `POST /api/upload/initiate` | encrypted, user | `{"filename", "total_size"}` → `{"upload_id"}`. |
| `POST /api/upload/chunk` | encrypted, user | `{"upload_id", "chunk_index", "chunk_data_b64"}`. |
| `POST /api/upload/to_storage` | encrypted, user, persistent storage | Finalise into the shared files of `home_name` (`filename`, `upload_id`, `total_chunks`). |
| `DELETE /api/upload/{upload_id}` | encrypted, user | Give up an unfinished upload. |

## Files

All paths are relative to the named home directory (or `_sealskin_shared_files`).

| Method and path | Auth | Purpose |
| --- | --- | --- |
| `GET /api/files/list/{home_dir}?path=&page=&per_page=&search=` | encrypted, user, persistent storage | A page of directory entries. |
| `POST /api/files/create_folder/{home_dir}` | encrypted, user, persistent storage | `{"path", "folder_name"}`. |
| `POST /api/files/delete/{home_dir}` | encrypted, user, persistent storage | `{"paths": [...]}` → a task id; deletion runs in the background. |
| `GET /api/files/delete_status/{task_id}` | encrypted, user | Progress of a deletion, on whichever node it runs. |
| `GET /api/files/download/chunk/{home_dir}?path=&chunk_index=` | encrypted, user, persistent storage | One chunk of a file, base64, with `is_last_chunk`. |
| `POST /api/files/upload_to_dir/{home_dir}` | encrypted, user, persistent storage | Finalise an upload into a directory (`path`, `filename`, `upload_id`, `total_chunks`). |
| `POST /api/files/launch_from_storage` | encrypted, user, persistent storage | Returns a launch context for a server-side file; the client opens the launcher with it. |

## Public shares

| Method and path | Auth | Purpose |
| --- | --- | --- |
| `POST /api/files/share` | encrypted, user, public sharing | `{"home_dir", "path", "password"?, "expiry_hours"?}` → share info including its URL; `409` for a home directory on another node. |
| `GET /api/files/shares` | encrypted, user, public sharing | The caller's shares. |
| `DELETE /api/files/share/{share_id}` | encrypted, user, public sharing | Revoke a share. |
| `GET /public/{share_id}` | none | The file, or a password form. |
| `POST /public/{share_id}` | none | Form field `password`; redirects to a one-time download URL. Five wrong passwords within a minute answer 429 until the oldest ages out. |
| `GET /public/download/{token}` | none | Download with a one-time token while the share has not expired. |

## Administration

All *encrypted, admin*.

| Method and path | Purpose |
| --- | --- |
| `POST /api/admin/data` | Admins, users, groups, server public key, ports, and GPUs in one call. |
| `POST /api/admin/admins`, `DELETE /api/admin/admins/{username}` | Create (`username`, `public_key?`) or delete an administrator. |
| `POST /api/admin/users` | Create a user (`username`, `public_key?`, `settings`); returns the generated private key when no key was supplied. |
| `PUT /api/admin/users/{username}` | Replace a user's settings. |
| `DELETE /api/admin/users/{username}` | Delete a user and their storage. |
| `POST /api/admin/users/{username}/approve` | Let a held user in, placed in the `groups` the body names; none leaves them in `default`. |
| `GET`/`POST`/`DELETE /api/admin/users/{username}/homedirs[/{home}]` | A user's home directories. |
| `GET`/`POST`/`DELETE /api/admin/admins/{username}/homedirs[/{home}]` | An administrator's home directories. |
| `POST /api/admin/groups`, `PUT /api/admin/groups/{name}`, `DELETE /api/admin/groups/{name}` | Groups. `default`, the built-in group of users in no other, is listed with the rest but takes none of these (`409`), nor does the name `all` or `none`. |
| `GET`/`POST /api/admin/apps/stores`, `PUT`/`DELETE /api/admin/apps/stores/{name}` | App stores. `PUT` takes the new `url`, fetched before it is kept (`400` where it fails, `422` where it holds no catalogue); `DELETE` answers `409` while an installed app comes from the store. |
| `GET /api/admin/apps/available?url=&store_name=&refresh=` | A store's catalogue, cached unless `refresh`. |
| `GET /api/admin/apps/installed` | Installed apps with image status. |
| `POST /api/admin/apps/installed` | Install from a store entry, or a manual one. A `logo` of base64 picture data, bare or as a `data` URL, is kept as the application's icon, `/api/app_icon/<id>`. |
| `PUT /api/admin/apps/installed/{app_id}` | Replace with a full definition; `logo` as on install, an empty one showing the store's. |
| `PATCH /api/admin/apps/installed/{app_id}` | Partial update: record fields (`users`, `groups`, `app_template`, `auto_update`) apply directly, anything else becomes an override. |
| `DELETE /api/admin/apps/installed/{app_id}` | Uninstall (purges the uploaded icon, a meta-app's template, and a baked application's recipe); `409` while a baked application, or a meta-app of a baked one, is built on it. |
| `POST /api/admin/apps/installed/{app_id}/check_update` | Compare the local image digest with the registry. |
| `POST /api/admin/apps/installed/{app_id}/pull_latest` | Pull the newest image. |
| `POST /api/admin/apps/meta` | Create a meta-app (`name`, `base_app_id`, `logo`, autostart scripts, `users`, `groups`) of an installed application or a baked one. |
| `POST /api/admin/launch/meta_customize` | Launch a meta-app with its template mounted read-write; `409` while the caller has one open. |
| `GET`/`POST /api/admin/apps/templates`, `DELETE /api/admin/apps/templates/{name}` | Templates (`name`, `settings`, and the session limits `session_hours` and `session_idle_minutes`, `null` where unset; a limit a request leaves out keeps its value); also open to a user allowed to edit app templates, short of their `DOCKER_*` and `KUBERNETES_*` settings and their session limits. |
| `GET /api/admin/sessions` | Every session grouped by user, with the `low_limits` of one the cluster gave too little. |
| `DELETE /api/admin/sessions/{session_id}` | Stop any session. |
| `GET /api/admin/branding` | Every brand with its pictures: the brand itself, then its variants. |
| `PUT /api/admin/branding` | Replace the brand's record, its `variants` included (each an `id`, `label`, `hosts`, `groups`, and the brand's own fields) (`name`, `logo_link`, `accent`, `apps` with a `client`, `url`, and `enabled` per companion app, the `wallpaper_*` fields, `links`); the pictures stay. |
| `DELETE /api/admin/branding` | Back to the defaults: the record and the pictures are removed. |
| `POST`/`DELETE /api/admin/branding/{logo\|wallpaper}` | With `?brand=<id>` for a variant's own picture. Body `{data}`, a base64 PNG, JPEG, or WebP (1 MB for the logo, 8 MB for the wallpaper): keep or remove a picture. |
| `GET /api/admin/proot/catalogs`, `POST /api/admin/proot/catalogs`, `PUT`/`DELETE /api/admin/proot/catalogs/{id}`, `POST /api/admin/proot/catalogs/{id}/update` | PRoot Apps catalogs: list them with the state of this node's copy, create, replace, delete, or fetch one again on every node. |
| `GET /api/admin/browser-policies` | The browser policies, each with the applications that name it (`used_by`), and `paths`, per engine the container paths a policy's file is mounted at. |
| `GET /api/admin/browser-policies/catalog/{engine}` | The catalog of an engine's policies, `chromium` or `firefox`: its `revision`, `groups`, and `policies` with a `schema` for each value. |
| `POST /api/admin/browser-policies`, `PUT`/`DELETE /api/admin/browser-policies/{id}` | Create, replace, or delete a policy (`name`, `chromium`, `chromium_recommended`, `firefox`); `400` for a value its policy does not take, `409` on deleting one an application names. |
| `GET /api/admin/bakery` | The Bakery's `recipes`, each as it is now with its `version` and the `versions` kept; the applications baked from them (`apps`), each with the `recipe_id` and `version` it was baked from and the state of this node's image (`pending`, `building`, `ready`, `error`); whether this node builds images (`available`); and the distribution `families`. |
| `GET /api/admin/bakery/base/{app_id}` | What a recipe of the application builds on: `image`, `image_id`, and the `family`, `manager`, `distribution`, and `distro` (its `ID`) read from the image's `os-release`. |
| `POST /api/admin/bakery/preview/{app_id}` | Render a draft recipe (`mode`, `family`, `steps`, `dockerfile`, `files`) without keeping it: `dockerfile`, the lines of each step in `blocks`, `problems`, and `offers`, what the guided steps offer on the image's distribution (package sets, applications, font sets, toolchains, and the kinds of step it hides). |
| `POST /api/admin/bakery/files` | Keep a finished chunked upload (`upload_id`, `total_chunks`, `filename`, up to 64 MiB) as a file recipes copy into images; answers its `name`, `hash`, and `size`. |
| `GET /api/admin/bakery/packages/{app_id}?q=` | Search the packages the application's image can install; `state` is `indexing` while the list is read from the image the first time. |
| `GET /api/admin/bakery/recipes/{recipe_id}` | A recipe with what each of its `versions` builds, which the list leaves out. |
| `POST /api/admin/bakery/recipes`, `PUT`/`DELETE /api/admin/bakery/recipes/{recipe_id}` | Keep a recipe (`name`, the `base_app_id` of an installed application, and what it builds) as version 1, save it as its next version where it changed, or delete it with its versions; nothing is baked, and `409` on deleting one an application is baked from. |
| `POST /api/admin/bakery/recipes/{recipe_id}/revert` | Save a kept `version` again as the recipe's newest. |
| `POST /api/admin/bakery/recipes/{recipe_id}/bake` | Bake a `version` of a recipe (the newest by default) on this node: into the application `app_id` baked from it before, or into a new baked application named `name` with a `logo`, open to `users` and `groups` (`["all"]` each by default) (`201`; nothing is kept when the recipe does not render, `409` for a name in use). `enabled` switches whether sessions run the baked image. |
| `DELETE /api/admin/bakery/apps/{app_id}` | Delete a baked application, or make an application baked in place run its own image again; its recipe stays. `409` while a meta-app is built on it. |
| `POST /api/admin/bakery/apps/{app_id}/build`, `GET /api/admin/bakery/apps/{app_id}/log` | Bake a baked application again now, with `?fresh=true` from scratch; the output of its last build on this node. |
| `POST /api/admin/bakery/builds/{app_id}`, `GET /api/admin/bakery/builds/{build_id}?after=` | Build a draft recipe without keeping it; a build's `state` (`queued`, `building`, `ready`, `failed`) and the lines of its output past `after`. |
| `POST /api/admin/bakery/try` | Launch a session of a build's application on the image the build made (`build_id`, `launch_id`, `timezone`, `selected_gpu`, `wayland_mode`), with an empty home directory. |
| `GET /api/admin/proot/remote?repo=` | The apps a PRoot Apps remote (a GitHub `owner/repo`) publishes. |
| `GET /api/admin/vpn`, `POST /api/admin/vpn/import` | VPN profiles with their gateways; make profiles of a finished upload of a WireGuard or OpenVPN file or archive (`name`, `filename`, `upload_id`, `total_chunks`, `kind?` of `wireguard` or `openvpn`, `username?`, `password?`, `users?`, `groups?`). |
| `PUT`/`DELETE /api/admin/vpn/{id}`, `POST /api/admin/vpn/{id}/endpoints` | Change a profile's name, published endpoints, cap, access, or credentials; delete it, its gateways staying up until their sessions end; add the endpoints of another file. |

## Dashboards

| Method and path | Auth | Purpose |
| --- | --- | --- |
| `GET /api/dashboard` | encrypted, user | The caller's dashboards (`boards`, each with its `look` and its `tiles` at `x`, `y`, `w`, `h` on a grid of `columns`, `{username}` filled in), the library widgets they may place (`id`, `name`, `type`, `w`, `h`), `policy` (`customize`, `links`, `feeds`, `schemes`), and `user_types`. |
| `POST /api/dashboard/data` | encrypted, user | Body `{items, fresh}`, each item `{key, widget}` for a library widget, `{key, type, config}` for one of the user's own, or `{key, link, board}` for whether a dashboard's link answers the server: `results` by key, each `{ok, data, at}` or `{ok: false, error}`. |
| `POST /api/dashboard/places` | encrypted, user | Body `{name}`: the places a weather widget's form offers. |
| `POST /api/dashboard/icons` | encrypted, user | Body `{names}`, icon pack names such as `di-plex`: `images`, where the page loads each from on this server. |
| `POST /api/dashboard/site-icon` | encrypted, user | Body `{url}`: the site's own icon as a PNG `data` URL. A user's site is read only on the public internet. |
| `GET /api/dashboard/icons/{hash}` | none | An icon an administrator uploaded, cached for a year. |
| `POST /api/admin/dashboards/icons` | encrypted, admin | Body `{data}`, a base64 picture up to 1 MB: kept as a PNG, answered as the `icon` a tile names it by and its `image` address. |
| `GET /api/admin/dashboards` | encrypted, admin | The dashboards and the library as kept, with the names of the node's secrets, the link schemes, the widget types, and the groups. |
| `PUT /api/admin/dashboards/boards`, `PUT /api/admin/dashboards/widgets` | encrypted, admin | Replace every dashboard (`{boards}`) or the whole library (`{widgets}`). |
| `POST /api/admin/dashboards/widgets/test` | encrypted, admin | Body `{type, config}`: read a widget without saving it. |
| `POST /api/admin/dashboards/widgets/homepage` | encrypted, admin | Body `{text}`, a Homepage `customapi` definition as YAML: the `api` widget's `config` and `refresh`. |

## Branding

| Method and path | Auth | Purpose |
| --- | --- | --- |
| `GET /api/branding` | encrypted, user | The brand the request wears, with its pictures, as the home page reads it (the variant its host name or the caller's groups pick, else the brand itself): the record, `logo` and `wallpaper` (`url`, `width`, `height`, `type`, or `null`), and `is_default`. |
| `GET /api/branding/logo`, `GET /api/branding/wallpaper` | none | The uploaded pictures, addressed with `?v=<hash>` (and `&b=<id>` for a variant's own) and cached for a year; `404` where none was uploaded. |

Every page the server serves carries the brand in its head: an
`application-name` meta, a `sealskin-brand` meta holding the name, logo
address, logo link, accent, and store-links switch as JSON, and a style rule
deriving the accent palette.

## Cluster

| Method and path | Auth | Purpose |
| --- | --- | --- |
| `GET /api/cluster` | user | The pools and nodes open to the caller, where their home directories are, and their limits. |
| `POST /api/cluster/homedirs/{home}/move` | user | Body `{node}`: move one of the caller's home directories, where their settings allow. |
| `GET /api/admin/cluster` | admin | Nodes with their load, pools, the store, the cluster's shared settings (sign-in, file sync, the Kubernetes pod overlays and GPU options), whether this node runs sessions on Kubernetes (`kubernetes`), the state of the reverse proxy check, and how this request reached the node (`signin.arrival`). |
| `POST /api/admin/cluster/join_codes` | admin | Body `{pool?}`: a code one node joins with. |
| `PUT`/`DELETE /api/admin/cluster/nodes/{id}` | admin | Approve or suspend a node (`approved`), move it (`pool`), or remove its record. |
| `PUT`/`DELETE /api/admin/cluster/pools/{name}` | admin | Create, replace, or delete a pool. |
| `PUT /api/admin/cluster/settings` | admin | Write shared settings for the whole cluster; an empty value hands one back to each node's environment, and a pod overlay or GPU option list the nodes would refuse answers `400` with nothing written. |
| `GET /api/admin/cluster/usage?period=` | admin | Weighted hours per user this `day`, `week`, or `month`. |
| `GET /api/admin/cluster/audit?day=&since=&q=&offset=&limit=` | admin | Audit events from every answering node, newest first: one `day`, or every day `since` one, containing every word of `q`; answers `total`, the page of `events`, and the `days` that have a log. |
| `POST /api/admin/cluster/signin/test` | admin | Body `{kind}`: for `oidc` or `saml`, fetch the configured provider's metadata and answer `ok` with what it published, or the `error`; for `proxy`, run the check of the reverse proxy again and answer its `state` and `detail`. |
| `GET`/`DELETE /api/admin/lab` | admin | The caller's open App Laboratory session, which no session list shows; deleting closes it and keeps its home directory as the template, answering its `files` and `bytes`, and with `progress_id` reports `stopping` and `saving` to the progress endpoint. |
| `GET /api/admin/cluster/users/{username}/homes` | admin | Which node holds each of a user's home directories. |
| `POST /api/admin/cluster/users/{username}/homedirs/{home}/move` | admin | Body `{node}`: move a user's home directory. |

A launch request may name a `pool` or a `node` to start on. A request about
a session or a home directory on another node is forwarded there and answered
with that node's answer.

## Internal

`GET /internal/resolve_session/{session_id}` and `GET
/internal/route/{session_id}` exist only for Caddy's `forward_auth`; Caddy
refuses them on its listeners and the API server only receives them over
loopback. The first answers `200` with `X-Upstream-Host` and
`X-Upstream-Auth` headers, or with `X-Upstream-Peer` for a session another
node runs, or `403`/`404`; the second answers only whether another node runs
the session.

`/peer/*` is what nodes call on each other's peer listener, each request
signed with the calling node's server key: status, change notices, joining,
the shared records of a node that keeps them, uploads a frontend passes on,
home directories being moved, and the storage of a user a frontend deleted.
