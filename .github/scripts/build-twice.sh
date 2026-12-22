#!/usr/bin/env bash
set -euo pipefail

if [ "$#" -ne 2 ]; then
  echo "usage: build-twice.sh <target triple> <output directory>" >&2
  exit 2
fi

scripts=$(dirname "$(realpath "$0")")
repository=$(git -C "$scripts" rev-parse --show-toplevel)
revision=$(git -C "$repository" rev-parse HEAD)
triple=$1
out=$2
mkdir -p "${RUNNER_TEMP:-/tmp}"
work=$(mktemp -d -p "${RUNNER_TEMP:-/tmp}" release.XXXXXX)
trap 'rm -rf "$work"' EXIT

build() {
  local checkout=$1 result=$2
  mkdir -p "$(dirname "$checkout")"
  git -c advice.detachedHead=false clone --quiet --no-local "file://$repository" "$checkout"
  git -C "$checkout" -c advice.detachedHead=false checkout --quiet --detach "$revision"
  "$scripts/build-release.sh" "$checkout" "$checkout-target" "$triple" "$result"
}

build "$work/a" "$work/first"
build "$work/another/directory/b" "$work/second"

mkdir -p "$out"
(cd "$work/first" && sha256sum -- *) > "$work/first.sums"
(cd "$work/second" && sha256sum -- *) > "$work/second.sums"
if ! diff "$work/first.sums" "$work/second.sums"; then
  echo "ERROR: two builds of $revision in two directories differ" >&2
  exit 1
fi
cp "$work/first/"* "$out/"
cat "$work/first.sums"
