---
title: Troubleshooting and FAQ
description: Certificates, Firefox and mobile requirements, the Docker socket, GPUs, storage, and other things that go wrong.
---

## Connecting

<details>
<summary>The dashboard says "Server unreachable" right after I imported my configuration.</summary>

With a self-signed certificate the browser refuses the served UI until you
have accepted the certificate once. Click **Open server**, accept it in the
tab that opens, then **Retry**. Browsers forget an accepted self-signed
certificate after a while; when that happens to a server the extension has
reached over HTTPS, it shows **Secure connection failed** instead of quietly
loading the interface over plain HTTP. Accept the certificate again, or
choose **Continue without TLS**. If the address or ports are wrong, **Change
connection** takes you back to the connection page. Check that the session
port is reachable from where you are (`curl -k https://<server>:8443/`).
</details>

<details>
<summary>The extension says "Weaker connection refused" or "Server answer refused".</summary>

The extension checks the server's answer to its end-to-end encryption
handshake before it sends anything. **Weaker connection refused** means the
server answered with the older handshake, the one without ML-KEM-768, though
this browser has used the newer one with it before or its key file asks for it
(`"e2ee": 2`): the server was rolled back to an older SealSkin release, or
something between you and the server is replaying its old answers. **Server
answer refused** means the answer was not signed with the server key in your
configuration, or does not match what the extension sent: the server was set
up again with a new key, or something is tampering with the connection.

Neither goes away by accepting a certificate. Ask your administrator which
release the server runs and for its current key file, then choose **Change
connection** and import that file. Importing it makes the extension forget the
handshake it had used with that server, and the file's `e2ee` decides from then
on ([architecture](architecture.md#encryption-and-authentication)).
</details>

<details>
<summary>Login fails with "Failed to fetch".</summary>

Either nothing answers on the ports in your configuration, or the TLS
certificate is expired. The server logs an error at start-up when the proxy
certificate has expired and warns two weeks ahead; the dashboard shows the
same warning. Renew the certificate (the docker-sealskin installer can renew
a Duck DNS one) and restart the container.
</details>

<details>
<summary>Firefox never connects, Chrome works.</summary>

Firefox does not allow extensions to talk to a server with an untrusted
certificate and has no HTTP fallback. Use a trusted certificate, for example
the Let's Encrypt one the installer obtains through Duck DNS, and make sure
the extension's server address is that hostname, not an IP.
</details>

<details>
<summary>The mobile app shows a blank page or "Server unreachable".</summary>

The Android and iOS WebViews reject self-signed certificates and block mixed
content, so the served UI only loads over HTTPS from a certificate the
device trusts. There is no fallback. Once the certificate is trusted, the app
behaves like the extension.
</details>

<details>
<summary>The server says "HOST_URL" in admin.json.</summary>

`HOST_URL` was not set when the container was first started. Open the file
and replace the string with your server's hostname or IP before importing
it. Or set `HOST_URL`, delete `admin.json` and the `keys/admins/admin` file,
and restart to have both made again with a new key, which happens only where
`keys/admins` holds no other administrator.
</details>

<details>
<summary>I lost admin.json.</summary>

The server only keeps the public key. If `admin` is the only file in
`/config/.config/sealskin/keys/admins`, remove it and restart: a new key pair
and `admin.json` are created, and the account keeps its desktops and its root
key. If there are other administrators, one of them makes a new administrator
in the dashboard under **Admins**; the server writes no new `admin.json` then.
</details>

<details>
<summary>The client says "Update required".</summary>

The extension or app speaks a different bridge protocol version than the UI
your server serves. Update whichever is older; the served UI is updated by
updating the server image.
</details>

## Sessions

<details>
<summary>A launch fails with a Docker error.</summary>

The server needs the Docker socket and the right to use it. If the error is
a permission denied on `/var/run/docker.sock`, make the socket group-writable
on the host (`sudo chmod g+rw /var/run/docker.sock`) and restart the
container. `docker logs sealskin` shows the exact error from Docker.
</details>

<details>
<summary>A launch times out waiting for the container.</summary>

The container started but did not answer HTTP within a minute. Usually the host
is out of memory or its disk is slow, or the server cannot reach the
container's IP. The server and its sessions must share a Docker network;
the server uses the network it finds itself attached to, or joins each
session's own network where `SEALSKIN_SESSION_SUBNETS` is set.
</details>

<details>
<summary>"Nvidia runtime error on host."</summary>

Install the `nvidia-container-toolkit`, v1.20.1 or higher, and register it
with Docker. NVIDIA support needs the proprietary driver 580 or newer with
`nvidia-drm.modeset=1`; the toolkit's refresh service creates
`/dev/nvidia-modeset` at boot, so a headless host needs nothing more.
</details>

<details>
<summary>No GPU is offered in the launcher.</summary>

Three things have to line up: the server detected the GPU at start-up (the
dashboard lists detected GPUs), the user's settings allow GPU access, and
the application declares support for that GPU type (`nvidia_support` or
`dri3_support` in the store entry). Restart the container after installing
drivers so detection runs again.
</details>

<details>
<summary>Files I put in the session are gone after it stops.</summary>

Cleanroom sessions are deleted with the session. Use a home directory (or
**Auto**) and put files in `Desktop/files`, which is your shared files
directory and survives every session. Sending a file to a running session
from the launcher also places it there.
</details>

<details>
<summary>The session opens but the clock is wrong.</summary>

The client sends your browser's time zone with every launch and the
container's `TZ` follows it; failing that, the server's own `TZ` applies. Set
`TZ` on the sealskin container for a sensible default.
</details>

## Server

<details>
<summary>Can I run SealSkin behind my existing reverse proxy?</summary>

Yes. The proxy terminates TLS for the web app's name and passes WebSockets;
SealSkin's own Caddy stays behind it and keeps routing and authenticating
every session request. With session isolation it also serves the session
names, `<session id>.<domain>`, which takes a wildcard certificate, or
[one more name](reverse-proxy/index.md#one-name-for-all-sessions) for them
all, which does not. The
proxy can also sign users in.
[Behind a reverse proxy](reverse-proxy/index.md) has configurations for
SWAG, Traefik, Nginx Proxy Manager, and Caddy, with Authelia and Authentik.
</details>

<details>
<summary>Does the container have to be named sealskin?</summary>

No, but it needs a name that stays: the server's records are kept under it,
unless `SEALSKIN_NODE_NAME` is set. The server inspects its own container to
translate the paths it sees (`/config`, `/storage`) into the host paths Docker
needs for session volumes, to learn the externally mapped ports it writes into
configuration files, and to attach sessions to its network. It finds itself by
its host name, so under another name leave `hostname` out or set it to the
container's name.
</details>

<details>
<summary>I edited a YAML file by hand and nothing happened.</summary>

The watcher reloads a file when it changes on disk, with a short debounce.
Check the log for a parse error. A broken file is passed over with a message:
a user or a group whose file is broken is gone until the file is mended. Files
whose name starts with `.` are ignored, and
`SEALSKIN_WATCH_CONFIG_FILES=false` disables the watcher altogether, in
which case a restart picks up the edit.
</details>

<details>
<summary>How do I move to a new server key or a new certificate?</summary>

Replace `ssl/proxy_cert.pem` and `ssl/proxy_key.pem` and restart for a new
certificate; clients need nothing. Replacing `ssl/server_key.pem` changes
the server public key that every client with a key file has stored, so those
users have to import a new configuration file (the **Export Config** of an
already-updated client or a new file from the Users panel). Clients with an
application key need nothing.
</details>

<details>
<summary>Where are the logs?</summary>

`docker logs -f sealskin`. `SEALSKIN_LOG_LEVEL=DEBUG` makes the server
considerably more talkative. Caddy logs errors only.
</details>

## Getting help

Search the [issues](https://github.com/selkies-project/sealskin/issues) and
ask on the [LinuxServer.io Discord](https://discord.com/invite/linuxserver).
Problems with a specific application image belong with that image's
repository; problems with the container packaging belong with
[docker-sealskin](https://github.com/linuxserver/docker-sealskin).
