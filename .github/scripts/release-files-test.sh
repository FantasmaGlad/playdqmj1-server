#!/usr/bin/env bash
set -euo pipefail

scripts=$(dirname "$(realpath "$0")")
# shellcheck source=.github/scripts/release-bench.sh
source "$scripts/release-bench.sh" example
archive="$work/dist/example.tar.gz"
materials="$work/dist/example.cdx.json"

judge() {
  local verdict=$1 name=$2 expected=$3 outcome found=refused
  shift 3
  if outcome=$("$@" 2>&1); then
    found=accepted
  fi
  if [[ "$found" = "$verdict" && "$outcome" == *"$expected"* ]]; then
    echo "OK $name"
  else
    echo "ERROR $name: $found, $outcome, expected: $verdict, $expected"
    failures=$((failures + 1))
  fi
}

accepts() {
  judge accepted "$@"
}

refuses() {
  judge refused "$@"
}

create_files() {
  local file
  rm -rf "$work/dist"
  mkdir "$work/dist"
  for file in "$archive" "$materials"; do
    echo "${file##*/}" > "$file"
    attest "$file"
  done
}

check_verification() {
  local run=("$scripts/verify-files.sh" "$work/dist" v1.0.0 "$commit" example.tar.gz example.cdx.json)
  create_files
  accepts "the expected attested files" "example.cdx.json: attested by $identity" "${run[@]}"
  refuses "no file to verify" "usage: verify-files.sh" "${run[@]:0:4}"
  rm "$materials"
  refuses "an absent file" "not the expected ones" "${run[@]}"
  create_files
  rm "$archive.sigstore.json"
  refuses "an absent attestation" "not the expected ones" "${run[@]}"
  create_files
  touch "$work/dist/extra"
  refuses "an extra file" "not the expected ones" "${run[@]}"
  create_files
  : > "$archive"
  refuses "an empty file" "empty or not a regular file" "${run[@]}"
  create_files
  mv "$archive" "$work/moved"
  ln -s "$work/moved" "$archive"
  refuses "a link" "empty or not a regular file" "${run[@]}"
  create_files
  echo altered >> "$archive"
  refuses "a file altered after its attestation" "is not attested by $identity" "${run[@]}"
  create_files
  attest "$archive" "${identity/release.yml/ci.yml}"
  refuses "an attestation of another workflow" "is not attested by $identity" "${run[@]}"
  attest "$archive" "${identity/v1.0.0/v0.9.0}"
  refuses "an attestation of another tag" "is not attested by $identity" "${run[@]}"
}

check_notes() {
  local notes="$scripts/../release/notes.md" fingerprint
  fingerprint=$(gpg --batch --quiet --show-keys --with-colons "$scripts/../release/playdqmj1-release-key.asc" | awk -F: '$1 == "fpr" {print $10; exit}')
  accepts "the notes give the fingerprint of the release key" "" grep -qxF "\`$fingerprint\`" <(tr -d ' ' < "$notes")
  accepts "the notes accept a signature of this key only" "" grep -qF 'gpgv --keyring ./release.gpg SHA256SUMS.asc SHA256SUMS &&' "$notes"
}

seal() {
  (cd "$work/dist" && find . -type f ! -name SHA256SUMS -printf '%P\n' | sort | xargs sha256sum --) > "$work/sums"
  mv "$work/sums" "$work/dist/SHA256SUMS"
}

check_draft() {
  local run verified
  create_files
  seal
  verified=$(sha256sum < "$work/dist/SHA256SUMS" | cut -d ' ' -f 1)
  run=("$scripts/draft-release.sh" "$work/dist" v1.0.0 "$scripts/../release/notes.md" "$verified")
  : > "$work/calls"
  : > "$work/releases"
  accepts "a first draft" "draft created" "${run[@]}"
  accepts "the release is only a draft" "" grep -E '^release create v1\.0\.0 .*--draft --verify-tag ' "$work/calls"
  accepts "nothing publishes the release" "" test -z "$(grep -E 'release edit|--draft=false|PATCH' "$work/calls" || true)"
  echo "41 true" > "$work/releases"
  accepts "a former draft is replaced" "removed the former draft 41" "${run[@]}"
  echo "42 false" > "$work/releases"
  : > "$work/calls"
  refuses "a published release" "already published" "${run[@]}"
  accepts "a published release is left alone" "" test -z "$(grep -E 'DELETE|release create' "$work/calls" || true)"
  echo extra > "$work/dist/extra"
  refuses "a file added after verification" "the files to publish are not the verified ones" "${run[@]}"
  rm "$work/dist/extra"
  echo altered >> "$archive"
  refuses "a file altered after verification" "the files changed after verification" "${run[@]}"
  seal
  refuses "a file altered with its checksum" "is not the one that the verification wrote" "${run[@]}"
  echo "unreadable line" >> "$work/dist/SHA256SUMS"
  run[4]=$(sha256sum < "$work/dist/SHA256SUMS" | cut -d ' ' -f 1)
  refuses "a checksum list with an unreadable line" "the files changed after verification" "${run[@]}"
}

runs() {
  jq -n --arg commit "${5:-$commit}" --argjson app "$2" --arg status "$3" --arg conclusion "$4" --argjson count "$1" \
    '{check_runs: [range($count) | {head_sha: $commit, app: {id: $app}, status: $status, conclusion: $conclusion, html_url: "url"}]}' \
    > "$work/runs"
}

check_ci() {
  local run=("$scripts/require-ci.sh" "$commit")
  runs 2 15368 completed success
  accepts "a commit whose checks succeeded" "\"ci result\" succeeded" "${run[@]}"
  runs 0 15368 completed success
  refuses "a commit without check" "did not succeed" "${run[@]}"
  runs 1 15368 completed failure
  refuses "a failed check" "did not succeed" "${run[@]}"
  runs 1 15368 in_progress ""
  refuses "a check that is not finished" "did not succeed" "${run[@]}"
  runs 1 15368 completed success fedcba9876543210fedcba9876543210fedcba98
  refuses "a check of another commit" "did not succeed" "${run[@]}"
  runs 1 99 completed success
  refuses "a check written by another application" "did not succeed" "${run[@]}"
}

check_verification
check_notes
check_draft
check_ci
[ "$failures" -eq 0 ]
