#!/usr/bin/env bash
set -euo pipefail

if [ "$#" -ne 3 ]; then
  echo "usage: compare-release.sh <published directory> <rebuilt directory> <architecture>" >&2
  exit 2
fi

published=$1
rebuilt=$2
archive="playdqmj1-server-linux-$3.tar.gz"
materials="playdqmj1-server-linux-$3.cdx.json"

fail() {
  echo "ERROR: $1" >&2
  exit 1
}

compilers() {
  jq -er '.compilers | [.rustc, .cc, .ld] | if all(type == "string") then join(", ") else error("a compiler is absent") end' "$1/version.json"
}

description() {
  jq -S 'del(.compilers)' "$1/version.json"
}

cmp "$published/$materials" "$rebuilt/$materials" || fail "the rebuilt $materials differs from the published one"
if cmp --silent "$published/$archive" "$rebuilt/$archive"; then
  echo "$archive and $materials are rebuilt byte for byte."
  exit 0
fi

if cmp --silent <(gzip --decompress --stdout "$published/$archive") <(gzip --decompress --stdout "$rebuilt/$archive"); then
  echo "::warning title=Compressed otherwise::$archive holds the same files, their compression differs: $(gzip --version | head -n 1) is not the one of the release."
  exit 0
fi

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir "$work/published" "$work/rebuilt"
tar --extract --file "$published/$archive" --directory "$work/published"
tar --extract --file "$rebuilt/$archive" --directory "$work/rebuilt"
former=$(compilers "$work/published") || fail "the published $archive does not name its compilers"
current=$(compilers "$work/rebuilt") || fail "the rebuilt $archive does not name its compilers"
[ "$former" != "$current" ] || fail "the rebuilt $archive differs from the published one, with the same compilers: $former"
diff -r --exclude=playdqmj1-server --exclude=version.json "$work/published" "$work/rebuilt" \
  || fail "files that no compiler produces differ from the published $archive"
diff <(description "$work/published") <(description "$work/rebuilt") || fail "version.json differs from the published one"
echo "::warning title=Not compared::The binary of $archive is not compared: it was built with $former, this machine has $current. Every other file is identical."
