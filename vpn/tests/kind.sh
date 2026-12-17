#!/usr/bin/env bash
# Runs the server's own Kubernetes code for VPN hubs and spokes (the kind tests of
# crates/sealskin/src/vpn/hubs/tests.rs) against a kind cluster, on a host with Docker, kind,
# kubectl, jq, the kernel's WireGuard and the Rust toolchain the server builds with (cargo, CMake,
# NASM); the VPN gateway image workflow runs it before the image is published.
#
# The cluster runs the image under test, loaded into it, and pulls the previous release's by
# digest. Its hubs leave through an OpenVPN 2.7 server on the cluster's Docker network (lib.sh).
# A namespace gets the server's service account and Role from kubernetes/sealskin.yml, and the
# tests sign in with that account's token, so they do what the server is granted and no more.
# The token, the server's password and the keys stay in files and off the output.
#
# kind runs its pods unconfined, so where the host has an AppArmor profile for /usr/bin/wg (Ubuntu
# 26.04 and later), that profile confines the hubs' and spokes' wg, which then reads no key outside
# /etc/wireguard. The image under test runs with the profile in place. The previous release hands
# wg its key at the Secret's path, so with SEALSKIN_KIND_UNLOAD_WG_PROFILE=1 (CI's runner) the
# profile is unloaded before its test; elsewhere that test fails on such a host. A cluster's own
# runtime confines its pods by a profile of its own, which no host profile reaches.
#
# Usage: kind.sh <image> <previous image>
set -euo pipefail

IMAGE=${1:?usage: kind.sh <image> <previous image>}
PREVIOUS=${2:?usage: kind.sh <image> <previous image>}
TAG=sealskin-vpn-kind
CLUSTER=sealskin-vpn
NAMESPACE=sealskin
# kind v0.33.0's node image of Kubernetes 1.37.0, as its release lists it.
NODE_IMAGE="kindest/node:v1.37.0@sha256:a1ed56cfb0e7b93589bdf97c8cd566405a265939e3620fc4f5de89adff580ae5"
# kind's pod and Service networks, and its Docker network's range: what a session pod and a hub
# reach beside the tunnel (`vpn_local_cidrs`). The OpenVPN server's tunnel is not among them.
LOCAL_CIDRS=10.244.0.0/16,10.96.0.0/12,172.16.0.0/12
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
WORK=$(mktemp -d)
# shellcheck source=vpn/tests/lib.sh
. "$(dirname "$0")/lib.sh"

diagnose() {
  local pod container
  kubectl -n "$NAMESPACE" get pods -o wide || true
  for pod in $(kubectl -n "$NAMESPACE" get pods -o name 2> /dev/null); do
    echo "::group::${pod#pod/}"
    kubectl -n "$NAMESPACE" describe "$pod" | tail -n 30 || true
    kubectl -n "$NAMESPACE" logs "$pod" --all-containers --prefix --tail 60 || true
    kubectl -n "$NAMESPACE" logs "$pod" --all-containers --prefix --previous --tail 60 2> /dev/null || true
    for container in gateway vpn; do
      kubectl -n "$NAMESPACE" exec "$pod" -c "$container" -- sh -c '
        if [ -f /run/sealskin-vpn-state/openvpn.log ]; then echo "--- openvpn.log"; tail -n 40 /run/sealskin-vpn-state/openvpn.log; fi
        echo "--- ip route"; ip route 2>&1
        echo "--- nft"; nft list ruleset 2>&1
        echo "--- wg"; wg show 2>&1' 2> /dev/null || true
    done
    echo "::endgroup::"
  done
  echo "::group::the OpenVPN server"
  docker logs --tail 60 "$TAG-server" 2>&1 || true
  echo "::endgroup::"
}

cleanup() {
  local rc=$?
  [[ "$rc" -eq 0 ]] || diagnose
  kind delete cluster --name "$CLUSTER" > /dev/null 2>&1 || true
  docker rm -f "$TAG-server" > /dev/null 2>&1 || true
  rm -rf "$WORK"
  exit "$rc"
}
trap cleanup EXIT

say "A kind cluster with the image under test"
kind create cluster --name "$CLUSTER" --image "$NODE_IMAGE" --wait 180s
kind load docker-image "$IMAGE" --name "$CLUSTER"

say "The OpenVPN server its hubs leave through"
pki
server_files
start_server 2.7 "$ALPINE_324" kind
{
  echo "remote $SERVER_IP 1194 udp"
  client_template
} > "$WORK/provider.ovpn"

say "The server's service account and Role"
kubectl create namespace "$NAMESPACE"
# kubectl writes the file's objects one after another, or as one List
kubectl -n "$NAMESPACE" create --dry-run=client -o json -f "$ROOT/kubernetes/sealskin.yml" \
  | jq 'if .kind == "List" then .items[] else . end
    | select(.kind == "ServiceAccount" or .kind == "Role" or .kind == "RoleBinding")' \
  | kubectl -n "$NAMESPACE" apply -f -
kubectl -n "$NAMESPACE" create token sealskin --duration 1h > "$WORK/token"
kubectl config view --raw --minify -o jsonpath='{.clusters[0].cluster.certificate-authority-data}' | base64 -d > "$WORK/ca.crt"

SEALSKIN_KIND_API=$(kubectl config view --minify -o jsonpath='{.clusters[0].cluster.server}')
export SEALSKIN_KIND_TESTS=required \
  SEALSKIN_KIND_API SEALSKIN_KIND_CA="$WORK/ca.crt" SEALSKIN_KIND_TOKEN="$WORK/token" \
  SEALSKIN_KIND_NAMESPACE="$NAMESPACE" SEALSKIN_KIND_IMAGE="$IMAGE" SEALSKIN_KIND_PREVIOUS_IMAGE="$PREVIOUS" \
  SEALSKIN_KIND_PROFILE="$WORK/provider.ovpn" SEALSKIN_KIND_PASSWORD="$WORK/pki/password" \
  SEALSKIN_KIND_LOCAL_CIDRS="$LOCAL_CIDRS" SEALSKIN_KIND_SERVER_TUN_IP="$SERVER_TUN_IP"
cd "$ROOT"
TESTS=vpn::hubs::tests
say "The server's tests, built"
cargo test --locked -p sealskin --lib --no-run

say "The server's code against it, with the image under test"
cargo test --locked -p sealskin --lib -- --exact \
  "$TESTS::a_spoke_and_its_hub_hold_its_key_and_a_hub_reconcile_starts_again_takes_it_back"

say "The server's code against it, with the previous release"
if [[ "${SEALSKIN_KIND_UNLOAD_WG_PROFILE:-}" = 1 ]] && [[ -f /etc/apparmor.d/wg ]]; then
  sudo apparmor_parser -R /etc/apparmor.d/wg
  say "unloaded the host's AppArmor profile for /usr/bin/wg"
fi
cargo test --locked -p sealskin --lib -- --exact \
  "$TESTS::a_hub_of_the_previous_image_gives_its_spoke_no_key_and_carries_it_all_the_same"
say "All passed"
