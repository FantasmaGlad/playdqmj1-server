#!/usr/bin/env bash
set -euo pipefail

if [ "$#" -ne 1 ]; then
  echo "usage: install-cyclonedx.sh <directory>" >&2
  exit 2
fi

case "$(uname -m)" in
  x86_64) digest=2e4ef64a53c0a38d4b7d805c593b5f47ecd29821e98d81e484d03abaa0edb95f ;;
  aarch64) digest=6931b234914fa9be8686f46bd1ce71358b4be6d4cd3ce6b7082bec2313e59a8e ;;
  *) echo "ERROR: no pinned cargo-cyclonedx for $(uname -m)" >&2 && exit 1 ;;
esac

package="cargo-cyclonedx-$(uname -m)-unknown-linux-gnu"
releases=https://github.com/CycloneDX/cyclonedx-rust-cargo/releases/download
download=$(mktemp)
trap 'rm -f "$download"' EXIT
curl --fail --silent --show-error --location --proto '=https' --retry 3 \
  "$releases/cargo-cyclonedx-0.5.10/$package.tar.xz" -o "$download"
printf '%s  %s\n' "$digest" "$download" | sha256sum --check --quiet -
mkdir -p "$1"
tar --extract --xz --file "$download" --directory "$1" --strip-components=1 "$package/cargo-cyclonedx"
