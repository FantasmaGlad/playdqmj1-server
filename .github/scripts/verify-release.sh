#!/usr/bin/env bash
set -euo pipefail

if [ "$#" -ne 3 ]; then
  echo "usage: verify-release.sh <directory> <tag> <commit>" >&2
  exit 2
fi

export LC_ALL=C
"$(dirname "$(realpath "$0")")/verify-files.sh" "$@" playdqmj1-server-linux-{aarch64,x86_64}.{cdx.json,tar.gz}
sums=$(cd "$1" && sha256sum -- *)
tee "$1/SHA256SUMS" <<< "$sums"
