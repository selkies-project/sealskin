#!/usr/bin/env bash
# Runs the VPN gateway image as SealSkin runs it, against real servers, on a host with Docker,
# /dev/net/tun and WireGuard; the VPN gateway image workflow runs it before the image is published.
#
# A Docker gateway, started as `vpn._start_sync` starts one, connects to an OpenVPN 2.6 server and
# to an OpenVPN 2.7 server in `--mode server`, each of which signs its users in with a username and
# a password, pushes a DNS server of its own, and forwards the tunnel to the internet. A session on
# the gateway's internal network, routed by the image's `route` helper, pings the server through
# the tunnel and resolves a name only the pushed DNS server knows, again after Docker starts the
# gateway anew; the key exchange is X25519MLKEM768 with the 2.7 server and X25519 with the 2.6.
#
# A Kubernetes hub and its spokes run as containers on one network that stands for the pod network,
# the hub leaving through the 2.7 server. A spoke with a preshared key, added to the running hub
# with the key on stdin as the server adds it, and a spoke without one, as an earlier server
# started, both handshake and reach the server through the hub, each end holding a key or neither;
# a spoke whose hub lacks its key never completes a handshake; and a hub started anew from its
# files, as a pod from its Secret, takes both spokes back, with the key and without it.
#
# Keys stay off the output and off command lines: `wg show` prints them hidden, the hub takes a
# spoke's key on stdin, and the spokes take theirs from a file.
#
# Usage: image.sh <image>
set -euo pipefail

IMAGE=${1:?usage: image.sh <image>}
# The servers' Alpine by digest: 3.21 has OpenVPN 2.6 on OpenSSL 3.3, 3.24 OpenVPN 2.7 on OpenSSL 3.5.
ALPINE_321="alpine:3.21@sha256:bc21487101ae47172509130ee1092cc273a831968d64b617776d1f69c81e42ab"
ALPINE_324="alpine:3.24@sha256:f59abe656b692d901e184be3445e084786602108599d2a51d229c0f5a48c71bf"
TAG=sealskin-vpn-test
# The gateway's egress, and the pod network of the hub and its spokes.
NET=$TAG-net
SUBNET=172.30.0.0/24
SERVER_IP=172.30.0.10
HUB_IP=172.30.0.20
# A gateway's internal network, the sessions'.
SESSIONS=$TAG-sessions
GATEWAY_IP=172.31.0.2
# The server's tunnel: its own address, its DNS server's, and the answer only that DNS server gives.
SERVER_TUN_IP=10.8.0.1
CHECK_NAME=vpn-check.test
CHECK_ANSWER=10.8.0.77
# `vpn_hub_subnet`'s default, the hub at .1; the cluster's networks stand in for `vpn_local_cidrs`.
HUB_ADDRESS=10.231.0.1
HUB_PREFIX=16
LOCAL_CIDRS=172.16.0.0/12
WORK=$(mktemp -d)

say() { echo "== $*"; }
fail() {
  echo "::error::$*"
  exit 1
}
contains() { case "$1" in *"$2"*) return 0 ;; esac; return 1; }

# Runs a command until it succeeds, for up to $1 seconds.
within() {
  local deadline=$((SECONDS + $1))
  shift
  until "$@" > /dev/null 2>&1; do
    [ "$SECONDS" -lt "$deadline" ] || return 1
    sleep 2
  done
}

# Waits for Docker's health check to pass, as SealSkin waits for a gateway.
healthy() {
  local name=$1 seconds=${2:-150} state
  local deadline=$((SECONDS + seconds))
  while state=$(docker inspect -f '{{.State.Status}} {{if .State.Health}}{{.State.Health.Status}}{{end}}' "$name"); do
    case "$state" in
      "running healthy") return 0 ;;
      exited* | dead*) fail "$name exited before its health check passed" ;;
    esac
    [ "$SECONDS" -lt "$deadline" ] || fail "$name is not healthy after $seconds s ($state)"
    sleep 2
  done
  fail "$name is gone"
}

diagnose() {
  local id name
  for id in $(docker ps -aq --filter "label=$TAG"); do
    name=$(docker inspect -f '{{.Name}}' "$id")
    echo "::group::${name#/}"
    docker logs --tail 60 "$id" 2>&1 || true
    if [ "$(docker inspect -f '{{.State.Running}}' "$id")" = true ]; then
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
  [ "$rc" -eq 0 ] || diagnose
  docker ps -aq --filter "label=$TAG" | xargs -r docker rm -f > /dev/null
  docker network rm "$NET" "$SESSIONS" > /dev/null 2>&1 || true
  rm -rf "$WORK"
  exit "$rc"
}
trap cleanup EXIT

# --- The server's keys, and the profile as SealSkin renders it (`vpn.render`) ----------------

pki() {
  local d=$WORK/pki
  mkdir -p "$d"
  cat > "$d/openssl.cnf" << 'CNF'
[req]
distinguished_name = dn
prompt = no
[dn]
CN = sealskin-vpn-test
[ca]
basicConstraints = critical,CA:TRUE
keyUsage = critical,keyCertSign,cRLSign
subjectKeyIdentifier = hash
[server]
basicConstraints = CA:FALSE
keyUsage = critical,digitalSignature,keyEncipherment
extendedKeyUsage = serverAuth
subjectKeyIdentifier = hash
authorityKeyIdentifier = keyid
CNF
  openssl req -x509 -config "$d/openssl.cnf" -extensions ca -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 \
    -nodes -days 2 -subj /CN=sealskin-vpn-test-ca -keyout "$d/ca.key" -out "$d/ca.crt" 2> /dev/null
  openssl req -new -config "$d/openssl.cnf" -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 \
    -nodes -subj /CN=server -keyout "$d/server.key" -out "$d/server.csr" 2> /dev/null
  openssl x509 -req -in "$d/server.csr" -CA "$d/ca.crt" -CAkey "$d/ca.key" -set_serial 2 -days 2 \
    -extfile "$d/openssl.cnf" -extensions server -out "$d/server.crt" 2> /dev/null
  {
    echo "-----BEGIN OpenVPN Static key V1-----"
    openssl rand -hex 256 | fold -w 32
    echo "-----END OpenVPN Static key V1-----"
  } > "$d/tls-crypt.key"
  openssl rand -hex 16 > "$d/password"
}

server_files() {
  local d=$WORK/server
  mkdir -p "$d"
  cp "$WORK/pki/ca.crt" "$WORK/pki/server.crt" "$WORK/pki/server.key" "$WORK/pki/tls-crypt.key" "$WORK/pki/password" "$d/"
  cat > "$d/check.sh" << 'SH'
#!/bin/sh
# auth-user-pass-verify via-file: the username and the password, a line each.
[ "$(sed -n 1p "$1")" = sealskin ] && [ "$(sed -n 2p "$1")" = "$(cat /etc/openvpn-test/password)" ]
SH
  # Once the tunnel has its address, a DNS server on it that alone knows the check's name.
  cat > "$d/up.sh" << SH
#!/bin/sh
pidof dnsmasq > /dev/null || exec dnsmasq --user=root --no-resolv --no-hosts --bind-interfaces \
  --listen-address=$SERVER_TUN_IP --address=/$CHECK_NAME/$CHECK_ANSWER
SH
  chmod 0755 "$d/check.sh" "$d/up.sh"
  cat > "$d/server.conf" << CONF
port 1194
proto udp
dev tun
topology subnet
server 10.8.0.0 255.255.255.0
ca /etc/openvpn-test/ca.crt
cert /etc/openvpn-test/server.crt
key /etc/openvpn-test/server.key
dh none
tls-crypt /etc/openvpn-test/tls-crypt.key
verify-client-cert none
username-as-common-name
duplicate-cn
script-security 2
auth-user-pass-verify /etc/openvpn-test/check.sh via-file
up /etc/openvpn-test/up.sh
push "dhcp-option DNS $SERVER_TUN_IP"
keepalive 10 60
verb 3
CONF
  cat > "$d/start.sh" << SH
#!/bin/sh
# OpenVPN of the version asked for, and the tunnel's traffic out to the internet.
set -eu
apk add --no-cache "openvpn~\$1" dnsmasq nftables > /dev/null
openvpn --version | head -n 1
nft -f - << RULES
table ip nat {
  chain postrouting {
    type nat hook postrouting priority 100;
    oifname "eth0" masquerade
  }
}
RULES
exec openvpn --config /etc/openvpn-test/server.conf
SH
}

# The files of an OpenVPN profile a gateway or hub mounts, as `vpn.render` writes them; the
# template is what the import keeps of a provider's config: no remote lines, the files inline.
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
  {
    printf '%s\n' client "dev tun" "resolv-retry infinite" persist-key persist-tun "remote-cert-tls server" auth-user-pass "verb 3"
    echo "<ca>"
    cat "$WORK/pki/ca.crt"
    echo "</ca>"
    echo "<tls-crypt>"
    cat "$WORK/pki/tls-crypt.key"
    echo "</tls-crypt>"
  } > "$d/client.ovpn"
  printf 'sealskin\n%s\n' "$(cat "$WORK/pki/password")" > "$d/auth.txt"
  echo "nameserver $GATEWAY_IP" > "$d/resolv.conf"
}

server_up() { contains "$(docker logs "$TAG-server" 2>&1)" "Initialization Sequence Completed"; }

start_server() {
  local version=$1 alpine=$2 logs found
  docker run -d --name "$TAG-server" --label "$TAG" --network "$NET" --ip "$SERVER_IP" \
    --cap-add NET_ADMIN --device /dev/net/tun --sysctl net.ipv4.ip_forward=1 \
    -v "$WORK/server:/etc/openvpn-test:ro" "$alpine" sh /etc/openvpn-test/start.sh "$version" > /dev/null
  within 120 server_up || fail "the OpenVPN $version server did not start"
  logs=$(docker logs "$TAG-server" 2>&1)
  found=$(awk '/^OpenVPN [0-9]/ {print $1, $2; exit}' <<< "$logs")
  say "server: $found"
  [ "${found%.*}" = "OpenVPN $version" ] || fail "the server is $found, not OpenVPN $version"
}

# --- A Docker gateway and a session behind it ------------------------------------------------

start_gateway() {
  docker create --name "$TAG-gateway" --label "$TAG" --cap-add NET_ADMIN --device /dev/net/tun \
    --sysctl net.ipv4.ip_forward=1 --sysctl net.ipv6.conf.all.disable_ipv6=1 \
    -v "$WORK/gateway:/run/sealskin-vpn:ro" --network "$SESSIONS" --ip "$GATEWAY_IP" "$IMAGE" > /dev/null
  docker network connect "$NET" "$TAG-gateway"
  docker start "$TAG-gateway" > /dev/null
  healthy "$TAG-gateway"
}

session_reaches_the_server() {
  docker exec "$TAG-session" ping -c 2 -W 3 "$SERVER_TUN_IP" > /dev/null \
    || fail "the session does not reach the server through the gateway"
  local answer logs last
  answer=$(docker exec "$TAG-session" nslookup "$CHECK_NAME" 2>&1 || true)
  contains "$answer" "$CHECK_ANSWER" || fail "the session does not resolve through the DNS server the server pushed: $answer"
  # The gateway's last run says which servers it resolves through.
  logs=$(docker logs "$TAG-gateway" 2>&1)
  last=$(awk '/sessions resolve through/ {line = $0} END {print line}' <<< "$logs")
  contains "$last" "sessions resolve through $SERVER_TUN_IP " || fail "the gateway does not resolve through the DNS server the server pushed: $last"
}

gateway_against() {
  local version=$1 alpine=$2 expected=$3 log agreement
  say "A gateway against an OpenVPN $version server"
  start_server "$version" "$alpine"
  start_gateway
  docker run -d --name "$TAG-session" --label "$TAG" --network "$SESSIONS" \
    -v "$WORK/gateway/resolv.conf:/etc/resolv.conf:ro" "$IMAGE" sleep 3600 > /dev/null
  docker run --rm --label "$TAG" --network "container:$TAG-session" --cap-add NET_ADMIN "$IMAGE" route "$GATEWAY_IP"
  session_reaches_the_server
  log=$(docker exec "$TAG-gateway" cat /run/sealskin-vpn-state/openvpn.log)
  agreement=$(grep -o "key agreement: [A-Za-z0-9-]*" <<< "$log" | tail -n 1 || true)
  say "${agreement:-no key agreement logged}"
  [ "$agreement" = "key agreement: $expected" ] || fail "the gateway agreed on '${agreement#key agreement: }' with OpenVPN $version, not $expected"
  if [ "$version" = 2.7 ]; then
    say "Docker starts the gateway anew"
    docker restart -t 5 "$TAG-gateway" > /dev/null
    healthy "$TAG-gateway"
    session_reaches_the_server
  fi
  docker rm -f "$TAG-gateway" "$TAG-session" > /dev/null
  say "ok: OpenVPN $version"
}

# --- A Kubernetes hub and its spokes ---------------------------------------------------------

keypair() { docker run --rm "$IMAGE" sh -c 'k=$(wg genkey); printf "%s %s\n" "$k" "$(printf "%s\n" "$k" | wg pubkey)"'; }

start_hub() {
  docker run -d --name "$TAG-hub" --label "$TAG" --network "$NET" --ip "$HUB_IP" \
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
  if [ -n "$psk" ]; then echo "SPOKE_PRESHARED_KEY=$psk" >> "$WORK/$name.env"; fi
}

start_spoke() {
  docker run -d --name "$TAG-$1" --label "$TAG" --network "$NET" --cap-add NET_ADMIN \
    --env-file "$WORK/$1.env" "$IMAGE" spoke > /dev/null
}

# Whether an interface has had a handshake with a peer.
handshaken() {
  local shakes when
  shakes=$(docker exec "$1" wg show "$2" latest-handshakes)
  when=$(awk -v peer="$3" '$1 == peer {print $2}' <<< "$shakes")
  [ "${when:-0}" -gt 0 ]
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
  [ "$hub $spoke" = "$key $key" ] || fail "with $name, the hub holds a preshared key: $hub, the spoke: $spoke; both should: $key"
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
docker network create --internal --subnet 172.31.0.0/24 --label "$TAG" "$SESSIONS" > /dev/null
pki
server_files
profile_files "$WORK/gateway"
gateway_against 2.6 "$ALPINE_321" x25519
docker rm -f "$TAG-server" > /dev/null
gateway_against 2.7 "$ALPINE_324" X25519MLKEM768
hub_and_spokes
say "All passed"
