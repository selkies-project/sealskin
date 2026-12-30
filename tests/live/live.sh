#!/usr/bin/env bash
# Runs a server image and a gateway image as an operator does, on a real Docker engine: the upgrade
# of a used server with a session running, the hosts where the node's router cannot run, and two
# sessions that must not reach each other, over restarts and crashes too.
#
# The sessions are a small web server on port 3000, so nothing of a desktop is tried here. The API
# is spoken to through the server's own Caddy, as the web app does with the root key.
#
# 1. The previous release gets an application, a user, a home with a file, and a share with a
#    password, and starts a session. This tree's image takes its place on the same files: all of it
#    is there, the share opens with its password alone, and the session still answers.
# 2. A session starts on a network of its own, with the router and the host's route; all three go
#    with the last session. An image pinned by its digest is pulled. With a gateway image that has
#    no router a launch is refused, naming the image, and with `none` for the sessions' range it
#    starts, which the log warns of once.
# 3. Of two sessions, neither reaches the other: by its address, by its name, by a route through
#    the server's container or the router, or by frames sent to the server's hardware address; nor
#    does one reach a session of another server whose router is on the same network. Both
#    answer again after the router crashed and the server was killed. One whose container the engine
#    started again gets its way out back, and one whose link something on the host took down answers
#    again.
#
# Usage: live.sh <server image> <gateway image> <previous server image> <previous gateway image>
#
# Everything made is named after SEALSKIN_LIVE_NAME (`sealskin-live`) and removed at the end. The
# server listens on SEALSKIN_LIVE_PORT (28843), and takes its networks from SEALSKIN_LIVE_NET, the
# first two numbers of a free /16 (`10.248`). SEALSKIN_LIVE_SOCKET is the engine's socket where it is not
# /var/run/docker.sock. It takes jq, curl and openssl.
set -euo pipefail

SERVER_IMAGE=${1:?usage: live.sh <server image> <gateway image> <previous server image> <previous gateway image>}
GATEWAY_IMAGE=${2:?the gateway image}
PREVIOUS_SERVER=${3:?the previous server image}
PREVIOUS_GATEWAY=${4:?the previous gateway image}
NAME=${SEALSKIN_LIVE_NAME:-sealskin-live}
PORT=${SEALSKIN_LIVE_PORT:-28843}
NET=${SEALSKIN_LIVE_NET:-10.248}
HOST=sealskin.test
BASE=https://$HOST:$PORT
SOCKET=${SEALSKIN_LIVE_SOCKET:-/var/run/docker.sock}
REGISTRY=localhost:$((PORT + 1))
APP=$REGISTRY/$NAME-app
ROUTER=sealskin-router-$NAME
WORK=$(mktemp -d)

say() { echo "== $*"; }
# On stderr, since it may end a command substitution, whose caller then ends by `set -e`.
fail() {
  echo "::error::$*" >&2
  exit 1
}

# Runs a command until it succeeds, for up to $1 seconds.
within() {
  local deadline=$((SECONDS + $1))
  shift
  until "$@" > /dev/null 2>&1; do
    [[ "$SECONDS" -lt "$deadline" ]] || return 1
    sleep 0.5
  done
}

cleanup() {
  local rc=$?
  if [[ "$rc" -ne 0 ]]; then
    echo "::group::The server's log"
    docker logs --tail 80 "$NAME" 2>&1 | cut -c1-400 || true
    echo "::endgroup::"
  fi
  # The sessions, the router and the networks a server made carry its name.
  docker rm -f -v "$NAME" > /dev/null 2>&1 || true
  docker ps -aq --filter "label=app.kubernetes.io/instance=$NAME" | xargs -r docker rm -f -v > /dev/null || true
  docker ps -aq --filter "label=$NAME" | xargs -r docker rm -f -v > /dev/null || true
  docker network ls -q --filter "label=app.kubernetes.io/instance=$NAME" | xargs -r docker network rm > /dev/null || true
  docker run --rm --network host --cap-add NET_ADMIN --entrypoint sh "$GATEWAY_IMAGE" -c \
    "sealskin-vpn hostroute del $NET.128.0/17; sealskin-vpn hostroute del $NET.32.0/19" || true
  docker network rm "$NAME-other" > /dev/null 2>&1 || true
  docker network rm "$NAME" > /dev/null 2>&1 || true
  docker images -q "$APP" | sort -u | xargs -r docker rmi -f > /dev/null 2>&1 || true
  # What the server's container wrote may be another user's.
  docker run --rm --entrypoint sh -v "$WORK:/work" "$GATEWAY_IMAGE" -c 'rm -rf /work/*' || true
  rmdir "$WORK" || true
  exit "$rc"
}
trap cleanup EXIT

# --- The server, and its API as the web app calls it -----------------------------------------

# Starts the server image $1 with the gateway image $2 on the same files; further arguments go to
# `docker run`. RANGE is where the sessions' own networks come from: empty sets nothing, which is
# the server as it comes.
RANGE="$NET.128.0/17"
server() {
  local image=$1 gateway=$2
  shift 2
  docker rm -f -v "$NAME" > /dev/null 2>&1 || true
  docker run -d --name "$NAME" --hostname "$NAME" --network "$NAME" -p "127.0.0.1:$PORT:8443" \
    -v "$WORK/config:/config" -v "$WORK/storage:/storage" -v "$SOCKET:/var/run/docker.sock" \
    -e PUID="$(id -u)" -e PGID="$(id -g)" -e HOST_URL="$HOST" -e SEALSKIN_VPN_IMAGE="$gateway" \
    ${RANGE:+-e "SEALSKIN_SESSION_SUBNETS=$RANGE"} -e SEALSKIN_VPN_SUBNETS="$NET.64.0/18" \
    -e SEALSKIN_AUTO_UPDATE_APPS=false "$@" "$image" > /dev/null
  within 120 sign_in || fail "no sign-in with the root key on $image"
}

web() { curl -ksS -m 200 --resolve "*:$PORT:127.0.0.1" -b "$WORK/jar" -H "Origin: $BASE" "$@"; }

sign_in() {
  local key
  key=$(docker exec "$NAME" cat /config/root_key) || return 1
  [[ "$(jq -n --arg key "$key" '{$key}' | web -c "$WORK/jar" -o /dev/null -w '%{http_code}' \
    -H 'Content-Type: application/json' --data-binary @- "$BASE/api/auth/key")" = 200 ]]
}

# The answer to a request, $3 its JSON body; the status goes to $WORK/status.
api() {
  local method=$1 path=$2 body=${3:-}
  web -X "$method" -o "$WORK/answer" -w '%{http_code}' ${body:+-H 'Content-Type: application/json' --data-binary "$body"} \
    "$BASE$path" > "$WORK/status"
  cat "$WORK/answer"
}
refused() { [[ "$(cat "$WORK/status")" -ge 300 ]]; }
must() {
  local answer
  answer=$(api "$@")
  if refused; then fail "$1 $2: $(cat "$WORK/status") $answer"; fi
  echo "$answer"
}

install_app() {
  must POST /api/admin/apps/installed "$(jq -n --arg id "$1" --arg image "$2" '{$id, name: $id, logo: "", url: "https://example.com",
    source: "live", source_app_id: $id, provider: "docker", home_directories: true, users: ["all"], groups: [], app_template: "Default",
    provider_config: {$image, port: 3000, nvidia_support: false, dri3_support: false, type: "app", url_support: false,
      open_support: false, extensions: [], autostart: false, docker_overrides: null}}')" > /dev/null
}

# Launches the application $1; the new session's id.
launch() {
  must POST /api/launch/simple "$(jq -n --arg id "$1" '{application_id: $id, wayland_mode: false}')" | jq -er .session_id
}
stop() { must DELETE "/api/admin/sessions/$1" > /dev/null; }

container_of() { docker ps --filter "name=^sealskin-${1%%-*}-" --format '{{.Names}}'; }
# The address of container $1 on network $2.
address_on() { docker inspect -f "{{with index .NetworkSettings.Networks \"$2\"}}{{.IPAddress}}{{end}}" "$1"; }
network_of() { docker inspect -f '{{range $name, $_ := .NetworkSettings.Networks}}{{$name}}{{end}}' "$1"; }
# Whether the server reaches the session container $1, as its proxy does.
answers() { docker exec "$NAME" curl -fsS -m 3 -o /dev/null "http://$(address_on "$1" "$(network_of "$1")"):3000/"; }
gone() { [[ -z "$(docker ps -aq --filter "name=^$ROUTER\$")$(docker network ls -q --filter "name=sealskin-session-" --filter "label=app.kubernetes.io/instance=$NAME")" ]]; }

# --- A registry of its own, and the session image in it ---------------------------------------

# Fetches the images that are not here, again where a registry turns it away for the moment.
fetch() {
  local image tries
  for image in "$@"; do
    for tries in 1 2 3 4 5 6; do
      docker image inspect "$image" > /dev/null 2>&1 || docker pull -q "$image" > /dev/null && break
      [[ "$tries" -lt 6 ]] || fail "$image could not be pulled"
      sleep $((tries * 5))
    done
  done
}

prepare() {
  fetch registry:2 busybox:1 "$PREVIOUS_SERVER" "$PREVIOUS_GATEWAY"
  mkdir -p "$WORK/config/ssl" "$WORK/storage" "$WORK/app"
  openssl req -x509 -newkey rsa:2048 -nodes -days 2 -subj "/CN=$HOST" -addext "subjectAltName=DNS:$HOST,DNS:*.$HOST" \
    -keyout "$WORK/config/ssl/proxy_key.pem" -out "$WORK/config/ssl/proxy_cert.pem" 2> /dev/null
  docker network create --subnet "$NET.0.0/24" "$NAME" > /dev/null
  docker run -d --name "$NAME-registry" --label "$NAME" -p "127.0.0.1:$((PORT + 1)):5000" registry:2 > /dev/null
  echo "a session" > "$WORK/app/index.html"
  cat > "$WORK/app/Dockerfile" << 'APP'
FROM busybox:1
COPY index.html /www/index.html
COPY index.html /usr/share/selkies/selkies-dashboard/index.html
# The server looks for the session, and for its stream's route, under the path it serves it at.
CMD d=/www${SUBFOLDER%/}; mkdir -p "$d/api"; [ "$d" = /www ] || cp /www/index.html "$d/"; cp /www/index.html "$d/api/websockets"; exec httpd -f -p 3000 -h /www
APP
  docker build -q -t "$APP:latest" "$WORK/app" > /dev/null
  within 30 curl -fsS "http://$REGISTRY/v2/" || fail "the registry did not start"
  docker push -q "$APP:latest" > /dev/null
}

# --- 1. The upgrade of a used server ----------------------------------------------------------

upgrade() {
  local share old upload session
  say "A used server of the previous release"
  server "$PREVIOUS_SERVER" "$PREVIOUS_GATEWAY"
  install_app app "$APP:latest"
  must POST /api/admin/users '{"username": "alice", "settings": {"active": true, "group": "default"}}' > /dev/null
  must POST /api/homedirs '{"home_name": "work"}' > /dev/null
  upload=$(must POST /api/upload/initiate '{"filename": "a.txt", "total_size": 5}' | jq -er .upload_id)
  must POST /api/upload/chunk "$(jq -n --arg upload_id "$upload" '{$upload_id, chunk_index: 0, chunk_data_b64: "aGVsbG8="}')" > /dev/null
  must POST /api/files/upload_to_dir/work "$(jq -n --arg upload_id "$upload" '{$upload_id, path: "/", filename: "a.txt", total_chunks: 1}')" > /dev/null
  share=$(must POST /api/files/share '{"home_dir": "work", "path": "/a.txt", "password": "sesame"}' | jq -er .share_id)
  session=$(launch app)
  old=$(container_of "$session")
  answers "$old" || fail "the previous release's own session does not answer"

  say "This server on the same files"
  server "$SERVER_IMAGE" "$GATEWAY_IMAGE"
  [[ "$(must GET /api/admin/apps/installed | jq -r '.[].id')" = app ]] || fail "the application is gone"
  must POST /api/admin/data '{}' | jq -e '.users[] | select(.username == "alice")' > /dev/null || fail "the user is gone"
  must GET /api/homedirs | jq -e 'tostring | contains("work")' > /dev/null || fail "the home is gone"
  [[ "$(web -L --data-urlencode password=sesame "$BASE/public/$share")" = hello ]] || fail "the share does not open with its password"
  [[ "$(web -L --data-urlencode password=wrong "$BASE/public/$share")" != hello ]] || fail "the share opens with another password"
  must GET /api/sessions | jq -e 'length == 1' > /dev/null || fail "the session is not listed"
  answers "$old" || fail "the server does not reach the session the previous release started"
  stop "$session"
  say "ok: nothing was lost, and the session went on"
}

# --- 2. What a launch makes, and the hosts without a router ------------------------------------

launches() {
  local session pinned answer took
  say "A session's network, the router, and the host's route"
  session=$(launch app)
  answers "$(container_of "$session")" || fail "the session does not answer"
  docker network inspect "sealskin-session-$session" > /dev/null || fail "the session has no network of its own"
  docker run --rm --network host "$GATEWAY_IMAGE" ip route show exact "$NET.128.0/17" | grep -q proto || fail "the host has no route to the sessions"
  [[ "$(docker inspect -f '{{.HostConfig.RestartPolicy.Name}}' "$ROUTER")" = no ]] || fail "the engine starts the router with itself, which may take the server's address"
  stop "$session"
  within 120 gone || fail "the router or a network outlives the last session"
  say "ok: they come with the first session and go with the last"

  pinned=$(docker image inspect -f '{{index .RepoDigests 0}}' "$APP:latest")
  docker rmi -f "$APP:latest" > /dev/null
  install_app pinned "$pinned"
  session=$(launch pinned)
  stop "$session"
  say "ok: an image pinned by its digest is pulled"

  server "$SERVER_IMAGE" "$PREVIOUS_GATEWAY"
  took=$SECONDS
  answer=$(api POST /api/launch/simple '{"application_id": "pinned", "wayland_mode": false}')
  took=$((SECONDS - took))
  refused || fail "a launch without a router was not refused"
  [[ "$answer" == *"$PREVIOUS_GATEWAY"* && "$answer" == *SEALSKIN_SESSION_SUBNETS=none* ]] || fail "the refusal does not say what is wrong: $answer"
  say "ok: a gateway image without a router is refused after $took s"

  RANGE='' server "$SERVER_IMAGE" "$PREVIOUS_GATEWAY"
  session=$(launch pinned)
  [[ "$(network_of "$(container_of "$session")")" = "$NAME" ]] || fail "the session is not on the server's network"
  [[ "$(docker logs "$NAME" 2>&1 | grep -c "Sessions run on the server's network, the default")" = 1 ]] || fail "the log does not say so once"
  stop "$session"
  say "ok: with nothing set the sessions share the server's network, and the log says so"
}

# --- 3. Two sessions --------------------------------------------------------------------------

# Runs a command as root of the network of container $1, with more rights than a session has.
inside() {
  local container=$1
  shift
  docker run --rm --label "$NAME" --network "container:$container" --cap-add NET_ADMIN --cap-add NET_RAW --entrypoint sh "$GATEWAY_IMAGE" -c "$*"
}

# Nothing session A sends arrives at session B, whichever neighbor of both it is handed to.
apart() {
  local a=$1 b=$2 net_a net_b to neighbor arrived
  net_a=$(network_of "$a") net_b=$(network_of "$b") to=$(address_on "$b" "$(network_of "$b")")
  inside "$b" "nft 'table inet live { chain in { type filter hook prerouting priority -300; ip saddr $(address_on "$a" "$net_a") counter; }; }'"
  for neighbor in "$(address_on "$NAME" "$net_a")" "$(address_on "$ROUTER" "$net_a")"; do
    if inside "$a" "ip route replace $to/32 via $neighbor && nc -z -w 2 $to 3000"; then fail "a session reaches another through $neighbor"; fi
    # B's address on the neighbor's hardware address: what a session with raw sockets can send.
    inside "$a" "set -e
      ip route del $to/32
      ping -c 1 -W 2 $neighbor > /dev/null
      mac=\$(ip neigh show $neighbor | awk '{for (i = 1; i < NF; i++) if (\$i == \"lladdr\") print \$(i + 1)}')
      ip route add $to/32 dev eth0
      ip neigh replace $to lladdr \$mac dev eth0
      ping -c 5 -i 0.2 -W 1 $to > /dev/null || true
      ip neigh del $to dev eth0
      ip route del $to/32" || fail "no frame could be sent to $neighbor for another session"
  done
  if inside "$a" "nc -z -w 2 $to 3000 || ping -c 1 -W 1 $to > /dev/null || nc -z -w 2 $(address_on "$NAME" "$net_b") 3000"; then fail "a session reaches another"; fi
  if inside "$a" "nslookup $b" | grep -q "$to"; then fail "a session is told another's address"; fi
  arrived=$(inside "$b" "nft list table inet live; nft delete table inet live" | grep -o 'packets [0-9]*' | cut -d' ' -f2)
  [[ "$arrived" = 0 ]] || fail "$arrived packets of a session arrived at another"
}

# The router and a session of another server on this one's network, with a range of its own: the
# network's containers reach that session, and no session of either server one of the other's.
another_server() {
  local a=$1 range=$NET.32.0/19 other=$NAME-other session=$NET.32.17
  docker network create --internal -d macvlan --subnet "$NET.32.0/27" "$other" > /dev/null
  docker run -d --name "$other-router" --label "$NAME" --network "$NAME" --cap-add NET_ADMIN --cap-add NET_RAW \
    --sysctl net.ipv4.ip_forward=1 -e SESSIONS_NET="$range" "$GATEWAY_IMAGE" router > /dev/null
  docker network connect --ip "$NET.32.2" "$other" "$other-router"
  docker run -d --name "$other-session" --label "$NAME" --network "$other" --ip "$session" "$APP:latest" > /dev/null
  inside "$other-session" "ip route replace default via $NET.32.2"
  docker run --rm --network host --cap-add NET_ADMIN "$GATEWAY_IMAGE" hostroute add "$range" "$(address_on "$other-router" "$NAME")"
  within 20 docker run --rm --label "$NAME" --network "$NAME" busybox:1 nc -z -w 2 "$session" 3000 ||
    fail "a container of the server's network does not reach the other server's session"
  inside "$other-session" "nc -z -w 5 $(address_on "$NAME" "$NAME") 8443" || fail "the other server's session does not reach the server's network"
  if inside "$a" "nc -z -w 3 $session 3000 || ping -c 2 -W 1 $session > /dev/null"; then fail "a session reaches one of another server"; fi
  if inside "$other-session" "nc -z -w 3 $(address_on "$a" "$(network_of "$a")") 3000"; then fail "another server's session reaches one of this"; fi
  docker rm -f -v "$other-router" "$other-session" > /dev/null
}

two_sessions() {
  local a b first second crashed link
  say "Two sessions"
  server "$SERVER_IMAGE" "$GATEWAY_IMAGE"
  first=$(launch pinned)
  second=$(launch app)
  a=$(container_of "$first")
  b=$(container_of "$second")
  apart "$a" "$b"
  apart "$b" "$a"
  inside "$a" "nc -z -w 5 $NAME 8443" || fail "a session no longer reaches the server's network"
  say "ok: neither reaches the other"
  another_server "$a"
  say "ok: nor a session of another server on the same network"

  crashed=$(docker inspect -f '{{.State.StartedAt}}' "$ROUTER")
  docker exec "$ROUTER" sh -c 'kill "$(cat /run/sealskin-vpn-state/dnsmasq.pid)"'
  back() { [[ "$(docker inspect -f '{{.State.StartedAt}} {{.State.Health.Status}}' "$ROUTER")" != "$crashed"* ]] && [[ "$(docker inspect -f '{{.State.Health.Status}}' "$ROUTER")" = healthy ]]; }
  within 60 back || fail "the router did not come back"
  within 30 inside "$a" "nc -z -w 3 $NAME 8443" || fail "a session has no way out after the router crashed"
  docker kill "$NAME" > /dev/null
  docker start "$NAME" > /dev/null
  within 120 sign_in || fail "the server did not come back"
  must GET /api/sessions | jq -e 'length == 2' > /dev/null || fail "the server forgot a session"
  within 60 answers "$a" || fail "the first session does not answer after the crash"
  within 60 answers "$b" || fail "the second session does not answer after the crash"
  apart "$a" "$b"
  say "ok: both go on, still apart, after the router and the server crashed"

  docker restart -t 1 "$b" > /dev/null
  within 90 inside "$b" "nc -z -w 3 $NAME 8443" || fail "a session started again has no way out"
  link=dm-$(docker network inspect -f '{{.Id}}' "$(network_of "$a")" | cut -c1-12)
  docker run --rm --network host --cap-add NET_ADMIN "$GATEWAY_IMAGE" ip link set "$link" down
  if answers "$a"; then fail "the session answers over $link, which is down"; fi
  within 90 answers "$a" || fail "the server does not raise $link again"
  apart "$a" "$b"
  say "ok: nor does a container started again or a link taken down cut a session off for good"
}

prepare
upgrade
launches
two_sessions
say "All passed"
