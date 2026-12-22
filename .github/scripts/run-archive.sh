#!/usr/bin/env bash
set -euo pipefail

if [ "$#" -ne 3 ]; then
  echo "usage: run-archive.sh <archive> <version> <commit>" >&2
  exit 2
fi

scripts=$(dirname "$(realpath "$0")")
archive=$1
version=$2
commit=$3
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

tar --extract --gzip --file "$archive" --directory "$work"
target="$(uname -m)-unknown-linux-gnu"
jq -e --arg version "$version" --arg revision "$commit" --arg target "$target" \
  'del(.compilers) == {name: "playdqmj1-server", version: $version, revision: $revision, target: $target}
    and (.compilers | keys == ["cc", "ld", "rustc"] and all(type == "string" and length > 0))' \
  "$work/version.json" > /dev/null \
  || { echo "ERROR: version.json does not describe $version at $commit for $target" >&2; exit 1; }
for file in LICENSE licenses/crates.tsv licenses/sqlite/COPYRIGHT deploy/playdqmj1-install; do
  [ -s "$work/$file" ] || { echo "ERROR: $archive lacks $file" >&2; exit 1; }
done
"$scripts/check-binary.sh" "$work/playdqmj1-server" "$version" "$commit"
