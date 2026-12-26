#!/bin/sh
# SealSkin VPN gateway.
#
# `gateway` (the default, Docker) and `hub` (Kubernetes) read the rendered profile under
# /run/sealskin-vpn, which the server mounts read-only:
#   env          KIND (wireguard|openvpn|tailscale), ENDPOINT_HOST, ENDPOINT_PORT, ENDPOINT_PROTO
#                (udp|tcp), DNS_UPSTREAM (space separated, may be empty), WG_ADDRESS, WG_MTU; for a
#                mesh kind also CONTROL_URL, MESH_HOSTNAME, MESH_TAGS (comma separated, may be
#                empty), MESH_DIRECT (1 to let the client hold direct paths), MESH_EGRESS (how the
#                sessions leave what the mesh does not answer for: direct by this node, mesh not at
#                all, or exit by MESH_EXIT_NODE, the peer named for it), MESH_RESOLVER (where the
#                mesh answers its own names) and NODE_ADDRESSES (the addresses of the node itself,
#                comma separated, which direct egress holds the sessions off; a gateway sees only
#                its own namespace's, so the server reads the node's and names them here, and a hub
#                is told its node's address by the cluster in its environment instead); for a hub
#                also HUB_ADDRESS (address/prefix of the hub interface), HUB_PORT, and LOCAL_CIDRS,
#                the cluster's networks, which the hub reaches beside the tunnel
#   wg0.conf     the WireGuard interface and its one peer, as `wg setconf` reads it
#   client.ovpn  the OpenVPN client config without its remote lines
#   auth.txt     the OpenVPN username and password, when the profile has them
#   join.key     the key a mesh kind joins its coordination plane with
#   hub.key      a hub's own WireGuard private key
#   peers        a hub's spokes, one `<public key> <address>` per line, as the server last wrote them
#   psks         the preshared keys of the spokes that have one, one `<public key> <key>` per line; a
#                spoke without a line has none, as every spoke an earlier server started
# The container has an egress interface, the one with the default route, which reaches the
# endpoint. A gateway starts on that network alone and is joined to each session's own internal
# network as the session starts, under SESSIONS_NET (the range those networks are carved from):
# every interface but the egress, the tunnel and loopback is a session's, and none forwards to
# another. A hub has instead a WireGuard interface the sessions' spokes connect to. Only the
# sessions' traffic bound for the tunnel is forwarded, so a tunnel that is down leaves the sessions
# with nothing, and the gateway answers the sessions' DNS through the tunnel.
#
# `spoke` runs beside a session on Kubernetes, in its pod: it connects to the hub named by
# HUB_ENDPOINT and HUB_PUBLIC_KEY with SPOKE_PRIVATE_KEY and SPOKE_ADDRESS, and the preshared key
# SPOKE_PRESHARED_KEY when the server gave it one, makes that the pod's default route, keeps
# LOCAL_CIDRS (the cluster's private networks) on the pod's own route, and lets nothing else out.
# A preshared key is mixed into WireGuard's handshake, so a recording of the tunnel stays sealed
# against a quantum computer that breaks its X25519; the hub holds the same key for the spoke.
# `peer <public key> <address>` adds a spoke to a running hub, its preshared key, if any, the line
# read from stdin, so the key never sits on a command line; `peer` alone answers that the hub takes
# preshared keys, which an earlier image does not. `peers` sets the hub's spokes from `peers`
# and `psks`, as the hub does when it starts.
# `route <address>` replaces the default route of the current network namespace.
# `hostroute add <range> <address>`, run on the host's network, routes the sessions' range through
# the router at that address, and `hostroute del <range> [<router or network>...]` removes that
# route, only through that router or one on that network where they are given; only a route of its
# own (protocol 246) is replaced or removed, and a range the host already routes otherwise, or
# through the router of another server on the host, is left.
#
# `router` runs once per node on Docker, on the server's network (its egress) and on each
# session's own network: it forwards what the sessions in SESSIONS_NET send to the egress
# network's subnets, masqueraded, and the replies, and nothing between two sessions' networks,
# those of another server on the same network included;
# it answers their names through Docker's resolver on the egress network, an answer inside
# SESSIONS_NET (another session's container) refused; and sealskin-relay carries UDP broadcast
# and multicast between each session's network and the egress network.
# `resolver` runs for a session whose template names DNS servers of its own, on the egress network
# and the session's: it answers the session's names as Docker's resolver does for a container
# with those servers (the egress network's containers, the rest asked of them), an answer inside
# SESSIONS_NET refused.
# `addresses` prints the addresses of the namespace it runs in, one per line, which is how the
# server reads the node's own: a gateway cannot see them, and a session's packet to one of them
# never leaves the node, so direct egress has to be told them to hold the sessions off them.
# `health` is the container health check.
#
# wg reads every key and config it is given from a file of its own under /etc/wireguard, written
# from a pipe just before and removed once wg has it: the AppArmor profile Ubuntu 26.04 and later
# ship for /usr/bin/wg lets it read no other file, and it confines this image's wg as well wherever
# the container runs unconfined (a kind cluster's pods, a rootless runtime).
set -eu
trap 'rc=$?; [ "$rc" -eq 0 ] || echo "[sealskin-vpn] failed with status $rc at line $LINENO"' EXIT
# The first process of a container is sent no signal it does not take: the engine would wait 10 s to
# kill this one. `rest` is a sleep that ends with it, where a command would be waited for.
trap 'trap - EXIT; exit 143' TERM
rest() { sleep 5 & wait "$!"; }

CONF=${SEALSKIN_VPN_CONF:-/run/sealskin-vpn}
STATE=${SEALSKIN_VPN_STATE:-/run/sealskin-vpn-state}
WG_KEYS=${SEALSKIN_VPN_WG_KEYS:-/etc/wireguard}
mkdir -p "$STATE"
MODE=${1:-gateway}

log() { echo "[sealskin-vpn] $*"; }

# A Docker gateway routes the sessions through the tunnel by a rule into a table of its own, so
# the main table keeps its default on the egress network and docker can still join a session
# network to the gateway after the tunnel is up (a catch-all default via the tunnel would make
# that join fail). Only session-sourced traffic takes the tunnel; the gateway's own stays direct.
SESSION_TABLE=100
session_routing() {
  ip route replace default dev "$TUN" table "$SESSION_TABLE"
  # Traffic to the sessions (the gateway's own replies to them, reached on its session interfaces
  # whose addresses are in the range) keeps the main table, so only traffic leaving the sessions
  # for elsewhere takes the tunnel.
  ip rule del to "$SESSIONS_NET" table main priority 99 2>/dev/null || true
  ip rule add to "$SESSIONS_NET" table main priority 99
  ip rule del from "$SESSIONS_NET" table "$SESSION_TABLE" priority 100 2>/dev/null || true
  ip rule add from "$SESSIONS_NET" table "$SESSION_TABLE" priority 100
}

# Write stdin to a new file under WG_KEYS that root alone may read, named after $1, and print its path.
key_file() {
  (umask 077 && mkdir -p "$WG_KEYS" && path=$(mktemp "$WG_KEYS/$1.XXXXXX") && cat > "$path" && echo "$path")
}

# Add a spoke to the hub, with its preshared key when it has one.
add_peer() {
  if [ -n "${3:-}" ]; then
    psk_file=$(printf '%s\n' "$3" | key_file psk)
    wg set hub0 peer "$1" preshared-key "$psk_file" allowed-ips "$2" || { rm -f "$psk_file"; return 1; }
    rm -f "$psk_file"
  else
    wg set hub0 peer "$1" allowed-ips "$2"
  fi
}

# The hub's spokes from the files the server last wrote, each with its preshared key if it has one.
load_peers() {
  [ -f "$CONF/peers" ] || return 0
  while read -r peer address; do
    [ -n "$peer" ] || continue
    psk=""
    [ -f "$CONF/psks" ] && psk=$(awk -v peer="$peer" '$1 == peer {print $2; exit}' "$CONF/psks")
    add_peer "$peer" "$address" "$psk"
  done < "$CONF/peers"
}

case "$MODE" in
  peer)
    [ "$#" -ge 3 ] || exit 0
    psk=""
    IFS= read -r psk || true
    add_peer "$2" "$3" "$psk"
    exit 0
    ;;
  peers)
    load_peers
    exit 0
    ;;
  route)
    exec ip route replace default via "$2"
    ;;
  hostroute)
    case "${2:-}" in
      add)
        held=$(ip -4 route show exact "$3" proto 246 | awk '{print $3, $5; exit}')
        if [ -n "$held" ]; then
          via=${held% *}
          if [ "${held#* }" != "$(ip -4 route get "$4" | awk '{for (i = 1; i < NF; i++) if ($i == "dev") print $(i + 1)}')" ]; then
            # On another server's network, whose router may still be there: it answers ARP, not ping.
            ping -c 1 -W 1 "$via" >/dev/null 2>&1 || true
            case "$(ip -4 neigh show "$via")" in
              *REACHABLE*|*STALE*|*DELAY*)
                log "another server on this host routes $3 through $via; give each a session_subnets of its own" >&2
                exit 1
                ;;
            esac
          fi
          exec ip route replace "$3" via "$4" proto 246
        fi
        if [ -n "$(ip -4 route show exact "$3")" ]; then
          log "the host already routes $3 otherwise; change session_subnets" >&2
          exit 1
        fi
        exec ip route add "$3" via "$4" proto 246
        ;;
      del)
        range=$3
        shift 3
        [ "$#" -gt 0 ] || set -- 0.0.0.0/0
        for through in "$@"; do
          case "$through" in
            */*) through=$(ip -4 route show exact "$range" proto 246 via "$through" | awk '{print $3}') ;;
          esac
          for via in $through; do
            ip route del "$range" via "$via" proto 246 2>/dev/null || true
          done
        done
        exit 0
        ;;
    esac
    exit 2
    ;;
  addresses)
    ip -4 -o addr show scope global | awk '{split($4, address, "/"); print address[1]}'
    exit 0
    ;;
  health)
    [ -f "$STATE/healthy" ] || exit 1
    for link in $(cat "$STATE/links"); do
      ip link show "$link" >/dev/null 2>&1 || exit 1
    done
    exit 0
    ;;
  gateway|hub|spoke|router|resolver)
    ;;
  *)
    exec "$@"
    ;;
esac

# Docker starts a stopped container again over its files: what the run before marked up and
# healthy, and the DNS servers its tunnel was given, say nothing of this run's.
rm -f "$STATE/healthy" "$STATE/tun-up" "$STATE/dns" "$STATE/openvpn.pid" "$STATE/dnsmasq.pid"

# The egress network may be attached a moment after the container starts.
waited=0
until ip -4 route show default | grep -q .; do
  sleep 1
  waited=$((waited + 1))
  [ "$waited" -lt 15 ] || break
done
EGRESS_IF=$(ip -4 route show default | awk '$2 == "via" {print $5; exit}')
EGRESS_GW=$(ip -4 route show default | awk '$2 == "via" {print $3; exit}')
if [ -z "$EGRESS_IF" ]; then
  # Started again in a namespace a previous run already routed: the gateway is on the routes it added.
  EGRESS_IF=$(ip -4 route show | awk '$2 == "via" && $5 != "wg0" && $5 != "hub0" {print $5; exit}')
  EGRESS_GW=$(ip -4 route show | awk '$2 == "via" && $5 != "wg0" && $5 != "hub0" {print $3; exit}')
fi
if [ -z "$EGRESS_IF" ] && [ -n "${SESSIONS_NET:-}" ]; then
  case "$MODE" in
    router|resolver)
      # A server's network made internal has no way out, which leaves its sessions its containers.
      # Every other interface here is on a session's network, in SESSIONS_NET.
      EGRESS_IF=$(ip -4 -o addr show scope global | awk -v range="$SESSIONS_NET" '
        function number(address, part) { split(address, part, "."); return ((part[1] * 256 + part[2]) * 256 + part[3]) * 256 + part[4] }
        BEGIN { split(range, net, "/"); size = 2 ^ (32 - net[2]); first = int(number(net[1]) / size) }
        { split($4, own, "/"); if (int(number(own[1]) / size) != first) { print $2; exit } }')
      ;;
  esac
fi
[ -n "$EGRESS_IF" ] || { log "no route to reach anything through"; exit 1; }

# --- The router: the sessions' way to the server's network, and nowhere else -----------------
if [ "$MODE" = router ]; then
  : "${SESSIONS_NET:?}"
  SERVED=$(ip -4 route show table main scope link dev "$EGRESS_IF" | awk '{print $1}' | tr '\n' ',' | sed 's/,$//')
  [ -n "$SERVED" ] || { log "no network on $EGRESS_IF to route the sessions to"; exit 1; }
  # The DSCP that marks what a session starts on its way out (sealskin-relay's `FROM_SESSION`):
  # the host routes another server's range too, and its router sees this one's address alone.
  FROM_SESSION=3
  # Docker's resolver answers through rules of its own in this namespace, which stay.
  nft -f - <<RULES
table inet sealskin_router
delete table inet sealskin_router
table inet sealskin_router {
  chain prerouting {
    type filter hook prerouting priority -150; policy accept;
    # A session sends from its own network alone: a packet that claims another session's address,
    # whose replies would reach that session, is dropped, whatever rp_filter the host hands down.
    meta nfproto ipv4 iifname != { "$EGRESS_IF", "lo" } fib saddr . iif oif missing drop
  }
  chain input {
    type filter hook input priority 0; policy drop;
    iif lo accept
    ct state established,related accept
    iifname != "$EGRESS_IF" udp dport 53 accept
    iifname != "$EGRESS_IF" tcp dport 53 accept
    iifname != "$EGRESS_IF" icmp type echo-request accept
    # The queries of whoever asks the server's network for its groups (a bridge or a switch that
    # snoops, another server's router): what the router does not answer for stops arriving there.
    iifname "$EGRESS_IF" ip protocol igmp accept
    # Nor does a session of another server's reach a socket that waits for replies.
    iifname "$EGRESS_IF" ip dscp $FROM_SESSION drop
    # The unicast replies to what the relay sent for a session.
    iifname "$EGRESS_IF" meta l4proto udp accept
    # A session's unicast replies to what the relay carried into its network from the server's,
    # to the router's address on that network alone, so none reaches what another session's asked.
    iifname != "$EGRESS_IF" meta l4proto udp fib daddr . iif type local accept
  }
  chain forward {
    type filter hook forward priority 0; policy drop;
    # What this router takes for invalid too: to the other's it may open a connection.
    iifname != "$EGRESS_IF" oifname "$EGRESS_IF" ip saddr $SESSIONS_NET ct state != { established, related } ip dscp set $FROM_SESSION
    iifname != "$EGRESS_IF" oifname "$EGRESS_IF" ip saddr $SESSIONS_NET accept
    iifname "$EGRESS_IF" oifname != "$EGRESS_IF" ct state established,related accept
    # The server network's containers reach the sessions, as they did on the network they shared
    # (the host routes the range here); never one session's network another's, nor what a session
    # of another server on this network starts.
    iifname "$EGRESS_IF" oifname != "$EGRESS_IF" ct state new ip dscp $FROM_SESSION drop
    iifname "$EGRESS_IF" oifname != "$EGRESS_IF" ip daddr $SESSIONS_NET ct state new accept
  }
  chain postrouting {
    type nat hook postrouting priority 100;
    oifname "$EGRESS_IF" ip saddr $SESSIONS_NET masquerade
  }
}
RULES
  echo "$EGRESS_IF" > "$STATE/links"
  dnsmasq --no-resolv --no-hosts --cache-size=1000 --bind-dynamic --except-interface="$EGRESS_IF" \
    --server=127.0.0.11 --bogus-nxdomain="$SESSIONS_NET" --pid-file="$STATE/dnsmasq.pid"
  # It holds a few descriptors a session, one for each group a session is in, and one for each
  # sender it waits for, past the 1024 a container starts with.
  (ulimit -Sn "$(ulimit -Hn)"; exec sealskin-relay "$EGRESS_IF" "$SESSIONS_NET") &
  relay=$!
  log "routing the sessions in $SESSIONS_NET out through $SERVED on $EGRESS_IF, relaying their broadcast and multicast, and answering their names"
  touch "$STATE/healthy"
  while [ -s "$STATE/dnsmasq.pid" ] && kill -0 "$(cat "$STATE/dnsmasq.pid")" 2>/dev/null && kill -0 "$relay" 2>/dev/null; do rest; done
  log "the resolver or the relay exited"
  exit 1
fi

# --- A session's resolver: Docker's answers for a container with its template's DNS servers ---
if [ "$MODE" = resolver ]; then
  : "${SESSIONS_NET:?}"
  echo "$EGRESS_IF" > "$STATE/links"
  dnsmasq --no-resolv --no-hosts --cache-size=1000 --bind-dynamic --except-interface="$EGRESS_IF" \
    --server=127.0.0.11 --bogus-nxdomain="$SESSIONS_NET" --pid-file="$STATE/dnsmasq.pid"
  log "answering a session's names through Docker's resolver on $EGRESS_IF"
  touch "$STATE/healthy"
  while [ -s "$STATE/dnsmasq.pid" ] && kill -0 "$(cat "$STATE/dnsmasq.pid")" 2>/dev/null; do rest; done
  log "the resolver exited"
  exit 1
fi

# --- A spoke: the pod's traffic goes to the hub, the cluster stays direct -------------------
if [ "$MODE" = spoke ]; then
  : "${SPOKE_PRIVATE_KEY:?}" "${SPOKE_ADDRESS:?}" "${HUB_PUBLIC_KEY:?}" "${HUB_ENDPOINT:?}" "${HUB_ADDRESS:?}"
  LOCAL_CIDRS=$(echo "${LOCAL_CIDRS:-10.0.0.0/8,172.16.0.0/12,192.168.0.0/16}" | tr ',' ' ')
  HUB_IP=${HUB_ENDPOINT%:*}
  HUB_UDP=${HUB_ENDPOINT##*:}
  # The pod's namespace outlives a restart of this container.
  ip link del wg0 2>/dev/null || true
  ip link add wg0 type wireguard
  key=$(printf '%s\n' "$SPOKE_PRIVATE_KEY" | key_file spoke-key)
  wg set wg0 private-key "$key" peer "$HUB_PUBLIC_KEY" endpoint "$HUB_ENDPOINT" allowed-ips 0.0.0.0/0 persistent-keepalive 25 || { rm -f "$key"; exit 1; }
  rm -f "$key"
  if [ -n "${SPOKE_PRESHARED_KEY:-}" ]; then
    key=$(printf '%s\n' "$SPOKE_PRESHARED_KEY" | key_file spoke-psk)
    wg set wg0 peer "$HUB_PUBLIC_KEY" preshared-key "$key" || { rm -f "$key"; exit 1; }
    rm -f "$key"
  fi
  ip -4 addr add "$SPOKE_ADDRESS" dev wg0
  ip link set wg0 mtu "${WG_MTU:-1340}" up
  log "spoke interface up; hub $HUB_ENDPOINT via $EGRESS_IF ($EGRESS_GW)"
  for cidr in $LOCAL_CIDRS; do
    ip route replace "$cidr" via "$EGRESS_GW" dev "$EGRESS_IF"
  done
  ip route replace "$HUB_IP/32" via "$EGRESS_GW" dev "$EGRESS_IF"
  # The hub's inner address sits inside the private ranges and goes through the tunnel.
  ip route replace "$HUB_ADDRESS/32" dev wg0
  ip route replace default dev wg0
  LOCAL_SET=$(echo "$LOCAL_CIDRS" | tr ' ' ',')
  nft -f - <<RULES
flush ruleset
table inet sealskin {
  chain output {
    type filter hook output priority 0; policy drop;
    oif lo accept
    ct state established,related accept
    oifname "wg0" accept
    oifname "$EGRESS_IF" ip daddr { $LOCAL_SET } accept
    oifname "$EGRESS_IF" ip daddr $HUB_IP udp dport $HUB_UDP accept
  }
}
RULES
  echo "wg0" > "$STATE/links"
  waited=0
  until ping -c 1 -W 2 "$HUB_ADDRESS" >/dev/null 2>&1; do
    waited=$((waited + 1))
    [ "$waited" -lt 30 ] || { log "the hub at $HUB_ENDPOINT does not answer"; exit 1; }
    sleep 2
  done
  log "connected to the hub at $HUB_ENDPOINT; the pod leaves through it, $LOCAL_SET stay direct"
  touch "$STATE/healthy"
  while ip link show wg0 >/dev/null 2>&1; do rest; done
  log "the spoke interface is gone"
  exit 1
fi

# --- A gateway or a hub: the tunnel to the provider, and the sessions' way into it -----------
[ -f "$CONF/env" ] || { log "no profile under $CONF"; exit 1; }
# A gateway reads the node's own addresses from the file the server wrote; a hub is told its node's
# by the cluster, in its environment. Sourcing the file would clear what the environment holds, so
# the file's value stands only where it has one.
NODE_FROM_RUNTIME=${NODE_ADDRESSES:-}
# shellcheck disable=SC1091
. "$CONF/env"
NODE_ADDRESSES=${NODE_ADDRESSES:-$NODE_FROM_RUNTIME}
# Only a mesh kind has a way out to choose; the others leave by their tunnel and nothing else.
MESH_EGRESS=${MESH_EGRESS:-direct}

if [ "$MODE" = hub ]; then
  # Forwarding is inherited from the node's network namespace; a cluster that turns it off needs
  # the sysctl allowed on the pod.
  [ "$(cat /proc/sys/net/ipv4/ip_forward)" = 1 ] || { log "net.ipv4.ip_forward is off in this pod; allow the sysctl or forward on the node"; exit 1; }
  : "${HUB_ADDRESS:?}" "${HUB_PORT:=51820}"
  BY_TUNNEL=1
  SESSIONS_IF=hub0
  SESSIONS_IP=${HUB_ADDRESS%/*}
  # Nothing is forwarded until the ruleset below replaces this one: the sessions' spokes connect as
  # soon as the interface is there, and it stays in the pod where this script stops before that.
  nft -f - <<RULES
table inet sealskin_hold {
  chain forward {
    type filter hook forward priority -10; policy drop;
  }
}
RULES
  ip link del hub0 2>/dev/null || true
  ip link add hub0 type wireguard
  key=$(key_file hub-key < "$CONF/hub.key")
  wg set hub0 private-key "$key" listen-port "$HUB_PORT" || { rm -f "$key"; exit 1; }
  rm -f "$key"
  load_peers
  ip -4 addr add "$HUB_ADDRESS" dev hub0
  ip link set hub0 mtu 1340 up
else
  # The sessions' networks are joined as they start; SESSIONS_NET is the range they come from. A
  # 0.5.3 server, which runs this image under the same tag, names no range: its sessions share one
  # network the gateway is on before it starts, so the main table may point at the tunnel.
  SESSIONS_NET=${SESSIONS_NET:-}
  BY_TUNNEL=""
  [ -n "$SESSIONS_NET" ] || BY_TUNNEL=1
fi

# The network the sessions are on. A mesh kind decides by it what it masquerades and what it holds
# against the routes a coordination plane hands out, and a gateway that guessed at it would quietly
# serve the sessions less than the profile says, so it stops instead. The other kinds send
# everything down one tunnel and never need to name it.
if [ "$MODE" = hub ]; then
  SESSIONS_NET=$(ip -4 route show table main scope link dev "$SESSIONS_IF" | awk '{print $1; exit}')
fi
if [ "$KIND" = tailscale ] && [ -z "$SESSIONS_NET" ]; then
  log "no network for the sessions to be held to"
  exit 1
fi

# The endpoint is resolved once, before the firewall closes, and reached by address from then on.
ENDPOINT_IP=$(getent ahostsv4 "$ENDPOINT_HOST" | awk '{print $1; exit}')
[ -n "$ENDPOINT_IP" ] || { log "cannot resolve $ENDPOINT_HOST"; exit 1; }
log "endpoint $ENDPOINT_HOST is $ENDPOINT_IP:$ENDPOINT_PORT/$ENDPOINT_PROTO via $EGRESS_IF, sessions ${SESSIONS_IF:+on $SESSIONS_IF }in ${SESSIONS_NET:-their networks}"

# The other kinds dial the address resolved here and never need the name again. A mesh client
# resolves its control plane itself, for as long as it runs, and the ruleset below replaces the
# rules Docker keeps in this namespace for the resolver it offers on 127.0.0.11, which leaves the
# client with no resolver at all. It gets the address the endpoint was pinned to, and no other.
if [ "$ENDPOINT_HOST" != "$ENDPOINT_IP" ]; then
  printf '%s %s\n' "$ENDPOINT_IP" "$ENDPOINT_HOST" >> /etc/hosts
fi

case "$KIND" in
  wireguard) TUN=wg0 ;;
  openvpn) TUN=tun0 ;;
  tailscale) TUN=tailscale0 ;;
  *) log "unknown kind $KIND"; exit 1 ;;
esac
if [ "$MODE" = hub ]; then echo "$TUN hub0" > "$STATE/links"; else echo "$TUN" > "$STATE/links"; fi
# What comes from and goes to the sessions: a hub's one interface, or every interface of a gateway
# but its egress, its tunnel and loopback, one per session's network.
if [ "$MODE" = hub ]; then
  FROM_SESSIONS="iifname \"$SESSIONS_IF\""
  TO_SESSIONS="oifname \"$SESSIONS_IF\""
else
  FROM_SESSIONS="iifname != { \"$EGRESS_IF\", \"$TUN\", \"lo\" }"
  TO_SESSIONS="oifname != { \"$EGRESS_IF\", \"$TUN\", \"lo\" }"
fi

HUB_IN=""
[ "$MODE" = hub ] && HUB_IN="iifname \"$EGRESS_IF\" udp dport $HUB_PORT accept"
# A gateway's session sends from its own network alone: a packet that claims another session's
# address, whose replies would reach that session, is dropped.
SPOOFED=""
[ "$MODE" = hub ] || SPOOFED="meta nfproto ipv4 $FROM_SESSIONS fib saddr . iif oif missing drop"

# What a mesh does not answer for is looked up where that traffic goes, so the sessions' public
# resolvers are settled here, before the firewall closes on what this gateway may reach. A mesh
# profile carries none of its own; sessions held to the mesh have nowhere to look a name up.
PUBLIC_DNS=""
if [ "$KIND" != tailscale ] || [ "$MESH_EGRESS" != mesh ]; then
  PUBLIC_DNS=${DNS_UPSTREAM:-1.1.1.1 1.0.0.1}
fi

# A coordination plane names its relays only once the client is talking to it, so a mesh kind
# cannot be held to the one address the other kinds are: 443 reaches a relay, STUN tells the
# client which path it has, and MESH_DIRECT widens that to the ports a direct path picks.
MESH_OUT=""
MESH_IN=""
if [ "$KIND" = tailscale ]; then
  MESH_OUT="oifname \"$EGRESS_IF\" tcp dport 443 accept
    oifname \"$EGRESS_IF\" udp dport 3478 accept"
  # A direct path is a peer sending to the client's own port, which the relayed path never needs.
  [ "${MESH_DIRECT:-0}" = 1 ] && MESH_OUT="$MESH_OUT
    oifname \"$EGRESS_IF\" meta l4proto udp accept" && MESH_IN="iifname \"$EGRESS_IF\" udp dport 41641 accept"
  if [ "$MESH_EGRESS" = direct ]; then
    # The sessions' own queries are answered by the resolver below, whose are these.
    MESH_OUT="$MESH_OUT
    oifname \"$EGRESS_IF\" ip daddr { $(echo "$PUBLIC_DNS" | tr ' ' ',') } udp dport 53 accept
    oifname \"$EGRESS_IF\" ip daddr { $(echo "$PUBLIC_DNS" | tr ' ' ',') } tcp dport 53 accept"
  fi
fi

# A mesh is a membership and not a way out, so by default what the mesh does not answer for leaves
# as it would have without the profile: the split horizon a client gives the machine it runs on.
# The private ranges are no part of that -- the networks this node sits on are what a profile
# keeps a session away from -- and no more are the node's own addresses: a packet to one of those
# never leaves the node, which delivers it to itself, so a session would otherwise reach every
# service the node listens on, including the ones a firewall in front of it keeps from the
# internet, and be seen there as the node. So the sessions reach the internet and nothing of this
# node's. The node's addresses are NODE_ADDRESSES, read where they can be read; this gateway sees
# the addresses of its own namespace alone and would hold the sessions off nothing by looking.

# Whether the private ranges above already hold an address. nft takes no two overlapping intervals
# in one set, so an address inside them is left out rather than named twice.
held_already() {
  case "$1" in
    10.*|127.*|169.254.*|192.168.*|172.1[6-9].*|172.2[0-9].*|172.3[01].*) return 0 ;;
  esac
  return 1
}

SESSIONS_OUT=""
NAT_OUT=""
if [ "$KIND" = tailscale ] && [ "$MESH_EGRESS" = direct ]; then
  HELD="10.0.0.0/8, 172.16.0.0/12, 192.168.0.0/16, 169.254.0.0/16, 127.0.0.0/8"
  NODE_HELD=""
  NODE_NAMED=0
  for address in $(echo "${NODE_ADDRESSES:-}" | tr ',' ' '); do
    # An IPv4 literal and nothing else: these rules hold `ip daddr`, and a value nft cannot read
    # would take the whole ruleset with it and leave the sessions with no gateway at all.
    case "$address" in '' | *[!0-9.]*) continue ;; esac
    NODE_NAMED=1
    held_already "$address" && continue
    case " $NODE_HELD " in *" $address "*) continue ;; esac
    NODE_HELD="${NODE_HELD:+$NODE_HELD }$address"
    HELD="$HELD, $address"
  done
  SESSIONS_OUT="$FROM_SESSIONS oifname \"$EGRESS_IF\" ip daddr != { $HELD } accept
    iifname \"$EGRESS_IF\" $TO_SESSIONS ct state established,related accept"
  NAT_OUT="oifname \"$EGRESS_IF\" ip saddr $SESSIONS_NET masquerade"
  if [ -n "$NODE_HELD" ]; then
    log "the sessions leave by this node, held off the private ranges and its own $NODE_HELD"
  elif [ "$NODE_NAMED" = 1 ]; then
    # Every address the node carries is inside the ranges already held, which is the ordinary case
    # for a node on a private network: there is nothing left to name.
    log "the sessions leave by this node, held off the private ranges, which already hold every address of the node itself"
  else
    log "the sessions leave by this node, held off the private ranges; no address of the node itself was named, so what it listens on outside them is reachable from a session"
  fi
fi
nft -f - <<RULES
flush ruleset
table inet sealskin {
  chain prerouting {
    type filter hook prerouting priority -150; policy accept;
    $SPOOFED
  }
  chain input {
    type filter hook input priority 0; policy drop;
    iif lo accept
    ct state established,related accept
    $HUB_IN
    $MESH_IN
    $FROM_SESSIONS udp dport 53 accept
    $FROM_SESSIONS tcp dport 53 accept
    $FROM_SESSIONS icmp type echo-request accept
  }
  chain forward {
    type filter hook forward priority 0; policy drop;
    # A session's own link is wider than the tunnel, and the far end learns the difference only
    # from ICMP that firewalls drop, so each connection is told the size that fits.
    $FROM_SESSIONS oifname "$TUN" tcp flags syn / syn,rst tcp option maxseg size set rt mtu
    $FROM_SESSIONS oifname "$TUN" accept
    iifname "$TUN" $TO_SESSIONS ct state established,related accept
    $SESSIONS_OUT
  }
  chain output {
    type filter hook output priority 0; policy drop;
    oif lo accept
    ct state established,related accept
    oifname "$TUN" accept
    $TO_SESSIONS accept
    oifname "$EGRESS_IF" ip daddr $ENDPOINT_IP $ENDPOINT_PROTO dport $ENDPOINT_PORT accept
    $MESH_OUT
  }
  chain postrouting {
    type nat hook postrouting priority 100;
    oifname "$TUN" masquerade
    $NAT_OUT
  }
}
RULES

ip route replace "$ENDPOINT_IP/32" via "$EGRESS_GW" dev "$EGRESS_IF"
if [ "$MODE" = hub ]; then
  # The spokes are on the cluster's network, which stays reachable beside the tunnel.
  for cidr in $(echo "${LOCAL_CIDRS:-10.0.0.0/8,172.16.0.0/12,192.168.0.0/16}" | tr ',' ' '); do
    ip route replace "$cidr" via "$EGRESS_GW" dev "$EGRESS_IF"
  done
fi

if [ "$KIND" = wireguard ]; then
  ip link del "$TUN" 2>/dev/null || true
  ip link add "$TUN" type wireguard
  conf=$(sed "s|^Endpoint *=.*|Endpoint = $ENDPOINT_IP:$ENDPOINT_PORT|" "$CONF/wg0.conf" | key_file wg0-conf)
  wg setconf "$TUN" "$conf" || { rm -f "$conf"; exit 1; }
  rm -f "$conf"
  for address in $(echo "$WG_ADDRESS" | tr ',' ' '); do
    case "$address" in *:*) ;; *) ip -4 addr add "$address" dev "$TUN" ;; esac
  done
  [ -n "${WG_MTU:-}" ] && ip link set "$TUN" mtu "$WG_MTU"
  ip link set "$TUN" up
  if [ -n "$BY_TUNNEL" ]; then
    ip route replace default dev "$TUN"
  else
    session_routing
  fi
elif [ "$KIND" = tailscale ]; then
  : "${CONTROL_URL:?}" "${MESH_RESOLVER:?}"
  [ -s "$CONF/join.key" ] || { log "no join key for $CONTROL_URL"; exit 1; }
  TS_SOCK=$STATE/tailscaled.sock
  # mem: keeps no identity across restarts, which is what the key is for: it mints one per
  # gateway, and an ephemeral key has the coordination plane drop it when the gateway goes.
  # no-logs-no-support: the client reports to its vendor even when the coordination plane is the
  # operator's own, which a profile pointed at a self-hosted one did not ask for.
  tailscaled --state=mem: --tun="$TUN" --socket="$TS_SOCK" --port=41641 --no-logs-no-support \
    >"$STATE/tailscaled.log" 2>&1 &
  echo $! > "$STATE/tailscaled.pid"
  # The socket answers before the client holds an identity, and `status` is an error until it does.
  waited=0
  until [ -S "$TS_SOCK" ]; do
    sleep 1
    waited=$((waited + 1))
    [ "$waited" -lt 30 ] || { log "the mesh client did not start"; tail -n 10 "$STATE/tailscaled.log"; exit 1; }
  done
  TAGS_ARG=""
  [ -n "${MESH_TAGS:-}" ] && TAGS_ARG="--advertise-tags=$MESH_TAGS"
  # The client tries for ever unless told, and names what keeps it from the plane in its own log.
  # shellcheck disable=SC2086
  if ! tailscale --socket="$TS_SOCK" up --login-server="$CONTROL_URL" --authkey="file:$CONF/join.key" \
      --hostname="${MESH_HOSTNAME:-sealskin-gateway}" --accept-dns --accept-routes --timeout=60s $TAGS_ARG \
      >"$STATE/up.log" 2>&1; then
    log "the client did not join $CONTROL_URL"
    tail -n 10 "$STATE/up.log" || true
    grep ' Received error: ' "$STATE/tailscaled.log" | tail -n 1 || true
    exit 1
  fi
  # accept-dns: the mesh's own resolver is what answers its names, and dnsmasq forwards the
  # sessions there; what it does to this container's resolv.conf is its own business, since the
  # endpoint was resolved before the firewall closed.
  MESH_IP=$(tailscale --socket="$TS_SOCK" ip -4 2>/dev/null | head -n1)
  [ -n "$MESH_IP" ] || { log "joined $CONTROL_URL and got no address"; exit 1; }
  log "joined $CONTROL_URL as ${MESH_HOSTNAME:-sealskin-gateway} ($MESH_IP)"
  # The client keeps a routing table of its own and reaches it by a rule that wins over the main
  # table by priority rather than by prefix: a destination in that table leaves by the tunnel
  # however specific the main table's own route for it is. Into it go the mesh's addresses, the
  # networks its peers advertise as routes, and under an exit node everything else. A peer that
  # advertises a network this gateway serves therefore takes it: the sessions' own network, or a
  # hub's cluster, goes into the tunnel and the sessions' replies with it, which leaves them
  # without even the mesh while the gateway stays up and healthy. So the networks this gateway
  # serves are held in the main table by a rule ahead of the client's, and nothing the plane
  # approves can take them. Only those: every other destination is the client's to route.
  CLIENT_PRIORITY=$(ip rule show | awk -F: '/lookup 52$/ {print $1; exit}')
  OWN_NETWORKS=$SESSIONS_NET
  if [ "$MODE" = hub ]; then
    OWN_NETWORKS="$OWN_NETWORKS $(echo "${LOCAL_CIDRS:-10.0.0.0/8,172.16.0.0/12,192.168.0.0/16}" | tr ',' ' ')"
  fi
  for cidr in $OWN_NETWORKS; do
    # The namespace outlives a restart of this container, and the rule in it would too.
    ip rule del to "$cidr" lookup main priority "$(( ${CLIENT_PRIORITY:-5270} - 1 ))" 2>/dev/null || true
    ip rule add to "$cidr" lookup main priority "$(( ${CLIENT_PRIORITY:-5270} - 1 ))"
  done
  if [ "$MESH_EGRESS" = exit ]; then
    : "${MESH_EXIT_NODE:?}"
    # An exit node carries what the mesh itself does not answer for, and carries it as that peer,
    # which is the mesh standing in for a provider. LAN access stays off, since the networks this
    # node sits on are what a session on a profile is kept away from, and the client would
    # otherwise route them into the tunnel and out at the peer's end.
    #
    # It is asked for after the join and not with it: the client takes a node by name only once the
    # plane has sent it the peers, and a gateway that has just joined holds none of them, so a name
    # given to `up` is refused for a peer that is about to arrive.
    waited=0
    until tailscale --socket="$TS_SOCK" set --exit-node="$MESH_EXIT_NODE" \
        --exit-node-allow-lan-access=false >"$STATE/exit.log" 2>&1; do
      waited=$((waited + 1))
      [ "$waited" -lt 15 ] || {
        log "no peer on $CONTROL_URL takes the traffic as $MESH_EXIT_NODE"
        tail -n 3 "$STATE/exit.log" || true
        exit 1
      }
      sleep 2
    done
    # A peer that advertises no approved exit route is taken without complaint and carries nothing,
    # so ask what the client settled on rather than trust that asking for it was enough.
    if ! tailscale --socket="$TS_SOCK" status --json 2>/dev/null | tr -d ' ' | grep -q '"ExitNode":true'; then
      log "the peer $MESH_EXIT_NODE on $CONTROL_URL offers no approved exit route"
      exit 1
    fi
    log "the sessions leave by $MESH_EXIT_NODE"
  fi
else
  # Script security 2 is for this up script alone; the profile's own script directives were dropped at import.
  cat > "$STATE/up.sh" <<'UP'
#!/bin/sh
# OpenVPN's up script: keep the DNS servers the server pushed for dnsmasq, and on a gateway point
# the sessions' table at the tunnel again each time OpenVPN opens it.
[ -z "${SESSION_TABLE:-}" ] || ip route replace default dev "$dev" table "$SESSION_TABLE"
i=1
: > /run/sealskin-vpn-state/dns
while eval "option=\${foreign_option_$i:-}"; [ -n "$option" ]; do
  case "$option" in "dhcp-option DNS "*) echo "${option#dhcp-option DNS }" >> /run/sealskin-vpn-state/dns ;; esac
  i=$((i + 1))
done
touch /run/sealskin-vpn-state/tun-up
UP
  chmod 0755 "$STATE/up.sh"
  AUTH=""
  [ -f "$CONF/auth.txt" ] && AUTH="--auth-user-pass $CONF/auth.txt"
  # Every profile keeps connecting: OpenVPN 2.7 refuses a static key (`secret`) unless told, and
  # its kernel data channel (DCO) is a data path no profile was proven on here, so it stays off.
  COMPAT="--disable-dco"
  grep -q -E '^(<secret>|secret)([[:space:]]|$)' "$CONF/client.ovpn" && COMPAT="$COMPAT --allow-deprecated-insecure-static-crypto"
  # shellcheck disable=SC2086
  # A hub takes the tunnel as its own default; a gateway keeps the main table on egress and routes
  # the sessions through the tunnel by a rule, so docker can still join a session network to it.
  REDIRECT="--redirect-gateway def1"
  [ -n "$BY_TUNNEL" ] || REDIRECT="--route-noexec --setenv SESSION_TABLE $SESSION_TABLE"
  # shellcheck disable=SC2086
  openvpn --config "$CONF/client.ovpn" --remote "$ENDPOINT_IP" "$ENDPOINT_PORT" "$ENDPOINT_PROTO" \
    --dev "$TUN" --dev-type tun $AUTH $COMPAT --auth-nocache $REDIRECT \
    --pull-filter ignore "route-ipv6" --pull-filter ignore "ifconfig-ipv6" --pull-filter ignore "redirect-gateway ipv6" \
    --script-security 2 --up "$STATE/up.sh" --log "$STATE/openvpn.log" --daemon --writepid "$STATE/openvpn.pid"
  # OpenVPN removes its PID file as it exits, and BusyBox's `kill -0` succeeds on an empty word.
  openvpn_runs() { [ -s "$STATE/openvpn.pid" ] && kill -0 "$(cat "$STATE/openvpn.pid")" 2>/dev/null; }
  waited=0
  until [ -f "$STATE/tun-up" ]; do
    sleep 1
    waited=$((waited + 1))
    # The daemon writes the file after the command has returned, a while after on a busy node.
    [ -s "$STATE/openvpn.pid" ] || [ "$waited" -ge 5 ] || continue
    if [ "$waited" -ge 60 ] || ! openvpn_runs; then
      log "OpenVPN did not come up"
      tail -n 20 "$STATE/openvpn.log" || true
      exit 1
    fi
  done
  [ -n "$BY_TUNNEL" ] || session_routing
fi

MESH_SERVERS=""
SUFFIX=""
if [ "$KIND" = tailscale ]; then
  # The split horizon a client gives the machine it runs on, given here to the sessions: the
  # mesh's own resolver answers for the mesh's domain and for the names of its addresses, and
  # what it does not answer for is looked up where that traffic goes. A profile holding its
  # sessions to the mesh has nowhere to send the rest, and says so at once rather than hold a
  # query no answer can come for. The gateway itself keeps the mesh's resolver, which is what the
  # client gave it, for the relays and for the peers it asks the plane about.
  UPSTREAM="$PUBLIC_DNS"
  SUFFIX=$(tailscale --socket="$TS_SOCK" status --json 2>/dev/null | sed -n 's/.*"MagicDNSSuffix": *"\([^"]*\)".*/\1/p' | head -n1)
  if [ -n "$SUFFIX" ]; then
    MESH_SERVERS="--server=/$SUFFIX/$MESH_RESOLVER"
  fi
  MESH_SERVERS="$MESH_SERVERS --rev-server=100.64.0.0/10,$MESH_RESOLVER"
  RESOLV="$MESH_RESOLVER"
else
  UPSTREAM=$(cat "$STATE/dns" 2>/dev/null | tr '\n' ' ')
  [ -n "$(echo "$UPSTREAM" | tr -d ' ')" ] || UPSTREAM="$DNS_UPSTREAM"
  [ -n "$(echo "$UPSTREAM" | tr -d ' ')" ] || UPSTREAM="1.1.1.1 1.0.0.1"
  RESOLV="$UPSTREAM"
fi
: > /etc/resolv.conf
for server in $RESOLV; do
  echo "nameserver $server" >> /etc/resolv.conf
done
# A gateway's own traffic keeps the egress network; its queries for the sessions go through the
# tunnel, bound to it, as theirs do, wherever the servers are.
VIA=""
[ -z "$BY_TUNNEL" ] && [ "$KIND" != tailscale ] && VIA="@$TUN"
SERVERS=""
for server in $UPSTREAM; do
  SERVERS="$SERVERS --server=$server$VIA"
done
if [ "$MODE" = hub ]; then
  LISTEN="--bind-interfaces --listen-address=$SESSIONS_IP --listen-address=127.0.0.1"
else
  # The sessions' networks come and go while it runs.
  LISTEN="--bind-dynamic --except-interface=$EGRESS_IF --except-interface=$TUN"
fi
# shellcheck disable=SC2086
dnsmasq --no-resolv --no-hosts --cache-size=1000 $LISTEN $MESH_SERVERS $SERVERS
if [ -n "$MESH_SERVERS" ]; then
  log "tunnel $TUN is up; sessions resolve ${SUFFIX:-the mesh} at $MESH_RESOLVER and the rest ${UPSTREAM:+through }${UPSTREAM:-nowhere}"
else
  log "tunnel $TUN is up; sessions resolve through $UPSTREAM"
fi

if [ "$KIND" = tailscale ] && [ "$MESH_EGRESS" != exit ]; then
  # What the sessions reach through the tunnel is the mesh, whose members are not this gateway's
  # to answer for, so no address answers through it to prove it is up; the client holding a mesh
  # address is what does. What leaves by this node needs no proving: the plane was reached that way.
  if [ "$MESH_EGRESS" = mesh ]; then
    log "sessions reach the mesh through $TUN as $MESH_IP and nothing else"
  else
    log "sessions reach the mesh through $TUN as $MESH_IP, and the rest by $EGRESS_IF"
  fi
else
  # A gateway's own traffic stays on the egress network; only the sessions take the tunnel, so the
  # health check leaves by the tunnel interface to prove it, as a session's traffic does.
  VIA_TUNNEL=""
  [ -n "$BY_TUNNEL" ] || VIA_TUNNEL="--interface $TUN"
  waited=0
  # shellcheck disable=SC2086
  until exit_ip=$(curl -4 -s $VIA_TUNNEL --max-time 10 https://1.1.1.1/cdn-cgi/trace | awk -F= '/^ip=/{print $2}') && [ -n "$exit_ip" ]; do
    waited=$((waited + 1))
    [ "$waited" -lt 6 ] || { log "nothing answers through the tunnel"; exit 1; }
    sleep 5
  done
  log "traffic leaves as $exit_ip"
fi
touch "$STATE/healthy"

if [ "$KIND" = tailscale ]; then
  while kill -0 "$(cat "$STATE/tailscaled.pid")" 2>/dev/null && ip link show "$TUN" >/dev/null 2>&1; do rest; done
  log "the mesh client exited"
  tail -n 10 "$STATE/tailscaled.log" || true
  exit 1
fi
if [ "$KIND" = openvpn ]; then
  while openvpn_runs; do rest; done
  log "OpenVPN exited"
  tail -n 20 "$STATE/openvpn.log" || true
  exit 1
fi
while ip link show "$TUN" >/dev/null 2>&1; do rest; done
log "the tunnel interface is gone"
exit 1
