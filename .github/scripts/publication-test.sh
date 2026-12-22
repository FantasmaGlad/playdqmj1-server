#!/usr/bin/env bash
set -euo pipefail

scripts=$(dirname "$(realpath "$0")")
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
export WORK="$work" GITHUB_REPOSITORY=owner/playdqmj1-server PATH="$work/bin:$PATH"
identity=https://github.com/owner/playdqmj1-server/.github/workflows/release.yml@refs/tags/v1.0.0
commit=0123456789abcdef0123456789abcdef01234567
failures=0

check() {
  local name=$1 expected=$2 outcome
  shift 2
  if outcome=$("$@" 2>&1); then
    outcome="accepted $outcome"
  fi
  if [[ "$outcome" == *"$expected"* ]]; then
    echo "OK $name"
  else
    echo "ERROR $name: $outcome, expected $expected"
    failures=$((failures + 1))
  fi
}

create_gh() {
  mkdir "$work/bin"
  cat > "$work/bin/gh" <<'STUB'
#!/usr/bin/env bash
set -euo pipefail
echo "$*" >> "$WORK/calls"
case "$1 $2" in
  "attestation verify")
    [ "$6" = --repo ] && [ "$8" = --cert-identity ] && [ "${10}" = --source-ref ] && [ "${12}" = --source-digest ]
    [ "${14}" = --deny-self-hosted-runners ]
    [ "$(cat "$5")" = "$7 $9 ${11} ${13} $(sha256sum "$3" | cut -d ' ' -f 1)" ]
    ;;
  "release create") ;;
  "api --paginate") cat "$WORK/releases" ;;
  "api --method")
    case "$3 $4" in
      DELETE*) ;;
      POST*) echo "## Generated list" ;;
      GET*) cat "$WORK/runs" ;;
    esac
    ;;
esac
STUB
  chmod +x "$work/bin/gh"
}

attest() {
  echo "owner/playdqmj1-server ${2:-$identity} refs/tags/v1.0.0 $commit $(sha256sum "$1" | cut -d ' ' -f 1)" > "$1.sigstore.json"
}

create_files() {
  local arch file
  rm -rf "$work/dist"
  mkdir "$work/dist"
  for arch in x86_64 aarch64; do
    for file in "playdqmj1-server-linux-$arch.tar.gz" "playdqmj1-server-linux-$arch.cdx.json"; do
      echo "$file" > "$work/dist/$file"
      attest "$work/dist/$file"
    done
  done
}

check_verification() {
  local archive="$work/dist/playdqmj1-server-linux-x86_64.tar.gz"
  local run=("$scripts/verify-release.sh" "$work/dist" v1.0.0 "$commit")
  create_files
  check "the expected attested files" accepted "${run[@]}"
  check "SHA256SUMS covers the eight files" "accepted 8" grep -c . "$work/dist/SHA256SUMS"
  check "SHA256SUMS already present" "not the expected ones" "${run[@]}"
  create_files
  rm "$work/dist/playdqmj1-server-linux-aarch64.cdx.json"
  check "an absent file" "not the expected ones" "${run[@]}"
  create_files
  touch "$work/dist/extra"
  check "an extra file" "not the expected ones" "${run[@]}"
  create_files
  : > "$archive"
  check "an empty file" "empty or not a regular file" "${run[@]}"
  create_files
  mv "$archive" "$work/moved"
  ln -s "$work/moved" "$archive"
  check "a link" "empty or not a regular file" "${run[@]}"
  create_files
  echo altered >> "$archive"
  check "a file altered after its attestation" "is not attested by $identity" "${run[@]}"
  create_files
  attest "$archive" "${identity/release.yml/ci.yml}"
  check "an attestation of another workflow" "is not attested by $identity" "${run[@]}"
  attest "$archive" "${identity/v1.0.0/v0.9.0}"
  check "an attestation of another tag" "is not attested by $identity" "${run[@]}"
}

check_notes() {
  local notes="$scripts/../release/notes.md" fingerprint
  fingerprint=$(gpg --batch --quiet --show-keys --with-colons "$scripts/../release/playdqmj1-release-key.asc" | awk -F: '$1 == "fpr" {print $10; exit}')
  check "the notes give the fingerprint of the release key" accepted grep -qxF "\`$fingerprint\`" <(tr -d ' ' < "$notes")
  check "the notes accept a signature of this key only" accepted grep -qF 'gpgv --keyring ./release.gpg SHA256SUMS.asc SHA256SUMS &&' "$notes"
}

check_draft() {
  local run verified
  create_files
  "$scripts/verify-release.sh" "$work/dist" v1.0.0 "$commit" > /dev/null
  verified=$(sha256sum < "$work/dist/SHA256SUMS" | cut -d ' ' -f 1)
  run=("$scripts/draft-release.sh" "$work/dist" v1.0.0 "$scripts/../release/notes.md" "$verified")
  : > "$work/calls"
  : > "$work/releases"
  check "a first draft" "draft created" "${run[@]}"
  check "the release is only a draft" accepted grep -E '^release create v1\.0\.0 .*--draft --verify-tag ' "$work/calls"
  check "nothing publishes the release" accepted test -z "$(grep -E 'release edit|--draft=false|PATCH' "$work/calls" || true)"
  echo "41 true" > "$work/releases"
  check "a former draft is replaced" "removed the former draft 41" "${run[@]}"
  echo "42 false" > "$work/releases"
  : > "$work/calls"
  check "a published release" "already published" "${run[@]}"
  check "a published release is left alone" accepted test -z "$(grep -E 'DELETE|release create' "$work/calls" || true)"
  echo extra > "$work/dist/extra"
  check "a file added after verification" "the files to publish are not the verified ones" "${run[@]}"
  rm "$work/dist/extra"
  echo altered >> "$work/dist/playdqmj1-server-linux-x86_64.tar.gz"
  check "a file altered after verification" "the files changed after verification" "${run[@]}"
  verified=$(cd "$work/dist" && find . -type f ! -name SHA256SUMS -printf '%P\n' | sort | xargs sha256sum --)
  echo "$verified" > "$work/dist/SHA256SUMS"
  check "a file altered with its checksum" "is not the one that the verification wrote" "${run[@]}"
}

runs() {
  jq -n --arg commit "${5:-$commit}" --argjson app "$2" --arg status "$3" --arg conclusion "$4" --argjson count "$1" \
    '{check_runs: [range($count) | {head_sha: $commit, app: {id: $app}, status: $status, conclusion: $conclusion, html_url: "url"}]}' \
    > "$work/runs"
}

check_ci() {
  local run=("$scripts/require-ci.sh" "$commit")
  runs 2 15368 completed success
  check "a commit whose checks succeeded" "accepted \"ci result\" succeeded" "${run[@]}"
  runs 0 15368 completed success
  check "a commit without check" "did not succeed" "${run[@]}"
  runs 1 15368 completed failure
  check "a failed check" "did not succeed" "${run[@]}"
  runs 1 15368 in_progress ""
  check "a check that is not finished" "did not succeed" "${run[@]}"
  runs 1 15368 completed success fedcba9876543210fedcba9876543210fedcba98
  check "a check of another commit" "did not succeed" "${run[@]}"
  runs 1 99 completed success
  check "a check written by another application" "did not succeed" "${run[@]}"
}

check_tool() {
  # shellcheck disable=SC2016
  printf '#!/usr/bin/env bash\necho altered > "${*: -1}"\n' > "$work/bin/curl"
  chmod +x "$work/bin/curl"
  check "an altered cargo-cyclonedx" "FAILED" "$scripts/install-cyclonedx.sh" "$work/tools"
  check "an altered cargo-cyclonedx is not installed" accepted test ! -e "$work/tools"
  rm "$work/bin/curl"
}

compile() {
  gcc "$work/server.c" -o "$work/server" "$@"
}

check_binaries() {
  local run=("$scripts/check-binary.sh" "$work/server" 1.0.0 "$commit" /nonexistent/checkout)
  local hardened=(-fPIE -pie "-Wl,-z,relro,-z,now" "-Wl,-z,noexecstack")
  # shellcheck disable=SC2016
  printf '#include <stdio.h>\nconst char *path = PATH;\nint main(void) { puts("playdqmj1-server 1.0.0+" REVISION); return path[0] == 0; }\n' > "$work/server.c"
  local names=(-DPATH='"/build"' -DREVISION='"0123456"')
  compile "${hardened[@]}" "${names[@]}"
  check "a hardened binary" accepted "${run[@]}"
  check "another version" "expected version 1.0.1" "$scripts/check-binary.sh" "$work/server" 1.0.1 "$commit"
  compile "${names[@]}" -no-pie -fno-pie -Wl,-z,relro,-z,now
  check "a fixed address" "not a position independent executable" "${run[@]}"
  compile "${names[@]}" -fPIE -pie -Wl,-z,relro,-z,lazy
  check "lazy binding" "RELRO is partial" "${run[@]}"
  compile "${names[@]}" -fPIE -pie -Wl,-z,norelro,-z,now
  check "no RELRO" "no RELRO segment" "${run[@]}"
  compile "${names[@]}" "${hardened[@]}" -Wl,-z,execstack
  check "an executable stack" "the stack is executable" "${run[@]}"
  compile "${names[@]}" "${hardened[@]}" -Wl,-rpath,/opt/lib
  check "a library search path" "carries a library search path" "${run[@]}"
  compile "${hardened[@]}" -DPATH='"/nonexistent/checkout/src/main.rs"' -DREVISION='"0123456"'
  check "a build path" "names the build path /nonexistent/checkout" "${run[@]}"
  compile "${hardened[@]}" -DPATH='"/build"' -DREVISION='"fedcba9"'
  check "another revision" "prints revision fedcba9" "${run[@]}"
  compile "${hardened[@]}" "${names[@]}"
  sed 's/^GLIBC_CEILING=.*/GLIBC_CEILING=2.1/' "$scripts/check-binary.sh" > "$work/check-binary.sh"
  chmod +x "$work/check-binary.sh"
  check "a glibc above the ceiling" "the ceiling is 2.1" "$work/check-binary.sh" "$work/server" 1.0.0 "$commit"
}

package() {
  local directory=$1 compiler=$2 binary=$3
  rm -rf "$directory" "$work/tree"
  mkdir -p "$directory" "$work/tree/deploy"
  echo "$binary" > "$work/tree/playdqmj1-server"
  echo "${4:-guide}" > "$work/tree/deploy/README.md"
  jq -n --arg cc "$compiler" --arg revision "${5:-0123456}" \
    '{version: "1.0.0", revision: $revision, compilers: {rustc: "rustc 1.0.0", cc: $cc, ld: "ld 2.0"}}' > "$work/tree/version.json"
  tar --create --gzip --mtime=@0 --file "$directory/playdqmj1-server-linux-x86_64.tar.gz" -C "$work/tree" .
  echo "${6:-materials}" > "$directory/playdqmj1-server-linux-x86_64.cdx.json"
}

check_rebuild() {
  local archive="$work/rebuilt/playdqmj1-server-linux-x86_64.tar.gz"
  local run=("$scripts/compare-release.sh" "$work/published" "$work/rebuilt" x86_64)
  package "$work/published" "cc 13.3.0" binary
  package "$work/rebuilt" "cc 13.3.0" binary
  check "the same files" "are rebuilt byte for byte" "${run[@]}"
  gzip --decompress --stdout "$archive" | gzip -1 -n > "$work/fast" && mv "$work/fast" "$archive"
  check "the same files compressed otherwise" "accepted ::warning title=Compressed otherwise::" "${run[@]}"
  echo "not compressed" > "$archive"
  check "a file that is not an archive" "not in gzip format" "${run[@]}"
  package "$work/rebuilt" "cc 13.3.0" other
  check "another binary from the same compilers" "differs from the published one, with the same compilers" "${run[@]}"
  package "$work/rebuilt" "cc 13.3.1" other
  check "another binary from another compiler" "accepted ::warning title=Not compared::The binary of" "${run[@]}"
  check "the two compilers are named" "with rustc 1.0.0, cc 13.3.0, ld 2.0, this machine has rustc 1.0.0, cc 13.3.1, ld 2.0" "${run[@]}"
  package "$work/rebuilt" "cc 13.3.1" other "another guide"
  check "another file from another compiler" "files that no compiler produces differ" "${run[@]}"
  package "$work/rebuilt" "cc 13.3.1" other guide 6543210
  check "another description from another compiler" "version.json differs" "${run[@]}"
  package "$work/rebuilt" "cc 13.3.1" other guide 0123456 "other materials"
  check "other materials from another compiler" "cdx.json differs from the published one" "${run[@]}"
  package "$work/published" "" binary
  jq -n '{version: "1.0.0"}' > "$work/tree/version.json"
  tar --create --gzip --file "$work/published/playdqmj1-server-linux-x86_64.tar.gz" -C "$work/tree" .
  package "$work/rebuilt" "cc 13.3.1" other
  check "a published archive that names no compiler" "does not name its compilers" "${run[@]}"
}

create_gh
check_verification
check_notes
check_draft
check_rebuild
check_ci
check_tool
check_binaries
[ "$failures" -eq 0 ]
