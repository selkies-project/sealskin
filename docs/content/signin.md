---
title: Signing in
description: The web sign-in (the root key, OpenID Connect, SAML, or a reverse proxy), the application keys of the companion apps, the key-file clients, groups and limits, and running behind a proxy.
---

SealSkin takes three kinds of client.

| | Web sign-in | Application key | Key file |
| --- | --- | --- | --- |
| Clients | The web app at `https://<server>/` | Browser extension and mobile app, as companions of the web app | Browser extension and mobile app with a configuration file |
| Who the user is | Root's application key, an identity provider, or a reverse proxy says | A key the user made in the web app names them | The user's RSA key signs every request |
| Transport | HTTPS, with a certificate the browser trusts | HTTPS, with a certificate the device trusts | HTTPS, or encrypted payloads over HTTP on the API port |
| Reaches | Every node of a [cluster](cluster.md) | Every node of a cluster | The one server in the configuration file |

The key-file clients work as they always have and are described in
[Getting started](start.md). **Key Files** under Sign In in the dashboard, or
`SEALSKIN_LEGACY_AUTH=false` on every node, turns them off, with their
encrypted API and the generated `admin.json`; the companion apps then connect
with [application keys](#application-keys), a user made in the dashboard is
sign-in-only, and administrators come from the provider's group or a group's
Administrator switch, with the root key as the way in without one. Setting up
a server is therefore: sign in with the root key, configure the provider under
Sign In, sign in through it as an administrator, then switch key files off
there. The rest of this page is the web sign-in and the keys.

## What the web sign-in needs

* **A trusted certificate.** The web app signs in with a cookie, which a
  browser only keeps for an origin it trusts.
* **The application's web client, from its image.** A session's page is
  the Selkies web client. Served by the container it would be code of the
  image running on the web app's origin, next to the sign-in cookie, so the
  server takes the client out of the image instead, once per image, after
  each pull, and serves it at `/<session id>/` itself; the container answers
  the session's API alone, and nothing it answers may run as a page. The
  images of [linuxserver.io](https://www.linuxserver.io/) keep the client
  under `/usr/share/selkies`; `SEALSKIN_WEB_CLIENT_PATH` names the directory
  for an image that keeps it elsewhere. A session of a web sign-in whose
  client the server could not export does not open. The exported client is
  still the image's code, which its publisher wrote, so where it is served
  on the web app's origin it runs with the viewer's sign-in.

Session isolation keeps it off that origin. It is off until
`SEALSKIN_SESSION_DOMAIN` or `SEALSKIN_SESSION_HOST` names where sessions
open, or `SEALSKIN_SESSION_ISOLATION=true` asks for it. With it every
session of a web sign-in is then served on an origin of its own,
`<session id>.<session domain>`, and nowhere else, so it shares no storage,
cookies, or service workers with the web app or with other sessions. That
takes DNS resolving every such name to the server and a certificate covering
them, `*.<session domain>`, which a certificate authority issues over a DNS
challenge; `SEALSKIN_SESSION_DOMAIN` names the domain when sessions live
under another one than the web app. `SEALSKIN_SESSION_HOST` serves them all
on [one more name](reverse-proxy/index.md#one-name-for-all-sessions) instead,
which takes no wildcard and keeps them apart from the web app, though not
from each other. With isolation on and no such name
that the browser reaches, a session does not open, and the web app says what
it needs. A collaboration room of a
web sign-in opens on its session's origin too. With isolation off
those sessions are served on the web app's origin, which trusts the publisher
of every installed image with its viewers' sign-ins.

## The built-in administrator

The first start of a server writes the **root key**, an application key of
the built-in administrator `admin`, to `/config/root_key`. Open the web app
and paste it into the **Root key** field: you are signed in as `admin`, an
administrator with no settings. Then delete the file; the server keeps only a
hash of the key, with every other application key in
`cluster/application_keys.yml`. The key file the same first start writes to
`/config/admin.json` is the same account's for the key-file clients, so the
desktops, files, and keys of `admin` are one set whichever way in you take.
`admin` has no identity provider, so their keys are the one kind the web
sign-in takes; any other user's key answers that it signs the companion apps
in alone.

The root key is for setting the server up, for a server with one
administrator and no provider, and for when the identity provider is away:
once a provider is configured, the sign-in page offers the providers alone,
and the key field is reached by adding `#root` to the web app's address,
`https://<server>/#root`. Set `SEALSKIN_ROOT_KEY` to choose the key yourself,
as from a secret manager; it is kept as the key of `admin` named
`environment`, replaced there when the value changes and dropped when the
variable goes. Five wrong keys from one address within a minute close the
form to that address until the oldest ages out. A sign-in with the root key
has no time limit, so a server with one administrator asks for it once per
browser: it lasts until it is signed out, the key it was made with is revoked,
replaced, or expires, or the node's root sign-in is switched off, and the
browser keeps its cookie across restarts. Opening the web app hands the
browser a cookie with a new token at most once a day, which keeps it from
reaching the end browsers put on a cookie. Signed in, `admin` can make
further keys under **Application Keys** in Settings like any user, and those
sign in both the web app and the companion apps.

Once your administrators sign in through a provider (`SEALSKIN_SSO_ADMIN_GROUP`
or a group with the **Administrator** switch), `SEALSKIN_ROOT_SIGN_IN=false`
switches the root key off on a node's web sign-in: its sign-in page no longer
offers it and the server refuses it. Hiding the field is not what protects
the key, the hash and the lockout are; the switch is for a deployment that
wants no password-like sign-in at all. It is set per node, so if the provider
is ever gone, restart the node with the variable unset and sign in with the
key again. The Sign In panel warns when the key is off and no provider group
names administrators.

## Application keys

The browser extension and the mobile app are companions of the web app: a
user signs in on the web, opens Settings, and under **Application Keys**
makes a key for each device, named after it, which the server shows once:
`ssk_<id>_<secret>@<host>:<port>`, the server's address after the `@`, as
text and as a QR code. The app's connection page takes that key, pasted or,
on a phone, scanned, and is signed in as the user, with everything the web
app allows them, on every node of a cluster. The tab lists each key with when it was made, when it expires,
and when and from which app it was last used, and revokes it; the
Users table of the dashboard shows an administrator every user's keys with
the same. Deleting a user deletes the keys. The server keeps only a hash of
each key, so a key that is lost is made again, never recovered.

A key is a bearer: the app sends it in the `Authorization` header over HTTPS
to the session port, with no handshake and no encrypted envelope, so the
device has to trust the server's certificate. The apps reach the node under
`/companion/`, where the pages and the API are the web app's own and nothing
but a key signs in, so a reverse proxy that signs users in
[passes that path raw](reverse-proxy/sign-in.md#the-companion-apps), or
does not, where the deployment is to be web only.
Key management stays on the web: a key cannot make or revoke keys, so a key
that leaks cannot spread, and revoking it from the web always wins.

What the keys may do is set per user and group, under the same rules as the
[other settings](#groups-switches-and-limits), and binds administrators too:

| Setting | Effect |
| --- | --- |
| **Allow Application Keys** | Off, the user can neither make nor use keys; the apps are refused with `disabled`. |
| **Apps that may use application keys** | Which of the Chrome extension, the Firefox add-on, the Android app, the iOS app, and anything else may use the user's keys. Each app names itself in the `X-SealSkin-App` header and nothing checks the name: this is a convenience, not a lock. A group that names any apps narrows the user's own list to those. |
| **Days an application key lives** | The longest lifetime a user may choose when making a key; the default sets none, and a key then never expires. |
| **Hours after the last web sign-in at which application keys sleep** | A dormancy rule: when the user's last web sign-in is older than this, their keys sleep until they sign in on the web again. |
| **Application Keys Sleep When the Web Sign-In Ends** | The other dormancy rule: the keys work while the web sign-in the provider or the proxy granted lasts, by its own clock, and sleep as soon as it ends, as when the provider announces a logout. Signing out of the web app does not do it: the keys then work until the sign-in would have ended. |

A sleeping key answers `dormant`. The app shows **Sign in on the web** and
opens the web app with `?wake=1`; the sign-in there, or the browser's
sign-in that still holds, counts as the user's sign-in now, which wakes the
keys, and the web app says so over its home page with a way back to the app.
Both rules read the user's web sign-ins as the server records them on the
user: the time of the sign-in and until when it lasts, which an OpenID
Connect refresh moves on. The keys of `admin` never sleep, since their web
sign-in is a key.

## Landing on the provider

With one provider configured, the web app can skip its own sign-in page: set
`SEALSKIN_AUTO_SIGN_IN=oidc` or `saml`, or choose the provider under
**Landing** in the Sign In panel, and a signed-out browser is sent to the
provider at once. The page a user sees to sign in is then the provider's
own. A provider that refuses or fails sends the browser back with the reason,
and the page shows it with the sign-in page instead of going to the provider
again, so a broken provider never bounces the browser back and forth.

To reach the server's own sign-in page anyway, with the root key field, add
`#root` to the web app's address: `https://<server>/#root`. The same fragment
asks for the root key where a reverse proxy already signs the browser in.

## OpenID Connect

Register SealSkin with the provider as a confidential client (a public one
works with no secret) using the authorization code flow, with the redirect URI
`https://<server>/api/auth/oidc/callback` as the browser reaches the web app,
then set `SEALSKIN_OIDC_ISSUER`, `SEALSKIN_OIDC_CLIENT_ID`, and
`SEALSKIN_OIDC_CLIENT_SECRET`. SealSkin uses PKCE. Where the provider issues
refresh tokens (the `offline_access` scope on some providers, set in
`SEALSKIN_OIDC_SCOPES`), SealSkin checks the sign-in with it every minute
while it is in use and takes the user's groups as the provider names them then,
and asks for the user's application keys while the web app is closed (see
[When somebody leaves](#when-somebody-leaves));
otherwise the sign-in ends when its ID token expires, which some providers
issue for minutes (Authentik's last five). **Test** under **Sign In** says
whether the provider takes the client ID and secret, whether it offers
`offline_access`, and whether the scopes ask for it. When a
sign-in comes back that short, the server logs a warning and **Test** advises
the scope. Some providers ignore `offline_access` unless the sign-in asks for
consent, as the standard has it: `SEALSKIN_OIDC_CONSENT=true`, in the
environment alone, asks at every sign-in. Register
`/api/auth/oidc/backchannel-logout` as the back-channel logout URL, or
`/api/auth/oidc/frontchannel-logout` as the front-channel one, for a logout at
the provider to end the sign-in at once.

## SAML

Set `SEALSKIN_SAML_METADATA_URL` to the provider's metadata, and register
SealSkin with the provider from `https://<server>/api/auth/saml/metadata`: its
entity ID is that URL, assertions go to `/api/auth/saml/acs` over HTTP-POST,
and single logout to `/api/auth/saml/slo`. The provider signs the response or
the assertion; encrypted assertions are not supported. The signature may be
RSA, ECDSA, or ML-DSA-44, -65, or -87 (the post-quantum signature, with or
without a `SignatureContext`); SHA-1 is refused. The
metadata may carry several signing certificates, an ML-DSA one beside a
classical one while the provider moves over, and each is tried in turn; where
none made a signature, the metadata is read again, once a minute at most, so a
signing key the provider exchanged is taken without a restart. A
logout request by redirect may name an ML-DSA `SigAlg` as well. The sign-in
lasts until the assertion's `SessionNotOnOrAfter`, or, where the provider
sends none, for `SEALSKIN_SSO_MAX_AGE_SECONDS`, and ends sooner when the
provider sends a signed logout request.

Both protocols reuse the provider's own session, so a user signed in there
goes straight through. `SEALSKIN_SSO_FORCE_LOGIN=true` makes the provider ask
for credentials every time. Every sign-in through a provider ends after
`SEALSKIN_SSO_MAX_AGE_SECONDS` at the latest.

## A reverse proxy that signs users in

Where a proxy in front of SealSkin authenticates users, as Authelia and
Authentik do in forward-auth mode, SealSkin takes the user from the header
the proxy sets:

```
SEALSKIN_TRUSTED_PROXIES=10.0.0.5
SEALSKIN_PROXY_AUTH_USER_HEADER=Remote-User
SEALSKIN_PROXY_AUTH_GROUPS_HEADER=Remote-Groups
```

There is no sign-in step: the web app opens signed in. The headers are
believed only from an address in `SEALSKIN_TRUSTED_PROXIES`, and only while
the server finds that the proxy sets them itself rather than passing on what
a visitor sends, which it checks by asking its own public address.
[A proxy that signs users in](reverse-proxy/sign-in.md) describes the check,
what to let through, and signing out.

## Who a sign-in is

The user is the value of `SEALSKIN_SSO_USERNAME_CLAIM` (`preferred_username`,
or the SAML attribute `username`, else the NameID), or of the proxy's header.
An OpenID Connect claim the ID token leaves out is read from the provider's
UserInfo endpoint, and a SAML attribute is named by its `Name` or its
`FriendlyName`. Where both protocols are set up and name them differently,
`SEALSKIN_SAML_USERNAME_ATTRIBUTE` and `SEALSKIN_SAML_GROUPS_ATTRIBUTE` name
the SAML attributes on their own.
It has to be a valid SealSkin user name (letters, digits, `_`, `-`, at most
128 of them, and not starting with `sealskin_`); choose a claim users cannot
set for themselves at the provider.

Who may sign in at all is the provider's rule, not SealSkin's: an access
policy at Authelia or Authentik, the organizations in Dex's connector, the
users assigned to the application at Okta or Entra. SealSkin sees only the
accounts the provider signs in, and the settings below say what becomes of
them; nothing in the dashboard shows the provider's rule, so keep it where
the provider is configured. Where the provider admits everyone with an
account there, `SEALSKIN_SSO_CREATE_USERS=false` or the hold below is what
keeps strangers out.

* A name with no user gets one, with the default settings, unless
  `SEALSKIN_SSO_CREATE_USERS=false`, which refuses the sign-in and tells the
  user to ask for an account. A user created this way is held until an
  administrator places them in a group or approves them, unless
  `SEALSKIN_SSO_HOLD_NEW_USERS=false` (see
  [Groups from the provider](#groups-from-the-provider)).
* The first sign-in through each protocol binds the user to the provider's
  account, and another account naming the same user is refused from then on.
* Members of `SEALSKIN_SSO_ADMIN_GROUP` sign in as administrators, and the
  Users table marks them **Administrator**. The names of key-file
  administrators and `admin` are refused.
* The groups the provider names (`SEALSKIN_SSO_GROUPS_CLAIM`, or the proxy's
  groups header) put the user in the SealSkin groups of the same names, and in
  every group that lists one of them under **Identity provider groups**. They
  are read again at each sign-in and each refresh, so leaving a group at the
  provider leaves it here. [Groups from the provider](#groups-from-the-provider)
  has the whole of it.

These settings can also be written for the whole cluster, in the dashboard
under **Sign In**, where they take precedence over each node's
environment. The OpenID Connect card has a list of providers, each with a hint
for its settings; the list on the reverse proxy card fills in the headers of
the provider chosen. OpenID Connect, SAML, and the reverse proxy each have a
**Test**, which saves the card and then asks the provider, or checks the
proxy. The client secret is better left in the environment of the nodes that
sign users in: what the dashboard writes goes to the shared store, encrypted
only where `SEALSKIN_STORE_KEY` is set.

When a sign-in ends, by signing out, by a logout at the provider, or because
the provider no longer lets the user in, the web app is gone and the sessions
run on. Each still answers the browser it was opened in, by a cookie of its
own, and an application key goes on with the groups of the last sign-in or
refresh, unless a [rule](#application-keys) puts it to sleep (see
[When somebody leaves](#when-somebody-leaves)). To shut a user
out of all of it, make the user inactive in the dashboard. That ends an
administrator's rights as well where the provider's group or a SealSkin group
gave them; one with the switch **Administrator** has to lose that first. The
keys, web sign-ins, and key files of an inactive user are refused. Their
sessions and rooms then refuse everyone who holds a link or a cookie to them,
guests included, and pages that are open are closed within a minute. The
sessions run on, for an administrator to stop under **Active Sessions** or for
the user made active again. Closing an open page takes an image whose Selkies
offers `DELETE /api/sessions/<id>`; of an older one, stop the session.

A provider flow, and the sign-in it makes, live on the node that started
them: with several frontends behind one name, the proxy has to keep a
browser on one node (sticky sessions), or users signed in on one answer 401
on the next. A provider's user named like an existing key-file user is that
user, with that user's home directories; the provider's user named like an
administrator or `admin` is refused.

## When somebody leaves

With an OpenID Connect sign-in that holds a refresh token, an open web app
follows the provider within a minute, and behind a reverse proxy it follows
the proxy at every request. With SAML, or without a refresh token, it keeps
the groups of the sign-in until the sign-in ends or the provider sends a
logout. An application key goes by
the groups the server last kept for its user, and how old those may be depends
on the web sign-in:

* While an OpenID Connect sign-in with a refresh token lasts on the node the
  key reaches, a key used with the web app closed has the server ask the
  provider again once its last answer is 15 minutes old. A group left there is
  then lost to the key too. The request waits for the answer for at most three
  seconds and otherwise goes by the groups kept, the next one by the answer. A
  provider that is down takes nothing away. This does not lengthen the web
  sign-in.
* Once that sign-in ended, there is nothing left to ask with, and the key goes
  on with the groups last kept. It ends after `SEALSKIN_SSO_MAX_AGE_SECONDS`,
  12 hours unless set, or sooner where the provider says so or refuses the
  user. The same holds for sign-ins by SAML or a reverse proxy, for a provider
  that gives no refresh token, and for a key used on another node of a cluster
  than the sign-in.

So when somebody leaves, make the user inactive or revoke their keys. To have
that happen by itself, set **Hours after the last web sign-in at which
application keys sleep** on the groups that matter, the administrators' first:
their keys then wait for a new sign-in, which brings the groups as they are
then and which the provider refuses to an account that is closed.

## Groups from the provider

A SealSkin group carries the switches, limits, pools, app access, and PRoot
Apps catalog its members get, and the provider's groups decide who is in it.
With groups `devs` and `editor` made in the dashboard, a user the provider
puts in `devs` is in SealSkin's `devs` at every sign-in with no further setup.
Where the provider's names differ, each group's **Identity provider groups**
field lists the provider groups whose members are in it, so `editor` can be
fed by `okta-content-team`, and one provider group can feed several SealSkin
groups. A group that sets **Administrator** makes its members administrators,
beside `SEALSKIN_SSO_ADMIN_GROUP`. Groups an administrator attaches to the
user by hand are kept and combined with the provider's, so membership can be
granted here as well as there.

A user the sign-in creates who lands in no group is **held**: signed in, but
told to wait for an administrator and refused everything else. The dashboard
marks such users **Awaiting a group** in the Users table. **Approve** asks
which groups to place them in and shows the groups the provider named. A user
is also let in, with no approval, once the provider names a group that is
theirs here, or `SEALSKIN_SSO_ADMIN_GROUP`. Approved with no group chosen, the
user is in `default` (see [The default group](#the-default-group)). With
`SEALSKIN_SSO_HOLD_NEW_USERS=false` a new user is put in `default` at once;
users held before stay held until approved, so turning the setting off lets
nobody in by itself. Where the provider sends no groups and every account should
be looked at first, `SEALSKIN_SSO_CREATE_USERS=false` refuses unknown names
instead, and the administrator creates each user in the dashboard, with no
key, before their first sign-in binds the account.

## The default group

A user in no other group is in `default`, a group with no file: it is the
user's own settings, which are the server's defaults where the user's record
sets nothing (GPU, VPN, persistent storage, and application keys allowed; no
limits), and it is listed in the Groups table so that what such a user gets is
in plain view. It cannot be edited or deleted; to change what a user in it
gets, place them in a group or edit the user. Applications, VPN profiles, and
pools may name `default` beside the other groups to reach exactly the users in
no group, where `all` reaches everyone. No group file may be named `default`,
`all`, or `none`.

## Groups, switches, and limits

A user's own settings apply while the user is in no group (`default`). A user
in groups gets each setting from the groups that set it:

* A **switch** (active, administrator, persistent storage, public sharing,
  GPU, GPU sharing, VPN profiles, template editing, moving home directories,
  application keys and whether they sleep with the web sign-in, the three home
  page switches, and the two hardening switches) takes its restricting value
  when any group gives it that. One group that denies the GPU outweighs any
  number that allow it; one group that turns hardening on outweighs any that
  turn it off.
* A **limit** takes the smallest value any group sets.
* A setting no group sets stays the user's own.

A group leaves a setting alone by not setting it, which is how a group that
only grants one thing is written.

| Limit | Meaning |
| --- | --- |
| `session_limit` | Sessions at once, counted on every node. |
| `session_cpus`, `session_memory_mb` | Cap on each session's container, below what the app or its template asks. |
| `session_hours` | A session this old is stopped. |
| `session_idle_minutes` | A session nobody has had open for this many minutes is stopped. A session left open in a tab counts as open, and so does one whose image does not report its connections. |
| `allowance_hours`, `allowance_period` | Session hours per day, week, or month (UTC), weighted by the [pool's cost](cluster.md#pools). A user out of allowance starts nothing new. |
| `storage_limit` | Gigabytes in the user's directories on a node, walked again once 15 minutes old, with uploads counted as they land; at the limit, uploads and persistent launches are refused. |

A negative limit is no limit. Administrators are under none.

An [application template](administration.md#app-templates) may set
`session_hours` and `session_idle_minutes` for the sessions of the
applications that use it. Where it sets one, that value is the session's
limit in place of the user's and their groups', whether smaller or larger,
and a negative one is no limit even where a group sets one; where it sets
none, the user's and groups' apply as above. A session keeps the values the
template held when the application started: an edit of the template reaches
the sessions started after it, and an application a collaboration room
restarts. A room is held to the limits of the application it shows, so a
swap to an application of another template brings that template's limits,
measured from the start of the session. The other limits are the user's and
groups' alone, and administrators stay under none.

## Behind a reverse proxy

A proxy in front terminates TLS for the web app's name and the session
names and passes WebSockets; SealSkin is told how browsers reach it:

```
SEALSKIN_PUBLIC_URL=https://sealskin.example.com
SEALSKIN_SESSION_DOMAIN=example.com
SEALSKIN_TRUSTED_PROXIES=10.0.0.5
```

[Behind a reverse proxy](reverse-proxy/index.md) has the whole of it, with
configurations for SWAG, Traefik, Nginx Proxy Manager, and Caddy, and for
Authelia and Authentik as the identity provider.

The API port, `8000`, serves key-file clients over plain HTTP and never the
web sign-in; leave it unpublished where only the web app is used.
