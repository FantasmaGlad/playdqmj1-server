#!/usr/bin/env bash
set -euo pipefail

if [ "$#" -ne 4 ]; then
  echo "usage: package-server.sh <checkout> <binary> <target triple> <output directory>" >&2
  exit 2
fi

scripts=$(dirname "$(realpath "$0")")
checkout=$(realpath "$1")
binary=$(realpath "$2")
triple=$3
out=$(realpath -m "$4")
revision=$(git -C "$checkout" rev-parse HEAD)
version=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$checkout/Cargo.toml" | head -n 1)
name="playdqmj1-server-linux-${triple%%-*}"

stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT

mkdir -p "$out"
install -m 0755 "$binary" "$stage/playdqmj1-server"
install -m 0644 "$checkout/LICENSE" "$stage/LICENSE"
git -C "$checkout" archive --format=tar HEAD deploy | tar -x -C "$stage"
"$scripts/crate-licenses.sh" "$checkout" "$triple" "$stage/licenses"
rustc=$(cd "$checkout" && rustc --version)
cc=$(cc --version | sed -n 1p)
ld=$(ld --version | sed -n 1p)
jq -n --arg name playdqmj1-server --arg version "$version" --arg revision "$revision" --arg target "$triple" \
  --arg rustc "$rustc" --arg cc "$cc" --arg ld "$ld" \
  '{name: $name, version: $version, revision: $revision, target: $target, compilers: {rustc: $rustc, cc: $cc, ld: $ld}}' \
  > "$stage/version.json"
chmod -R u=rwX,go=rX "$stage"

(cd "$stage" && find . -mindepth 1 -printf '%P\0' | LC_ALL=C sort -z \
  | tar --create --no-recursion --null --files-from=- --format=ustar --owner=0 --group=0 --numeric-owner \
    --mtime="@$(git -C "$checkout" log -1 --format=%ct)") | gzip -9 -n > "$out/$name.tar.gz"
echo "$out/$name.tar.gz"
