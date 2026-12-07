#!/bin/sh
# The tags a push to main publishes the VPN gateway image under, one per line.
#
# `main` and `main-<short commit>` always. `<version>` and `latest` only while the registry has no
# `<version>` yet: the push that brings a new VERSION, a release's, publishes them, and none after
# it, so a release's image never changes once it is out and `latest` is the newest release. Any
# answer of the registry but "there" or "not there" fails the step rather than guess.
#
# Usage: tags.sh <registry>/<repository> <version> <commit>
# REGISTRY_USER and REGISTRY_PASSWORD, when set, sign in to the registry's token service; GHCR
# takes the workflow's GITHUB_TOKEN. They reach curl on its stdin, never its command line.
set -eu
image=$1
version=$2
commit=$3
registry=${image%%/*}
repository=${image#*/}

case "$version" in
  "" | *[!0-9A-Za-z._-]*)
    echo "'$version' is not a version an image tag can carry" >&2
    exit 1
    ;;
esac

# Without credentials the token is an anonymous one, which a public image's tags answer to.
credentials=""
[ -z "${REGISTRY_PASSWORD:-}" ] || credentials=$(printf 'user = "%s:%s"' "${REGISTRY_USER:-}" "$REGISTRY_PASSWORD")
token=$(printf '%s\n' "$credentials" \
  | curl -sS --retry 3 -K - "https://$registry/token?service=$registry&scope=repository:$repository:pull" \
  | sed -n 's/.*"token" *: *"\([^"]*\)".*/\1/p')
[ -n "$token" ] || {
  echo "$registry gave no token to read $repository" >&2
  exit 1
}
status=$(printf 'header = "Authorization: Bearer %s"\n' "$token" \
  | curl -sS --retry 3 -K - -I -o /dev/null -w '%{http_code}' \
    -H "Accept: application/vnd.oci.image.index.v1+json, application/vnd.docker.distribution.manifest.list.v2+json, application/vnd.oci.image.manifest.v1+json, application/vnd.docker.distribution.manifest.v2+json" \
    "https://$registry/v2/$repository/manifests/$version")
case "$status" in
  200) release=no ;;
  404) release=yes ;;
  *)
    echo "$registry answered $status for $image:$version; publishing nothing rather than guess" >&2
    exit 1
    ;;
esac

echo "$image:main"
echo "$image:main-$(printf '%.7s' "$commit")"
if [ "$release" = yes ]; then
  echo "$image:$version"
  echo "$image:latest"
  echo "$image:$version is new: publishing it and latest" >&2
else
  echo "$image:$version is out already: leaving it and latest as they are" >&2
fi
