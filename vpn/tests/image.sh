#!/usr/bin/env bash
# Runs the VPN gateway image as SealSkin runs it, against real servers, on a host with Docker,
# /dev/net/tun and WireGuard; the VPN gateway image workflow runs it before the image is published.
#
# A Docker gateway, started on its egress network as SealSkin starts one, connects to an OpenVPN 2.6
# server and to an OpenVPN 2.7 server in `--mode server`, each of which signs its users in with a
# username and a password, pushes a DNS server of its own, and forwards the tunnel to the internet.
# Two sessions, each on an internal network of its own that the gateway joins, routed by the
# image's `route` helper, ping the server through the tunnel and resolve a name only the pushed DNS
# server knows, again after Docker starts the gateway anew, and neither reaches the other; the key
# exchange is X25519MLKEM768 with the 2.7 server and X25519 with the 2.6. A gateway started as a
# 0.5.3 server starts one, told of no range and on its sessions' one network from the start,
# carries a session too: that release runs whatever `latest` is. And a gateway whose OpenVPN ends
# stops, for the server to start it again.
#
# A Kubernetes hub and its spokes run as containers on one network that stands for the pod network,
# the hub leaving through the 2.7 server. A spoke with a preshared key, added to the running hub
# with the key on stdin as the server adds it, and a spoke without one, as an earlier server
# started, both handshake and reach the server through the hub, each end holding a key or neither;
# a spoke whose hub lacks its key never completes a handshake; and a hub started anew from its
# files, as a pod from its Secret, takes both spokes back, with the key and without it.
#
# The router, and a resolver of a session's own, answer a session with what Docker's resolver says
# on the server's network. They and the gateway join a session's network with their dnsmasq
# looking at the new address before the kernel has its route, as on a busy host. Told to stop,
# they do so at once.
#
# Keys stay off the output and off command lines: `wg show` prints them hidden, the hub takes a
# spoke's key on stdin, and the spokes take theirs from a file.
#
# Usage: image.sh <image>
set -euo pipefail

IMAGE=${1:?usage: image.sh <image>}
TAG=sealskin-vpn-test
# The gateway's egress, and the pod network of the hub and its spokes.
NET=$TAG-net
SUBNET=172.30.0.0/24
SERVER_IP=172.30.0.10
HUB_IP=172.30.0.20
# The range the sessions' internal networks come from, a /27 each with the gateway at .2.
SESSIONS_NET=172.31.0.0/16
SESSION_SUBNETS=(172.31.0.0/27 172.31.0.32/27)
SESSION_RANGES=(172.31.0.16/28 172.31.0.48/28)
GATEWAY_IPS=(172.31.0.2 172.31.0.34)
# `vpn_hub_subnet`'s default, the hub at .1; the cluster's networks stand in for `vpn_local_cidrs`.
HUB_ADDRESS=10.231.0.1
HUB_PREFIX=16
LOCAL_CIDRS=172.16.0.0/12
WORK=$(mktemp -d)
# shellcheck source=vpn/tests/lib.sh
. "$(dirname "$0")/lib.sh"

# The server pulls an image whose label does not name `router` again.
case " $(docker image inspect -f '{{index .Config.Labels "sealskin.modes"}}' "$IMAGE") " in
  *" router "*) ;;
  *) echo "$IMAGE does not name its modes" >&2; exit 1 ;;
esac

# Waits for Docker's health check to pass, as SealSkin waits for a gateway.
healthy() {
  local name=$1 seconds=${2:-150} state
  local deadline=$((SECONDS + seconds))
  while state=$(docker inspect -f '{{.State.Status}} {{if .State.Health}}{{.State.Health.Status}}{{end}}' "$name"); do
    case "$state" in
      "running healthy") return 0 ;;
      exited* | dead*) fail "$name exited before its health check passed" ;;
    esac
    [[ "$SECONDS" -lt "$deadline" ]] || fail "$name is not healthy after $seconds s ($state)"
    sleep 2
  done
  fail "$name is gone"
}

stopped() { [[ "$(docker inspect -f '{{.State.Running}}' "$1")" = false ]]; }

diagnose() {
  local id name
  for id in $(docker ps -aq --filter "label=$TAG"); do
    name=$(docker inspect -f '{{.Name}}' "$id")
    echo "::group::${name#/}"
    docker logs --tail 60 "$id" 2>&1 || true
    if [[ "$(docker inspect -f '{{.State.Running}}' "$id")" = true ]]; then
      docker exec "$id" sh -c '
        if [ -f /run/sealskin-vpn-state/openvpn.log ]; then echo "--- openvpn.log"; tail -n 40 /run/sealskin-vpn-state/openvpn.log; fi
        echo "--- ip route"; ip route 2>&1
        echo "--- nft"; nft list ruleset 2>&1
        echo "--- wg"; wg show 2>&1' || true
    fi
    echo "::endgroup::"
  done
}

cleanup() {
  local rc=$?
  [[ "$rc" -eq 0 ]] || diagnose
  docker ps -aq --filter "label=$TAG" | xargs -r docker rm -f > /dev/null
  docker network rm "$NET" "$TAG-sessions-0" "$TAG-sessions-1" "$TAG-shared" > /dev/null 2>&1 || true
  rm -rf "$WORK"
  exit "$rc"
}
trap cleanup EXIT

# The files of the server's profile a gateway or hub mounts, as `vpn.render` writes them.
profile_files() {
  local d=$1
  mkdir -p "$d"
  cat > "$d/env" << ENV
KIND=openvpn
ENDPOINT_HOST=$SERVER_IP
ENDPOINT_PORT=1194
ENDPOINT_PROTO=udp
DNS_UPSTREAM=''
WG_ADDRESS=''
WG_MTU=''
ENV
  client_template > "$d/client.ovpn"
  printf 'sealskin\n%s\n' "$(cat "$WORK/pki/password")" > "$d/auth.txt"
}

# --- A session's network, joined on a busy host -----------------------------------------------

# Joins container $1 to the network $2 at the address $3 with the timing a busy host can have: the
# kernel announces an address before it adds its local route, and dnsmasq looks at it in between.
# It is held until that route is gone, and has looked once it answers for $4, a name it passes on.
join_busy() {
  docker exec "$1" sh -c 'kill -STOP $(pidof dnsmasq)'
  docker network connect --ip "$3" "$2" "$1"
  docker exec --privileged "$1" sh -ec "
    route=\$(ip route show table local | grep '^local $3 ')
    ip route del table local \$route
    kill -CONT \$(pidof dnsmasq)
    nslookup -type=a $4 127.0.0.1 > /dev/null
    ip route add table local \$route" || fail "$1 does not answer for $4, or has no route to $3"
}

# --- A Docker gateway and a session behind it ------------------------------------------------

start_gateway() {
  docker run -d --name "$TAG-gateway" --label "$TAG" --cap-add NET_ADMIN --device /dev/net/tun \
    --sysctl net.ipv4.ip_forward=1 --sysctl net.ipv6.conf.all.disable_ipv6=1 --sysctl net.ipv4.conf.all.rp_filter=2 \
    --sysctl net.ipv4.ip_nonlocal_bind=1 \
    -e SESSIONS_NET="$SESSIONS_NET" \
    -v "$WORK/gateway:/run/sealskin-vpn:ro" --network "$NET" "$IMAGE" > /dev/null
  healthy "$TAG-gateway"
}

# Session $1 on a network of its own, which the gateway joins at its .2, its names at the gateway.
start_session() {
  local n=$1
  join_busy "$TAG-gateway" "$TAG-sessions-$n" "${GATEWAY_IPS[$n]}" "$CHECK_NAME"
  echo "nameserver ${GATEWAY_IPS[$n]}" > "$WORK/resolv-$n.conf"
  docker run -d --name "$TAG-session-$n" --label "$TAG" --network "$TAG-sessions-$n" \
    -v "$WORK/resolv-$n.conf:/etc/resolv.conf:ro" "$IMAGE" sleep 3600 > /dev/null
  docker run --rm --label "$TAG" --network "container:$TAG-session-$n" --cap-add NET_ADMIN "$IMAGE" route "${GATEWAY_IPS[$n]}"
}

session_reaches_the_server() {
  local n answer logs last other
  for n in 0 1; do
    docker exec "$TAG-session-$n" ping -c 2 -W 3 "$SERVER_TUN_IP" > /dev/null \
      || fail "session $n does not reach the server through the gateway"
    answer=$(docker exec "$TAG-session-$n" nslookup "$CHECK_NAME" 2>&1 || true)
    contains "$answer" "$CHECK_ANSWER" || fail "session $n does not resolve through the DNS server the server pushed: $answer"
  done
  other=$(docker inspect -f "{{(index .NetworkSettings.Networks \"$TAG-sessions-1\").IPAddress}}" "$TAG-session-1")
  if docker exec "$TAG-session-0" ping -c 1 -W 2 "$other" > /dev/null 2>&1; then
    fail "session 0 reaches session 1 at $other through the gateway"
  fi
  # The gateway's last run says which servers it resolves through.
  logs=$(docker logs "$TAG-gateway" 2>&1)
  last=$(awk '/sessions resolve through/ {line = $0} END {print line}' <<< "$logs")
  contains "$last" "sessions resolve through $SERVER_TUN_IP " || fail "the gateway does not resolve through the DNS server the server pushed: $last"
}

gateway_against() {
  local version=$1 alpine=$2 expected=$3 log agreement
  say "A gateway against an OpenVPN $version server"
  start_server "$version" "$alpine" "$NET" "$SERVER_IP"
  start_gateway
  start_session 0
  start_session 1
  session_reaches_the_server
  log=$(docker exec "$TAG-gateway" cat /run/sealskin-vpn-state/openvpn.log)
  agreement=$(grep -o "key agreement: [A-Za-z0-9-]*" <<< "$log" | tail -n 1 || true)
  say "${agreement:-no key agreement logged}"
  [[ "$agreement" = "key agreement: $expected" ]] || fail "the gateway agreed on '${agreement#key agreement: }' with OpenVPN $version, not $expected"
  if [[ "$version" = 2.7 ]]; then
    say "Docker starts the gateway anew"
    docker restart -t 5 "$TAG-gateway" > /dev/null
    healthy "$TAG-gateway"
    session_reaches_the_server
  fi
  docker exec "$TAG-gateway" sh -c 'kill "$(cat /run/sealskin-vpn-state/openvpn.pid)"'
  within 20 stopped "$TAG-gateway" || fail "the gateway goes on without its OpenVPN $version"
  docker rm -f "$TAG-gateway" "$TAG-session-0" "$TAG-session-1" > /dev/null
  say "ok: OpenVPN $version"
}

# As 0.5.3's `vpn._start_sync` starts a gateway and its provider a session behind it, but for the
# network's driver, a bridge there, for the reason given where the sessions' networks are made.
gateway_of_0_5_3() {
  local address=172.31.1.2 answer
  say "A gateway of a 0.5.3 server"
  docker network create -d macvlan --internal --label "$TAG" --subnet 172.31.1.0/24 "$TAG-shared" > /dev/null
  docker create --name "$TAG-gateway" --label "$TAG" --cap-add NET_ADMIN --device /dev/net/tun \
    --sysctl net.ipv4.ip_forward=1 --sysctl net.ipv6.conf.all.disable_ipv6=1 \
    -v "$WORK/gateway:/run/sealskin-vpn:ro" --network "$TAG-shared" --ip "$address" "$IMAGE" > /dev/null
  docker network connect "$NET" "$TAG-gateway"
  docker start "$TAG-gateway" > /dev/null
  healthy "$TAG-gateway"
  echo "nameserver $address" > "$WORK/resolv-0.conf"
  docker run -d --name "$TAG-session-0" --label "$TAG" --network "$TAG-shared" \
    -v "$WORK/resolv-0.conf:/etc/resolv.conf:ro" "$IMAGE" sleep 3600 > /dev/null
  docker run --rm --label "$TAG" --network "container:$TAG-session-0" --cap-add NET_ADMIN "$IMAGE" route "$address"
  docker exec "$TAG-session-0" ping -c 2 -W 3 "$SERVER_TUN_IP" > /dev/null \
    || fail "a session does not reach the server through a 0.5.3 server's gateway"
  answer=$(docker exec "$TAG-session-0" nslookup "$CHECK_NAME" 2>&1 || true)
  contains "$answer" "$CHECK_ANSWER" || fail "a session does not resolve through a 0.5.3 server's gateway: $answer"
  docker rm -f "$TAG-gateway" "$TAG-session-0" > /dev/null
  say "ok: 0.5.3"
}

# --- The router, and a session's resolver ----------------------------------------------------

# The image as $1, started with the options that follow, answers a session for a container of the
# server's network.
names_from() {
  local mode=$1 name=$TAG-$1 answer
  shift
  say "A session's names from its $mode"
  docker run -d --name "$name" --label "$TAG" --network "$NET" --sysctl net.ipv4.ip_nonlocal_bind=1 \
    -e SESSIONS_NET="$SESSIONS_NET" "$@" "$IMAGE" "$mode" > /dev/null
  healthy "$name"
  join_busy "$name" "$TAG-sessions-0" "${GATEWAY_IPS[0]}" "$TAG-server"
  answer=$(docker run --rm --label "$TAG" --network "$TAG-sessions-0" "$IMAGE" nslookup "$TAG-server" "${GATEWAY_IPS[0]}" 2>&1 || true)
  contains "$answer" "$SERVER_IP" || fail "a session gets no name from its $mode: $answer"
  docker stop -t 20 "$name" > /dev/null
  [[ "$(docker inspect -f '{{.State.ExitCode}}' "$name")" = 143 ]] || fail "the $mode does not end when told to stop"
  docker rm -f "$name" > /dev/null
  say "ok: $mode"
}

# --- A Kubernetes hub and its spokes ---------------------------------------------------------

keypair() { docker run --rm "$IMAGE" sh -c 'k=$(wg genkey); printf "%s %s\n" "$k" "$(printf "%s\n" "$k" | wg pubkey)"'; }

# The hub and spokes run unconfined, as a kind cluster's pods and a rootless runtime's containers
# do, so a host profile for /usr/bin/wg (Ubuntu 26.04's) confines their wg as it would there.
UNCONFINED=(--security-opt apparmor=unconfined)

start_hub() {
  docker run -d --name "$TAG-hub" --label "$TAG" --network "$NET" --ip "$HUB_IP" "${UNCONFINED[@]}" \
    --cap-add NET_ADMIN --device /dev/net/tun --sysctl net.ipv4.ip_forward=1 \
    -v "$WORK/hub:/run/sealskin-vpn:ro" "$IMAGE" hub > /dev/null
  healthy "$TAG-hub"
}

# A spoke's environment, as the session pod's sidecar gets it (`vpn_kube.acquire`), with its
# preshared key when it has one.
spoke_env() {
  local name=$1 private=$2 address=$3 psk=${4:-}
  umask 077
  cat > "$WORK/$name.env" << ENV
SPOKE_PRIVATE_KEY=$private
SPOKE_ADDRESS=$address/32
HUB_PUBLIC_KEY=$HUB_PUBLIC
HUB_ENDPOINT=$HUB_IP:51820
HUB_ADDRESS=$HUB_ADDRESS
LOCAL_CIDRS=$LOCAL_CIDRS
ENV
  if [[ -n "$psk" ]]; then echo "SPOKE_PRESHARED_KEY=$psk" >> "$WORK/$name.env"; fi
}

start_spoke() {
  docker run -d --name "$TAG-$1" --label "$TAG" --network "$NET" "${UNCONFINED[@]}" --cap-add NET_ADMIN \
    --env-file "$WORK/$1.env" "$IMAGE" spoke > /dev/null
}

# Whether an interface has had a handshake with a peer.
handshaken() {
  local shakes when
  shakes=$(docker exec "$1" wg show "$2" latest-handshakes)
  when=$(awk -v peer="$3" '$1 == peer {print $2}' <<< "$shakes")
  [[ "${when:-0}" -gt 0 ]]
}

# Whether an interface has an endpoint for a peer: a handshake initiation of the peer's arrived.
has_endpoint() {
  local shown
  shown=$(docker exec "$1" wg show "$2" endpoints)
  awk -v peer="$3" '$1 == peer && $2 != "(none)" {found = 1} END {exit !found}' <<< "$shown"
}

# Whether an interface holds a preshared key for a peer, which `wg show` prints as hidden.
holds_key() {
  local shown
  shown=$(docker exec "$1" wg show "$2")
  awk -v peer="$3" '$1 == "peer:" {current = $2} current == peer && /preshared key: \(hidden\)/ {found = 1} END {exit !found}' <<< "$shown"
}

# A spoke reaches the hub and the server behind it, both ends having had a handshake, and holds a
# preshared key with the hub when $3 is `key`, on both ends, or none on either.
spoke_reaches_the_server() {
  local name=$1 public=$2 key=$3 hub=no spoke=no
  within 60 docker exec "$TAG-$name" ping -c 1 -W 2 "$HUB_ADDRESS" || fail "$name does not reach the hub"
  docker exec "$TAG-$name" ping -c 2 -W 3 "$SERVER_TUN_IP" > /dev/null || fail "$name does not reach the server through the hub"
  handshaken "$TAG-hub" hub0 "$public" || fail "the hub has had no handshake with $name"
  handshaken "$TAG-$name" wg0 "$HUB_PUBLIC" || fail "$name has had no handshake with the hub"
  if holds_key "$TAG-hub" hub0 "$public"; then hub=key; fi
  if holds_key "$TAG-$name" wg0 "$HUB_PUBLIC"; then spoke=key; fi
  [[ "$hub $spoke" = "$key $key" ]] || fail "with $name, the hub holds a preshared key: $hub, the spoke: $spoke; both should: $key"
}

hub_and_spokes() {
  local hub_private old_private old_public new_private new_public new_psk lacking_private lacking_public lacking_psk
  say "A hub and its spokes"
  read -r hub_private HUB_PUBLIC < <(keypair)
  profile_files "$WORK/hub"
  {
    echo "HUB_ADDRESS=$HUB_ADDRESS/$HUB_PREFIX"
    echo "HUB_PORT=51820"
    echo "LOCAL_CIDRS=$LOCAL_CIDRS"
  } >> "$WORK/hub/env"
  printf '%s\n' "$hub_private" > "$WORK/hub/hub.key"
  printf '%s\n' "$HUB_PUBLIC" > "$WORK/hub/hub.pub"
  : > "$WORK/hub/peers"
  start_hub

  # As an earlier server adds a spoke: into the hub's Secret, then to the running hub, without a key.
  read -r old_private old_public < <(keypair)
  printf '%s %s/32\n' "$old_public" 10.231.0.12 > "$WORK/hub/peers"
  docker exec "$TAG-hub" wg set hub0 peer "$old_public" allowed-ips 10.231.0.12/32
  spoke_env old "$old_private" 10.231.0.12
  start_spoke old

  # As this server adds one: into the Secret with its key, then to the running hub, the key on stdin.
  read -r new_private new_public < <(keypair)
  new_psk=$(docker run --rm "$IMAGE" wg genpsk)
  printf '%s %s/32\n' "$old_public" 10.231.0.12 "$new_public" 10.231.0.11 > "$WORK/hub/peers"
  printf '%s %s\n' "$new_public" "$new_psk" > "$WORK/hub/psks"
  printf '%s\n' "$new_psk" | docker exec -i "$TAG-hub" /usr/local/bin/sealskin-vpn peer "$new_public" 10.231.0.11/32
  spoke_env new "$new_private" 10.231.0.11 "$new_psk"
  start_spoke new

  healthy "$TAG-old" 120
  healthy "$TAG-new" 120
  spoke_reaches_the_server old "$old_public" no
  say "ok: a spoke without a preshared key, and its hub, hold none"
  spoke_reaches_the_server new "$new_public" key
  say "ok: a spoke with a preshared key, and its hub, both hold it"

  # A key one end lacks fails the handshake the hub otherwise takes, which the server never lets be.
  read -r lacking_private lacking_public < <(keypair)
  lacking_psk=$(docker run --rm "$IMAGE" wg genpsk)
  docker exec "$TAG-hub" wg set hub0 peer "$lacking_public" allowed-ips 10.231.0.13/32
  spoke_env lacking "$lacking_private" 10.231.0.13 "$lacking_psk"
  start_spoke lacking
  within 30 has_endpoint "$TAG-hub" hub0 "$lacking_public" || fail "the hub had no initiation from the spoke whose key it lacks"
  sleep 6
  if handshaken "$TAG-hub" hub0 "$lacking_public" || handshaken "$TAG-lacking" wg0 "$HUB_PUBLIC"; then
    fail "a spoke with a preshared key its hub lacks completed a handshake"
  fi
  docker rm -f "$TAG-lacking" > /dev/null
  docker exec "$TAG-hub" wg set hub0 peer "$lacking_public" remove
  say "ok: a spoke whose hub lacks its key does not complete a handshake"

  say "The hub starts anew from its files"
  docker rm -f "$TAG-hub" > /dev/null
  start_hub
  spoke_reaches_the_server old "$old_public" no
  spoke_reaches_the_server new "$new_public" key
  say "ok: the hub took both spokes back, with the key and without it"
}

docker network create --subnet "$SUBNET" --label "$TAG" "$NET" > /dev/null
# The sessions' networks are made as SealSkin makes them for a server in a container: internal
# macvlan networks, each on a dummy link of its own, whose frames cross no host bridge. A bridge
# would hand the session's packets for the tunnel to the host's br_netfilter, where a host that
# loaded it drops them by Docker's rules for internal networks.
for n in 0 1; do
  docker network create -d macvlan --internal --subnet "${SESSION_SUBNETS[$n]}" --ip-range "${SESSION_RANGES[$n]}" \
    --label "$TAG" "$TAG-sessions-$n" > /dev/null
done
pki
server_files
profile_files "$WORK/gateway"
gateway_against 2.6 "$ALPINE_321" x25519
docker rm -f "$TAG-server" > /dev/null
gateway_against 2.7 "$ALPINE_324" X25519MLKEM768
gateway_of_0_5_3
names_from router --cap-add NET_ADMIN --cap-add NET_RAW --sysctl net.ipv4.ip_forward=1
names_from resolver
hub_and_spokes
say "All passed"
