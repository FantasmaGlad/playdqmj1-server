#!/usr/bin/env bash
set -euo pipefail

if [ "$#" -ne 4 ]; then
  echo "usage: build-release.sh <checkout> <target directory> <target triple> <output directory>" >&2
  exit 2
fi

scripts=$(dirname "$(realpath "$0")")
checkout=$(realpath "$1")
target_directory=$(realpath -m "$2")
triple=$3
out=$4
binary="$target_directory/$triple/release/playdqmj1-server"
version=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$checkout/Cargo.toml" | head -n 1)

changes=$(git -C "$checkout" status --porcelain --untracked-files=all)
if [ -n "$changes" ]; then
  echo "ERROR: $checkout differs from its commit, a release is built from a commit only:" >&2
  echo "$changes" >&2
  exit 1
fi

"$scripts/build-server.sh" "$checkout" "$target_directory" "$triple"
"$scripts/check-binary.sh" "$binary" "$version" "$(git -C "$checkout" rev-parse HEAD)" "$checkout" "$target_directory"
"$scripts/package-server.sh" "$checkout" "$binary" "$triple" "$out"
"$scripts/server-sbom.sh" "$checkout" "$triple" "$out"
