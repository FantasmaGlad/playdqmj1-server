#!/usr/bin/env bash
set -euo pipefail

if [ "$#" -lt 4 ]; then
  echo "usage: verify-files.sh <directory> <tag> <commit> <file> [<file>...]" >&2
  exit 2
fi

directory=$1
tag=$2
commit=$3
shift 3
subjects=("$@")
export LC_ALL=C
identity="https://github.com/$GITHUB_REPOSITORY/.github/workflows/release.yml@refs/tags/$tag"

fail() {
  echo "ERROR: $1" >&2
  exit 1
}

check_list() {
  local expected found
  expected=$(printf '%s\n' "${subjects[@]}" "${subjects[@]/%/.sigstore.json}" | sort)
  found=$(find "$directory" -mindepth 1 -printf '%P\n' | sort)
  diff <(echo "$expected") <(echo "$found") >&2 || fail "the files to publish are not the expected ones"
  [ -z "$(find "$directory" -mindepth 1 \( ! -type f -o -empty \))" ] || fail "an entry is empty or not a regular file"
}

check_attestation() {
  gh attestation verify "$directory/$1" --bundle "$directory/$1.sigstore.json" --repo "$GITHUB_REPOSITORY" \
    --cert-identity "$identity" --source-ref "refs/tags/$tag" --source-digest "$commit" \
    --deny-self-hosted-runners > /dev/null || fail "$1 is not attested by $identity"
  echo "$1: attested by $identity"
}

check_list
for subject in "${subjects[@]}"; do
  check_attestation "$subject"
done
