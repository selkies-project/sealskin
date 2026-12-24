---
title: VPN profiles
description: Route sessions through a provider's WireGuard or OpenVPN servers, or into a Tailscale or Headscale mesh, without changing the application images.
---

# VPN profiles

A VPN profile is a provider's WireGuard or OpenVPN configuration as SealSkin
keeps it: one template, the credentials it asks for, and a list of endpoints,
one per server. A profile can instead be a **mesh**, which is a coordination
plane's address and a key that joins it rather than a file; Tailscale and the
self-hosted Headscale that speaks its protocol are of that kind. A user who
picks a profile at launch gets a session whose traffic leaves through that
provider, or that reaches that mesh, and the session's image knows nothing
about it: no VPN client is installed in the application image, no
capability is granted to the session container, and nothing in the home
directory changes.

All of it is optional. No gateway runs until an administrator imports a
profile and a user picks it, and a deployment that never does needs none of
what this page describes: no settings, and on Kubernetes none of the Role
rules the hubs take. On Docker the same image also runs as each node's
router, which every session reaches the server's network through
([Architecture](architecture.md)), so it is pulled with the first session. A node
that cannot run a gateway refuses the launch with the reason and runs every
other session as before.

## How a session is routed

On a node running Docker, a session that chose a profile and an endpoint is
started on an internal Docker network of its own, a `/27` of
`SEALSKIN_VPN_SUBNETS`. An internal network has no route out, so the session
reaches nothing on its own. The node runs a **gateway** container from the
image `SEALSKIN_VPN_IMAGE` (`ghcr.io/selkies-project/sealskin-vpn`) on the
server's network that holds the one tunnel to the endpoint and joins each
session's network at its `.2` as the session starts: it forwards every
session's traffic into the tunnel and nowhere else, never from one session's
network to another's, and answers their DNS through it, so the sessions of one
profile share no network segment. The session's `/etc/resolv.conf` names the
gateway, and a one-shot helper from the same image, run in the session's
network namespace right after it starts, points the session's default route
at the gateway. Helpers carry the server's `app.kubernetes.io/instance` label,
and one a killed server left behind is removed within minutes of its next
start. The server's own container joins the network to reach the
session as it reaches any other.

On Docker that network is a macvlan network on a dummy link of its own rather
than a bridge: its traffic crosses no host bridge, so a host that filters
bridged traffic (`br_netfilter`, loaded on Kubernetes nodes, Proxmox, and
others) carries the sessions to the gateway like any other. The host holds no
address on it where the server runs in a container. Where the server runs on
the host, or in a container on the host's network, the host gets a link of its
own there (`sv-` and the start of the network's id) at the network's first
address, by which the server reaches the session; it forwards nothing, and the
kernel removes it with the network. A kernel without macvlan gets a bridge
instead, and so does Podman, whose internal bridges are not filtered that
way. The server's container, which a
container runtime lets forward as the host does, is held to forwarding
nothing once it joins, so it is no way past the gateway: Docker turns its
forwarding off on that network whenever it starts, and on Podman the server
holds it again when it starts beside running gateways.

The gateway's firewall allows forwarding only from the sessions into the
tunnel interface, and its own output only to the endpoint it was given. A
VPN session on Docker reaches nothing but the gateway and the server: not the
host's LAN, not another container, and on a macvlan network a server in a
container joins not the host either. On a bridge, or where the server runs on
the host, the host is reachable at its address there, which is the network's
first address, and through it at its other addresses; nothing passes it.
A tunnel that drops leaves the sessions with no path out rather than with
the node's connection. A gateway container that exits is started again in
place within seconds for the sessions still using it, never rebuilt under
them; one that turns unhealthy is first given two minutes to come back by
itself. The sessions are cut off from it until its tunnel is up again. While
the provider stays away, the node waits longer before each new try, up to five
minutes.

A WireGuard or OpenVPN gateway counts as connected once `https://1.1.1.1`
answers through its tunnel. A VPN into a private network without the internet is
therefore refused at launch.

One gateway per profile and endpoint on a node carries every session that
picked them, so a provider's device limit is spent once per endpoint in use,
however many sessions share it. The gateway starts with the first session
that needs it and stops shortly after the last one ends. Its rendered files
live under `SEALSKIN_NODE_STATE_PATH/vpn/<key>` while it runs, and its
container is `sealskin-vpn-<key>`, which is where to look with
`docker logs` when a launch reports that the VPN did not connect.

## On Kubernetes

Pods have no internal network to share, and a session pod may land on any
node, so on Kubernetes the gateway is a **hub**: a pod per profile and
endpoint, owned by the server like a session pod, holding the one tunnel to
the provider and a WireGuard interface of its own behind a ClusterIP
Service. A session pod gets a native sidecar from the same image that
connects to the hub over the pod network with a key pair of its own, makes
that the pod's default route before the application starts, keeps the
cluster's networks on the pod's own route, and lets nothing else out; the
pod resolves names at the hub. One hub carries every session of the
deployment that picked its endpoint, wherever the pods run, so the
provider's connection is spent once per endpoint in use, and the hub goes
away with the last session using it.

The hub's profile is a Secret the pod mounts, which the server also updates
with the spokes, and the server adds each session's spoke to the running hub
through `pods/exec`. A session's spoke key is a Secret of its own, which the
sidecar reads and the session pod owns, so the cluster removes the two
together; the pod's specification names the Secret, never the key. Each
spoke also shares a WireGuard preshared key of its own with the hub, kept in
that Secret and in the hub's, and handed to the running hub on the exec's
stdin rather than its command line. WireGuard mixes it into the handshake,
so a recording of the pod network stays sealed even against a quantum
computer that breaks the X25519 key exchange. A hub started from an image
without preshared keys gets spokes without one, and a spoke started before
the server gave keys keeps none, on both ends, for as long as its session runs. The Role in `kubernetes/sealskin.yml` grants the
Secrets, Services, and exec this takes; a deployment that will not use
profiles can leave most of those rules out
([Kubernetes](kubernetes.md#vpn-profiles)), and a launch with a profile is
then refused with the API server's answer. The hub needs `NET_ADMIN`,
`/dev/net/tun` from the node, and IP forwarding, which a pod inherits from
its node; a cluster that turns forwarding off in pods needs the
`net.ipv4.ip_forward` sysctl allowed. The session pod's sidecar needs
`NET_ADMIN` and nothing else; the application container is unchanged. `SEALSKIN_VPN_HUB_SUBNET`
gives the hubs and spokes their addresses, and `SEALSKIN_VPN_LOCAL_CIDRS`
names the networks that stay direct beside the tunnel: the private ranges by
default, which cover a cluster's pod and Service ranges. Unlike a session on
Docker, a VPN session on Kubernetes still reaches everything in those
ranges, the cluster's LAN included; narrow the setting to the pod and
Service ranges where that is not wanted. The hub pod is
`sealskin-vpn-<instance>-<key>`, named after the server's `app.kubernetes.io/instance`
so that two servers in one namespace keep hubs of their own, and its log is
where to look when a launch reports that the VPN did not connect. A hub pod
that fails or is evicted is created again over its Secret, with the keys it
had, so the sessions' spokes reconnect to it.

## Importing a profile

**VPN Profiles** in the dashboard imports a profile from one `.ovpn` or
`.conf` file, or from a zip of them as the providers hand them out. The
importer strips what names a server from every file and keeps the rest as the
template; files that share a template become one profile with an endpoint per
server, and a file whose template differs becomes a profile of its own, named
after the upload and what sets it apart.

The gateway runs OpenVPN 2.7 on OpenSSL 3.5, whose TLS offers the hybrid
post-quantum key exchange X25519MLKEM768 first and settles on a classical one
with a provider whose server lacks it. A profile with a static key (`secret`),
which OpenVPN 2.7 refuses unless told, is let through, and OpenVPN's kernel
data channel (DCO) stays off.

For OpenVPN, the server lines (`remote`, `proto`, `port`, `remote-random`)
become the endpoints, the certificates stay inline in the template, and a
config that refers to separate `ca`, `cert`, `key`, or `tls-auth` files has
them inlined from the same zip. A config with `auth-user-pass` asks for the
provider's **service credentials**, which the import form takes; these are
not the account's password at most providers. Script directives (`up`,
`down`, `route-up`, `plugin`, `tls-verify`, and the like) are dropped with a
line in the log, since the gateway runs as root and runs no program a config
names. For WireGuard, the
`[Interface]` section is the template and each `[Peer]` an endpoint, with its
preshared key when it has one.

What the big providers hand out, as of this writing:

| Provider | OpenVPN | WireGuard |
| --- | --- | --- |
| NordVPN | Public zip of every server in UDP and TCP folders; service credentials | No manual config (the key is issued by their API) |
| Surfshark | Public zip; service credentials | One file per location from the account page |
| Private Internet Access | Public zips in several cipher and port variants; account credentials | No static config |
| IVPN | Public zip; the account id as username | Register a key, then one file per server |
| Proton VPN | Per-file downloads from the account page; OpenVPN credentials | One file per server, each with a key and an expiry of its own |
| Mullvad | Dropped in January 2026 | Zip of every relay sharing one interface |
| Windscribe, AirVPN, TorGuard | Config generators | Config generators |
| ExpressVPN, CyberGhost | Per-location downloads (CyberGhost ships separate certificate files) | None |

A profile keeps its template, the OpenVPN username and password, and the
WireGuard preshared keys as its secrets. On a cluster with
`SEALSKIN_STORE_KEY` set they are sealed under the cluster key before the
record leaves the node, the way the users' shared files are
([Object store](object-store.md)); without one they are kept as the users'
files are. The dashboard never shows them again; an edit can replace the
credentials.

## Joining a mesh

A mesh has no file to hand out. A Tailscale or Headscale client is given the
address of a coordination plane and a key that joins it, and the plane tells
it about its peers, so a mesh profile is those two things: **Import** in the
dashboard, with the type **Tailscale or Headscale**, takes a control URL (`https://controlplane.tailscale.com`, or a
Headscale of one's own) and a pre-authentication key instead of an upload. The
profile's one endpoint is the plane itself, which is what the gateway's
firewall is pinned to.

The sessions resolve names at the gateway, which splits them the way a mesh
client splits them for the machine it runs on: the mesh's own domain, and the
names of the mesh's own addresses, go to the mesh's resolver, and every other
name goes wherever that session's traffic goes. A session is given no search
list, so a peer answers to the full name it holds on the mesh —
`host.tailnet.ts.net`, or the base domain a plane of one's own was given —
and not to its bare hostname.

A session that picks a mesh profile reaches that mesh: the addresses its peers
hold, the names the mesh answers for, and the networks a peer advertises as
routes once the plane has approved them, which is how a mesh reaches machines
that run no client of their own. This is close to the opposite of what the
other kinds are usually for. The traffic does not leave by a provider's exit
address; it reaches machines the mesh already holds.

A mesh is a membership rather than a way out, so a profile also says where a
session goes for everything else, under **the rest of the traffic**:

- **Leaves by this node**, the default, is what a mesh client does for the
  machine it runs on: what the mesh does not answer for leaves by the node the
  session runs on, with that node's own address. The private ranges are not
  part of it — the networks the node sits on are what a profile keeps a session
  away from — and neither are the node's own addresses, wherever they sit: a
  packet to one of those never leaves the node, which delivers it to itself, so
  without them a session would reach every service the node listens on, the
  ones a firewall in front of the node keeps from the internet included, and be
  seen there as the node rather than as a stranger. A gateway sees only the
  addresses of its own network namespace, so the server reads the node's and
  names them for it, and a hub is told its node's address by the cluster.
  Where the server cannot read them — a runtime that will not run a container
  in the node's own namespace — the gateway says so in its log and holds its
  sessions off the private ranges and the address the node is reached on alone.
  So a session reaches the mesh and the internet, and nothing of the node's
  own. On Kubernetes the private ranges never reach the hub to be
  dropped by it, since a session pod keeps `SEALSKIN_VPN_LOCAL_CIDRS` on its
  own route, as above. This is the one kind of profile where a session's traffic
  leaves by the node rather than by the tunnel, which is the opposite of what
  the other kinds are for, and it is the default because it is what a mesh is.
- **Leaves by an exit node** gives a mesh profile the shape the other kinds
  have: everything goes through the tunnel and out at a peer, as that peer.
  See below.
- **Goes nowhere** holds a session to the mesh's members and nothing else.
  There is no way out at all, and a name the mesh does not answer for is
  refused at once rather than waited for. This is the narrowest a profile
  gets, and it suits a session that has business with the mesh and no business
  with the internet.

What the plane routes is the plane's to decide, and a gateway takes it: a
profile's reach is the mesh plus whatever its administrators have approved,
who need not be the administrator who set the profile up. One thing they
cannot take is a network the gateway itself serves. The client routes by a
table of its own that wins over the main table by priority and not by prefix,
so a peer advertising a wide private range would otherwise capture the network
the sessions are on, send the replies to them into the tunnel, and leave them
without even the mesh while the gateway stayed up and healthy. The gateway
holds the networks it serves ahead of the client's own rule and leaves every
other destination to it.

### Leaving by an exit node

A profile that names an **exit node** gives its sessions the way out the
paragraph above denies them: the gateway asks the plane for that peer, and
everything a session sends that the mesh does not answer for leaves by it, as
it. Name the peer as the mesh names it, or by its address. This is the mesh
standing in for a provider, with a machine of one's own at the far end.

The peer has to offer it. On Tailscale that is a client run with
`--advertise-exit-node` and the route approved in the admin console; on
Headscale the same client and `headscale nodes approve-routes`. A peer the
plane knows that offers no approved exit route leaves the gateway with
nothing to leave by, which is what the log says before it stops.

Two things an exit node does not bring with it. The peer's own network is not
one of them: an exit node carries the internet and not the machines beside it,
and a session reaches nothing on that network even where the peer reaches it
itself. A peer meant to offer its network advertises those subnets as routes as
well, and a gateway then has them, as it has any approved route. The other is
the gateway's firewall, which does not widen: the sessions' traffic rides the
tunnel the gateway already had, so the egress a mesh gateway takes is the same
with an exit node as without one.

The client, given an exit node with LAN access off, routes every network it
can see into the tunnel so that nothing of theirs leaks past it, the sessions'
own network included. That is the case the rule above is there for, and the
sessions keep the gateway while everything else leaves by the peer.

Give a gateway an **ephemeral and reusable** key. A gateway keeps no state
between runs, so it joins afresh every time it starts; ephemeral is what makes
the plane drop the member it leaves behind when it stops, and reusable is what
lets it start again, and lets the gateways of several nodes share one profile.
The key is kept the way the other kinds' credentials are, sealed under the
cluster key where there is one, and the dashboard never shows it again. An
edit replaces it, which is how a profile outlives the key it was imported
with, since a plane expires them.

Each gateway joins under a name of its own, `<prefix>-<node>-<gateway>`. A
coordination plane keeps one member per name and renames the rest, and the same
profile may be up on several nodes at once, so a profile sets the **name
prefix** and never the whole name: every gateway adds the node it runs on, and
the gateways of one node for different endpoints add what tells them apart. The
prefix is `sealskin` unless the profile gives another. **Tags** are advertised
when the profile names them, which needs a plane whose policy grants those tags
to the key the gateway joins with.

### What a mesh profile does not keep

The other kinds hold a gateway to one address: its own traffic is allowed to
the endpoint it was given and nowhere else, so a profile cannot reach past the
server it names. **A mesh profile does not keep that promise in this version.**
A coordination plane hands its clients relays whose addresses are not known
when the profile is imported and change without it, so a mesh gateway is
allowed `443/tcp` broadly and `3478/udp` for the address discovery a direct
path needs; unless direct paths are turned off it is also allowed any outbound
UDP, with the port a peer answers on open inbound. That is wider than one
address by a long way. It is the gateway's own traffic and not a session's —
a session still reaches only what the gateway forwards it — but a mesh profile
is the one kind where the gateway itself can talk to more of the internet than
its endpoint.

Turning **direct paths** off narrows it to the two rules a relayed client
needs, and the sessions then reach their peers through the plane's relays
instead of straight at them. A plane hosted alongside its own relays is the
narrow case: where the relay is the plane, the only address the gateway uses
is the endpoint it was pinned to in the first place, and the broad rule buys
nothing. It is there for a public coordination plane, whose relays are
elsewhere and unknown.

There is a second thing a mesh profile does not keep, and it is the default:
a session's own traffic leaves by the node, with the node's address, for
everything the mesh does not answer for. The other kinds exist so that it
does not. A profile whose sessions must not be seen as the node names an exit
node, and one whose sessions have no business off the mesh sends the rest
nowhere.

A mesh profile has been exercised on Docker and on Kubernetes, where the hub
is rendered from the same files and brings its tunnel up the same way. All
three ways out have been exercised on Docker against a Headscale: by the node,
where a session reached the internet and public names while keeping the mesh,
its names and an approved subnet route, and reached nothing of the node's own
network; by an exit node, where the same held and the traffic left as the peer;
and nowhere, where the mesh and its routes answered and nothing else did. A
route a peer advertised across the sessions' own network was approved on the
plane while a session was up, and the session kept everything it had. A review
of that run found the one destination it had not covered: an address of the
node itself outside the private ranges, which the node delivers to itself
rather than sending on, so leaving by the node reached what it listened on
there — including what a firewall in front of the node keeps from the
internet. The node's own addresses are held against a session since, and the
case was measured again with one on a dummy link, on Docker and on Kubernetes:
a session reached it while the gateway was told no address of the node, and
times out once it is told them, with the internet as it was. On Kubernetes the
hub was given its node's address by the cluster, and a spoke through a hub also
told a non-private address the node carried timed out on it while a spoke
through one told the node's address alone reached it. A node whose every
address is private, which is the ordinary case there, is left exactly as it
was: the ranges already held hold them, and the hub says so. The three ways
out were then measured again together, each gateway joined to a live plane:
by the node a session reached the mesh and the internet and nothing of the
node's own, named or private; by an exit node it reached a listener only that
peer carried, so the traffic did leave by the peer; and nowhere answered the
mesh alone. The
hub needs a namespace at the `privileged` Pod Security level, as every hub
does: admission at `baseline` refuses a pod that adds `NET_ADMIN` or mounts
`/dev/net/tun` from the node, and the launch fails with the API server's
answer. A hub that fails to join leaves its sessions with no route out and
says so in its log, as any other hub does.

## Publishing and editing endpoints

A freshly imported profile offers its users the first endpoint alone. In the
profile's editor, tick the endpoints users may pick, in the order to offer
them: the launcher then shows an **endpoint** field after the profile, with
the first ticked endpoint as the default. A provider's zip of thousands of
servers is best published as a handful of locations; the search box finds
them by label or host.

Every endpoint is editable in place: its label, host, port, and for OpenVPN
the protocol, for WireGuard the server's public key and preshared key, which
the editor never shows again once saved. An endpoint can be removed, added
by hand with **Add endpoint**, or added from another config file or archive
with **Add from file**, whose endpoints are appended to the profile under the
profile's template. A pasted config with several `remote` lines or several
`[Peer]` sections imports as several endpoints the same way. A gateway
already up for an endpoint keeps the settings it started with until it stops.

**Connection cap** limits how many gateways the whole deployment runs for the
profile at once, which is how many of the provider's connections it spends:
a node about to start one counts its own gateways and those the other nodes
report in use or starting, one node at a time, and a launch past the cap is refused with the count, so the user
can pick an endpoint already in use. **Users** and **Groups** say who may
pick the profile; Everyone unless names are chosen. The **Allow VPN
Profiles** switch in a user's or group's settings turns the choice off for an
account altogether. The profiles table shows every connection up across the
deployment with its node and the sessions on it.

## Settings

| Setting | Meaning |
| --- | --- |
| `SEALSKIN_VPN_IMAGE` | The gateway image, and the helper that sets a session's route. A node pulls it on first use, and once more where the one there is from a release before the sessions' router; pin it to the server's version (`sealskin-vpn:<version>`) rather than `latest`, so that a pull on a new node brings the image the server was tested with, and change the pin with the server: on Docker no session starts through the image of a release before the sessions' router. A server built from `main` takes `sealskin-vpn:main`. |
| `SEALSKIN_VPN_SUBNETS` | The range the internal networks of the sessions on a profile are carved from, one `/27` each (`10.230.0.0/16`). Change it when it collides with a network the host reaches. |
| `SEALSKIN_VPN_HUB_SUBNET` | On Kubernetes, the network a hub and its spokes take their addresses from (`10.231.0.0/16`), the hub at `.1`. |
| `SEALSKIN_VPN_LOCAL_CIDRS` | On Kubernetes, the networks a session pod and a hub keep reaching directly beside the tunnel: the private ranges by default. |
| `SEALSKIN_VPN_PROFILES_PATH` | The shared record of the profiles. |

A mesh profile needs no setting of its own; the gateway image carries the
mesh client beside the WireGuard and OpenVPN ones.

The gateway image is built from `vpn/` in the repository and published to
the GitHub Container Registry from `main`, once its tests pass. Every push
publishes `main` and `main-<commit>` (the commit's first seven characters);
the version and `latest` are published once, by the push that brings a new
version, so a version's image never changes after it is out and `latest` is
the newest release. `sealskin-vpn:dev` built from the checkout serves a test
deployment, with `SEALSKIN_VPN_IMAGE` naming it.
