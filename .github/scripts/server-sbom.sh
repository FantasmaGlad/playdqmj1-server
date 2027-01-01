#!/usr/bin/env bash
set -euo pipefail

if [ "$#" -ne 3 ]; then
  echo "usage: server-sbom.sh <checkout> <target triple> <output directory>" >&2
  exit 2
fi

checkout=$(realpath "$1")
triple=$2
out=$(realpath -m "$3")
revision=$(git -C "$checkout" rev-parse HEAD)
version=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$checkout/Cargo.toml" | head -n 1)
produced="$checkout/server.cdx.json"
file="$out/playdqmj1-server-linux-${triple%%-*}.cdx.json"
trap 'rm -f "$produced"' EXIT

sqlite_version() {
  local manifest
  manifest=$(cd "$checkout" && cargo metadata --locked --format-version 1 \
    | jq -er '.packages[] | select(.name == "libsqlite3-sys") | .manifest_path')
  sed -n 's/^#define SQLITE_VERSION *"\([0-9.]*\)"$/\1/p' "$(dirname "$manifest")/sqlite3/sqlite3.h"
}

sqlite=$(sqlite_version)
[ -n "$sqlite" ] || { echo "ERROR: the bundled SQLite version is unreadable" >&2; exit 1; }
SOURCE_DATE_EPOCH=$(git -C "$checkout" log -1 --format=%ct)
export SOURCE_DATE_EPOCH
(cd "$checkout" && cargo cyclonedx --quiet --format json --target "$triple" \
  --spec-version 1.5 --override-filename "$(basename "$produced" .json)")

mkdir -p "$out"
jq --arg root "path+file://$checkout#" --arg version "$version" --arg revision "$revision" --arg sqlite "$sqlite" '
  walk(if type == "string" then split($root + $version) | join("playdqmj1-server@" + $version) | split($root) | join("") else . end)
  | .metadata.component.purl = "pkg:github/fantasmaglad/playdqmj1-server@" + $revision
  | del(.metadata.component.components)
  | .components += [{
      type: "library",
      "bom-ref": ("sqlite@" + $sqlite),
      name: "sqlite",
      version: $sqlite,
      scope: "required",
      licenses: [{license: {id: "blessing"}}],
      cpe: ("cpe:2.3:a:sqlite:sqlite:" + $sqlite + ":*:*:*:*:*:*:*")
    }]
  | (.dependencies[] | select(.ref | contains("#libsqlite3-sys@")) | .dependsOn) |= ((. // []) + ["sqlite@" + $sqlite])
  | .dependencies += [{ref: ("sqlite@" + $sqlite)}]
' "$produced" > "$file"
if grep -nF -e "$checkout" -e "$HOME" -e file:// "$file"; then
  echo "ERROR: $file names a local path" >&2
  exit 1
fi
echo "$file"
