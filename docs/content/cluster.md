---
title: Clusters
description: Running SealSkin on several servers, with shared users and applications, pools of nodes, placement, home directories that move, and a lab to try it in.
---

One SealSkin server is a cluster of one. Add servers and they become
**nodes** of the same cluster: they share users, groups, applications, and
templates, a user signed in at one node starts sessions on any of them, and
nothing is a master. This page is how that works and how to set it up; the
last section builds a cluster on one machine to try it.

Clusters serve the [web sign-in](signin.md). A key-file client (the browser
extension or mobile app with a configuration file) reaches the one node its
file names, and its sessions run there.

## Nodes and roles

Every node runs the same image. What a node does is its roles, set with
`SEALSKIN_NODE_ROLES`:

| Role | The node |
| --- | --- |
| `frontend` | Serves the web app, signs users in, and proxies their sessions to the node that runs them. |
| `runtime` | Runs sessions, in Docker or Kubernetes. |

The default is both. A node with only `runtime` needs no public name and no
published session port: browsers never reach it, the frontends do. One with
only `frontend` needs no Docker socket. A node
that joined a file store's cluster to run sessions alone keeps the roles,
pool, and approval it was admitted with, whatever it is started with later:
to make it a frontend, remove it in the dashboard and
[join it again](#suspending-and-removing) with a new code.

A node is its name: `SEALSKIN_NODE_NAME`, else the name of its container in
Docker, else the host name. Give every node one of its own. The other nodes
know it by the record it publishes under that name: its server key
(`/config/ssl/server_key.pem`), its roles, the address of its **peer
listener**, and the certificate the listener serves. A node started again
with an empty configuration directory but the same name and storage
publishes a new key and is the same node. A single server whose name changed,
as the host name of a recreated container does when nothing pins it, takes
over the record of its earlier name and says so in its log. In a cluster of
several nodes, or with a bucket, a node under a new name is a new node, so set
`SEALSKIN_NODE_NAME` there.

## What nodes need from the network

* Every node reaches every other node's peer listener, `SEALSKIN_PEER_PORT`
  (`8444`), at the address the node advertises in `SEALSKIN_NODE_ADDRESS`
  (`host:port`; by default the host of `HOST_URL`).
* Browsers reach the frontends' session port only.
* Behind an egress proxy, `NO_PROXY` names the other nodes
  ([Registries and proxies](registries.md#proxies-and-private-certificate-authorities)).

**Cluster** in the dashboard shows each node as answering or not, with the
reason the last attempt failed. "Signed for another node" means the address a
node advertises leads to a different node, as when a port forward points
elsewhere than expected: correct `SEALSKIN_NODE_ADDRESS` and restart it.

The peer listener carries the nodes' calls to each other and the session
traffic a frontend proxies. Each node issues itself an ECDSA certificate for
it on P-384 (a node that issued its certificate on P-256 keeps it until its
`peer_cert.pem` and `peer_key.pem` are deleted and it restarts), and an ML-DSA
one beside it where its Caddy loads that key (Caddy built with Go 1.27 or
later; the node tries it at each start). The listener serves the ML-DSA
certificate to a client that offers ML-DSA signatures, another node's current
Caddy or its server, and the ECDSA one to every other, such as a node on an
older Caddy, so nodes upgrade in any order. A TLS 1.2 client gets the ECDSA one
if it offers P-384, as browsers, OpenSSL, Go and Python do. A node trusts exactly
the certificates in the records of the approved nodes. Every call is signed
with the calling node's server key. Do not publish the peer listener beyond
the nodes. The certificate browsers see on the session and API ports is the
one `SEALSKIN_PROXY_CERT_PATH` names, which no browser takes in ML-DSA yet.

## The shared store

What the nodes share is a small set of objects: users and administrators
(`keys/`), groups, installed applications, application stores, templates,
PRoot Apps catalogs, and the cluster's own records (`cluster/`: nodes, pools, sign-in settings, home
directory locations, usage, and the hashes of the application keys). The
[object store page](object-store.md#what-is-in-the-bucket) lists all of them.
The store that holds them is the authority. Its records hold public keys and
hashes, and two kinds of secret: the OIDC client secret set in the dashboard
and the credentials of the [VPN profiles](vpn.md), encrypted where
`SEALSKIN_STORE_KEY` is set and written as they are without it.

`SEALSKIN_STORE_URL` chooses where it is:

| Value | The objects are |
| --- | --- |
| `file` (default) | The files under `/config/.config/sealskin` the server has always kept, [editable by hand](configuration.md). |
| `s3://<bucket>/<prefix>?endpoint=<url>&region=<region>` | In a bucket of any S3-compatible service that honors conditional writes, with `SEALSKIN_STORE_ACCESS_KEY` and `SEALSKIN_STORE_SECRET_KEY`. The [object store page](object-store.md) is how to set one up and what the nodes do with it. |

A node that joins with a join code keeps no store of its own: it reads and
writes the files of the node it joined through, over the peer listener. That
node holds the records, so it is the one to back up, and while it is away the
others keep running on the copy each keeps and nothing can be changed.

With a bucket no node holds the records. Every node keeps a copy of what it
reads, serves that while the bucket is unreachable, and looks for changes
every `SEALSKIN_STORE_POLL_SECONDS`; a node that changes something tells the
others to look at once. All nodes can be stopped and started again in any
order: each reads the bucket and finds its own sessions still running.

Two administrators changing the same record on two nodes never overwrite each
other unseen: the second write is refused, and the dashboard asks to reload.
A launch of a user with a session limit or an allowance holds a lease in the
store until the session is registered, so two frontends cannot admit one
user past the limit between polls.

## Adding a node

### With a join code

For a cluster whose store is the first node's files.

1. In the dashboard of the node that holds the records, open **Cluster**, pick
   the new node's pool under **Add a Node**, and choose **Create Join Code**.
   It shows two lines, good for an hour and for one node.
2. Start the new node with them:

   ```yaml
   environment:
     - SEALSKIN_JOIN_URL=alpha.example.com:8444
     - SEALSKIN_JOIN_CODE=3f9c2a71b0de.Jq0…
     - SEALSKIN_NODE_ROLES=runtime
     - SEALSKIN_NODE_ADDRESS=bravo.example.com:8444
   ```

The code is never sent: each side proves it holds it over the record it
sends, which is also how the new node knows it reached the right cluster
before any certificate is trusted. A request without a valid code is dropped,
so nothing waits for approval that an administrator did not start. The node
is approved as it joins, into the pool the code was issued for, and remembers
the cluster in `/config/.config/sealskin/node/join.yml`; the two variables can
be removed afterwards. While that file is there, the node keeps to the cluster
it names: another code and `SEALSKIN_STORE_URL` do nothing.

### With a bucket

Start the node with the same `SEALSKIN_STORE_URL` and keys and a name of its
own. It registers itself and is a member at once: whoever holds the bucket's
keys can write any record, so the keys are the admission. Give them to nodes
only. The [object store page](object-store.md) has the setup.

### Suspending and removing

**Suspend** takes a node out of placement and out of the others' trust; its
running sessions go on, unreachable through the frontends until it is
approved again. **Remove** deletes its record. A node that joined with a code
is out from then on, and the others answer it `403`. To join it again, stop it,
delete its `/config/.config/sealskin/node/join.yml`, and start it with a new
code; its home directories are still its own. A node of a bucket that is still
running registers again and is a member, so suspend it to keep it out.

## Pools

A pool is a named group of nodes. Each node is in one, `default` unless
`SEALSKIN_NODE_POOL` or an administrator says otherwise. A pool has:

* **Access.** An open pool takes anyone. A restricted pool takes
  administrators and the users and groups it names, or whose settings allow
  it. A pool a user's groups deny is closed to the user either way.
* **Cost.** What an hour of session spends of a user's
  [allowance](signin.md#groups-switches-and-limits), and separately what an
  hour of GPU session spends, so heavy nodes can drain it faster.
* **End sessions when the allowance is spent.** End the sessions of a user whose allowance runs out,
  instead of only refusing new ones.
* **Domain.** The domain the pool's nodes are named under, for your own
  reference; a node's names are set on the node.

## Where a session starts

A launch goes to one node:

1. A persistent home directory decides: the session starts on the node that
   holds it, or not at all while that node is away. A node or pool chosen
   against it is refused with the reason. The `auto-<app>` directory of a
   first launch lives where that launch landed; move the directory, or
   choose another, to start elsewhere.
2. Otherwise the candidates are the answering `runtime` nodes in pools open
   to the user, under their session cap (`SEALSKIN_NODE_MAX_SESSIONS`), and,
   for a GPU session, with a GPU free of a kind the session can use.
3. The one with the fewest sessions per CPU wins, launches under way counted,
   the node the user is signed in at on a tie. The launcher can name a pool or a node instead.

The frontend forwards the launch to that node and proxies the session from
it. The session's credentials never leave the node that runs it.

### GPUs

A session shares the GPU it is given with any other session on it: the device
is exposed whole, and SealSkin does not isolate one session's use of it from
another's. What it controls is who gets one:

* **Allow GPU Access** says whether a user's sessions may use a GPU.
* **Allow Sharing a GPU with Other Sessions**, turned off, gives each of the
  user's GPU sessions a GPU no other session is on, and keeps others off it.
* `SEALSKIN_NODE_GPU_SLOTS` caps the GPU sessions of a node.
* A restricted pool keeps GPU nodes for the groups that should have them.
* A launch asks only for kinds of GPU, NVIDIA or Intel/AMD (DRI3), the
  application supports, and a launch forwarded to another node gets a GPU
  there of the kind it asked for. A node of an earlier version does not tell
  the kinds of its GPUs, so a launch forwarded to it asks for any GPU it has.

Each node tells the others the kind of each of its GPUs, so the launcher
lists the GPUs of every answering node open to the user, each by its model
where its node can name it: **Any NVIDIA GPU** or **Any Intel/AMD GPU**
starts the session on whichever node has a free GPU of that kind, and a GPU
named with its node starts it on that node. Two GPUs of one kind can differ
widely in speed, so a session that needs a fast one names it.

A node offers an NVIDIA GPU only where its Docker can give it to a container:
through the `nvidia` runtime, or as a CDI device. Where it cannot, the node's
row under **Cluster** says so. The server looks when it starts, so start it
again after installing the NVIDIA Container Toolkit.

Two settings shape what a node offers:

* `SEALSKIN_NODE_GPUS` lists the devices the node offers sessions, such as
  `/dev/dri/renderD129`, or on Kubernetes the option's name; the others stay
  for the host.
* `SEALSKIN_NODE_GPU_PREFER`, `nvidia` or `dri3`, is the kind a launch that
  asks for any GPU gets on the node while one of that kind is free, such as
  a discrete card ahead of the processor's.

The server warns at startup of a kind it does not know and of a device in
`SEALSKIN_NODE_GPUS` that none of its GPUs is.

## Home directories

A home directory lives on one node. The cluster records which
(`cluster/homes/<user>.yml`), sessions that mount it start there, and the file
manager reaches it through any frontend. A public link to a file in it is
made and served by that node alone: sign in there to share one. A new home
directory is created on the node placement picks.

**Moving** a home directory sends it to another node: stop the sessions using
it, then choose **Move** beside it in the dashboard, for any user, or a node
under **Move storage** in the launcher, for your own, where the switch **Allow
Moving Home Directories Between Nodes** allows. The directory is streamed over the peer listener, and only when the other node
has all of it does the record change and the original go. Until then launches
into it and changes to its files are refused, and closing the page does not
stop the move.

## Shared files

Each user's shared files, mounted at `Desktop/files` in every persistent
session, are the same on every node. With a second node in the cluster
(`SEALSKIN_FILES_SYNC=auto`), the store holds them under `files/<user>/`. A
session starts at once over the node's copy, which catches up from the store
in the background as the session comes up; a launch that opens a file from
the directory fetches that one file first. A node sends what changed when
the session stops and every few minutes while it runs. The last
writer of a file wins; when two nodes changed the same file before either had
the other's version, the one sent first keeps the name and the other is kept
beside it as `<name>.conflict-<node>`. Files over 512 MB stay
on their node. With `SEALSKIN_STORE_KEY` set on every node, the files are
[encrypted in the store](object-store.md#encrypting-the-users-files), each
user under a key of their own.

## PRoot Apps catalogs

The record of a [catalog](administration.md#proot-apps) is shared; its
content is not. Every node fetches the packages itself, for its own
architecture, when the record changes and, for a catalog with auto update,
on the auto-update interval, so a session finds the same catalog on whichever
node it starts, and a node that is away catches up when it is back. The
dashboard shows the state of the copy on the node it is served from.

## Limits across nodes

Limits are counted over the whole cluster from what the nodes last told each
other, which they do every `SEALSKIN_PEER_POLL_SECONDS` and again just before
a launch is checked. A node that is away counts with the sessions it last
reported, so losing sight of a node never frees a slot. Usage is written to
the store every `SEALSKIN_USAGE_FLUSH_SECONDS`, so an allowance can be
overrun by about that much.

## The audit log

Every node keeps a log of what was done on it, one JSON line per event, in
`/config/.config/sealskin/node/audit/<day>.log`: sign-ins and refused root
keys, launches and stops, nodes that joined, and every administrative
change with the administrator who made it. **Audit Log** in the
dashboard reads the logs of all answering nodes together, newest first, with
a search, a day or a range, and an export as CSV or JSON; the
[API](api.md#cluster) behind it is `GET /api/admin/cluster/audit`. The files
are kept until you delete them.

## What is not built yet

* A runtime node behind NAT, reached through a relay, and sessions that
  bypass the frontend. Today every frontend has to reach every runtime node's
  peer listener.
* Key-file clients that reach more than the one node in their configuration
  file. The browser extension and the mobile app reach every node with an
  [application key](signin.md#application-keys) instead.
* Public share links for files on a node other than the one the link names.
* Meta-app home templates, which stay on the node they were made on.
* Moving a running session between nodes. Stop it, move the home directory,
  start it again.

## A lab on one machine

Two nodes on one Docker host are enough to try everything on this page. Build
or pull the image, then start the first node:

```bash
docker network create sealskin-lab
mkdir -p lab/alpha/config/ssl lab/alpha/storage lab/bravo/config lab/bravo/storage
cp fullchain.pem lab/alpha/config/ssl/proxy_cert.pem      # a certificate for <your name>
cp privkey.pem   lab/alpha/config/ssl/proxy_key.pem
docker run -d --name alpha --hostname alpha --network sealskin-lab \
  -e PUID=$(id -u) -e PGID=$(id -g) -e SEALSKIN_PUID=$(id -u) -e SEALSKIN_PGID=$(id -g) \
  -e HOST_URL=<your name>:8443 \
  -e SEALSKIN_NODE_NAME=alpha -e SEALSKIN_NODE_ADDRESS=alpha:8444 \
  -p 8443:8443 -v $PWD/lab/alpha/config:/config -v $PWD/lab/alpha/storage:/storage \
  -v /var/run/docker.sock:/var/run/docker.sock lscr.io/linuxserver/sealskin:latest
cat lab/alpha/config/root_key
```

`<your name>` is a name with a certificate browsers trust, as the Duck DNS
certificate the [installer](start.md#with-the-installer-recommended) makes;
on a machine with no public name, `mkcert localhost` after `mkcert -install`
gives one for `localhost`. Sessions open on the same name, at
`/<session id>/`; only with
[session isolation](reverse-proxy/index.md#session-isolation) do they open on
names of their own, which the certificate then has to cover too. Open `https://<your name>:8443/`, sign in with the root
key, install an application under **App Stores**, and launch it.

Then, in the dashboard, **Create Join Code** under **Cluster → Add a Node**
gives a join code; start the second node with it:

```bash
docker run -d --name bravo --hostname bravo --network sealskin-lab \
  -e PUID=$(id -u) -e PGID=$(id -g) -e SEALSKIN_PUID=$(id -u) -e SEALSKIN_PGID=$(id -g) \
  -e HOST_URL=bravo:8443 \
  -e SEALSKIN_NODE_NAME=bravo -e SEALSKIN_NODE_ADDRESS=bravo:8444 -e SEALSKIN_NODE_ROLES=runtime \
  -e SEALSKIN_JOIN_URL=alpha:8444 -e SEALSKIN_JOIN_CODE=<code> \
  -v $PWD/lab/bravo/config:/config -v $PWD/lab/bravo/storage:/storage \
  -v /var/run/docker.sock:/var/run/docker.sock lscr.io/linuxserver/sealskin:latest
```

`bravo` appears under **Cluster** within a few seconds, approved and
answering. Where both nodes of one host set `SEALSKIN_SESSION_SUBNETS`, give
each a range of its own, since the host routes a range to one node. The container names
matter: each server finds its own container
by its host name, and is named after it in the cluster when
`SEALSKIN_NODE_NAME` is not set.

### Things to try

* **Placement.** Launch with **Where** set to `bravo`. `docker ps` shows the
  session container labeled for `bravo`, and the session opens through
  `alpha`.
* **A user with limits.** Create a group with a session limit of 1 and a user
  in it (or set up an identity provider under **Sign In** and sign in). A
  second launch is refused whichever node the first is on.
* **Deny wins.** Put the user in a second group that allows the GPU while the
  first denies it: the launcher offers none.
* **A restricted pool.** Create a pool, restrict it to a group, move `bravo`
  into it, and launch as a user outside the group: `bravo` is never chosen
  and cannot be named.
* **Moving a home.** Create a home directory, launch into it, stop the
  session, and move the home to `bravo`. The next launch into it starts on
  `bravo`, and `lab/bravo/storage/<user>/` now holds it.
* **Shared files.** Put a file in `Desktop/files` in a session on one node,
  stop the session, and start a persistent session on another: the file is
  there.
* **A node going away.** `docker stop bravo`. Within half a minute **Cluster**
  shows it as not answering with the reason, launches go elsewhere, and a
  launch into a home on `bravo` is refused with the reason. Its sessions are
  back when it is.
* **A restart.** Recreate `alpha` with sessions running on `bravo`: they keep
  running, and reopen through `alpha` once it is up.

### The same with a bucket

Create a bucket on a service that honors conditional writes (the
[object store page](object-store.md) lists some) and give both nodes
`SEALSKIN_STORE_URL`, `SEALSKIN_STORE_ACCESS_KEY`, and
`SEALSKIN_STORE_SECRET_KEY` instead of a join code. The second node shows
under **Cluster** as soon as it starts, a member already. Stop every node,
start them in any order, and the cluster is as it was; delete `bravo`'s
`config` directory before starting it again, and it is still `bravo`.
