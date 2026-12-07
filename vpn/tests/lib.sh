# shellcheck shell=bash disable=SC2034 # the variables are the sourcing script's
# What the VPN image's tests share (`image.sh`, `kind.sh`): an OpenVPN server in a container, which
# signs its users in with a username and a password, pushes a DNS server of its own that alone
# knows $CHECK_NAME, and forwards the tunnel to the internet; and the profile SealSkin keeps of it.
# The caller sets TAG, which names and labels the containers, and WORK, a directory of its own.

# The servers' Alpine by digest: 3.21 has OpenVPN 2.6 on OpenSSL 3.3, 3.24 OpenVPN 2.7 on OpenSSL 3.5.
ALPINE_321="alpine:3.21@sha256:bc21487101ae47172509130ee1092cc273a831968d64b617776d1f69c81e42ab"
ALPINE_324="alpine:3.24@sha256:f59abe656b692d901e184be3445e084786602108599d2a51d229c0f5a48c71bf"
# The server's tunnel: its own address, its DNS server's, and the answer only that DNS server gives.
SERVER_TUN_IP=10.8.0.1
CHECK_NAME=vpn-check.test
CHECK_ANSWER=10.8.0.77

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

# The template SealSkin keeps of the server's config: what the import leaves of a provider's, no
# remote lines and the files inline.
client_template() {
  printf '%s\n' client "dev tun" "resolv-retry infinite" persist-key persist-tun "remote-cert-tls server" auth-user-pass "verb 3"
  echo "<ca>"
  cat "$WORK/pki/ca.crt"
  echo "</ca>"
  echo "<tls-crypt>"
  cat "$WORK/pki/tls-crypt.key"
  echo "</tls-crypt>"
}

server_up() { contains "$(docker logs "$TAG-server" 2>&1)" "Initialization Sequence Completed"; }

# Starts the OpenVPN $1 server from Alpine $2 on the Docker network $3, at the address $4 or the
# one the network gives it, and sets SERVER_IP.
start_server() {
  local version=$1 alpine=$2 network=$3 address=${4:-} logs found
  local at=()
  [ -z "$address" ] || at=(--ip "$address")
  docker run -d --name "$TAG-server" --label "$TAG" --network "$network" "${at[@]}" \
    --cap-add NET_ADMIN --device /dev/net/tun --sysctl net.ipv4.ip_forward=1 \
    -v "$WORK/server:/etc/openvpn-test:ro" "$alpine" sh /etc/openvpn-test/start.sh "$version" > /dev/null
  within 120 server_up || fail "the OpenVPN $version server did not start"
  logs=$(docker logs "$TAG-server" 2>&1)
  found=$(awk '/^OpenVPN [0-9]/ {print $1, $2; exit}' <<< "$logs")
  say "server: $found"
  [ "${found%.*}" = "OpenVPN $version" ] || fail "the server is $found, not OpenVPN $version"
  SERVER_IP=$(docker inspect -f "{{(index .NetworkSettings.Networks \"$network\").IPAddress}}" "$TAG-server")
}
