#!/usr/bin/env bash
set -euo pipefail
tmp=$(mktemp -d)
trap 'rm -rf "${tmp:?}"' EXIT

install_tool() {
  local tool=$1 url=$2 digest=$3
  curl --fail --silent --show-error --location --proto '=https' --retry 3 "$url" -o "$tmp/$tool.tgz"
  printf '%s  %s\n' "$digest" "$tmp/$tool.tgz" | sha256sum --check -
  tar -xzf "$tmp/$tool.tgz" -C "$tmp" "$tool"
}

install_tool actionlint \
  https://github.com/rhysd/actionlint/releases/download/v1.7.12/actionlint_1.7.12_linux_amd64.tar.gz \
  8aca8db96f1b94770f1b0d72b6dddcb1ebb8123cb3712530b08cc387b349a3d8
install_tool zizmor \
  https://github.com/zizmorcore/zizmor/releases/download/v1.33.1/zizmor-x86_64-unknown-linux-gnu.tar.gz \
  3e6a301c7a820a2501915f5a9de8c0486da82bdec7965f068477538a98743d43
shellcheck --version
git ls-files -z '*.sh' | xargs -0 shellcheck --external-sources
"$tmp/actionlint"
"$tmp/zizmor" --persona auditor --offline .github
