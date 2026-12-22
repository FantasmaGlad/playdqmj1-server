#!/usr/bin/env bash
set -euo pipefail

if [ "$#" -ne 1 ]; then
  echo "usage: guide-commands.sh <section>" >&2
  exit 2
fi

guide=$(realpath "$(dirname "$0")/../../deploy/README.md")
commands=$(awk -v section="## $1" '
  /^## / {inside = ($0 == section)}
  /^```$/ {code = 0}
  inside && code {print}
  inside && /^```bash$/ {code = 1}
' "$guide")
[ -n "$commands" ] || { echo "ERROR: $guide has no command under \"$1\"" >&2; exit 1; }
echo "$commands"
