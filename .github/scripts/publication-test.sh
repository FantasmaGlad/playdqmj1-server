#!/usr/bin/env bash
set -euo pipefail

scripts=$(dirname "$(realpath "$0")")
# shellcheck source=.github/scripts/release-bench.sh
source "$scripts/release-bench.sh" playdqmj1-server

create_cargo() {
  mkdir -p "$work/sqlite/sqlite3"
  printf '#define SQLITE_VERSION        "3.50.0"\n' > "$work/sqlite/sqlite3/sqlite3.h"
  cat > "$work/bin/cargo" <<'STUB'
#!/usr/bin/env bash
set -euo pipefail
case "$1" in
  metadata) jq -n --arg path "$WORK/sqlite/Cargo.toml" '{packages: [{name: "libsqlite3-sys", manifest_path: $path}]}' ;;
  cyclonedx)
    package="path+file://$PWD#"
    [ "${PWD##*/}" = playdqmj1-server ] || package+=playdqmj1-server@
    jq -n --arg package "${package}1.0.0" '{
      metadata: {component: {"bom-ref": $package, version: "1.0.0", components: [{"bom-ref": ($package + " bin-target-0")}]}},
      components: [], dependencies: [{ref: $package, dependsOn: ["registry#libsqlite3-sys@0.1.0"]}, {ref: "registry#libsqlite3-sys@0.1.0"}]
    }' > server.cdx.json
    ;;
esac
STUB
  chmod +x "$work/bin/cargo"
}

materials_of() {
  local checkout="$work/checkouts/$1"
  mkdir -p "$checkout"
  printf '[package]\nname = "playdqmj1-server"\nversion = "1.0.0"\n' > "$checkout/Cargo.toml"
  git init --quiet "$checkout"
  git -C "$checkout" add --all
  GIT_AUTHOR_DATE='@0 +0000' GIT_COMMITTER_DATE='@0 +0000' git -C "$checkout" -c user.name=Test -c user.email=test@example.invalid commit --quiet -m first
  "$scripts/server-sbom.sh" "$checkout" x86_64-unknown-linux-gnu "$work/materials/$1" > /dev/null
}

check_materials() {
  local file=playdqmj1-server-linux-x86_64.cdx.json
  create_cargo
  materials_of a
  materials_of playdqmj1-server
  check "the bill of materials names the server" "accepted playdqmj1-server@1.0.0" \
    jq -er '.metadata.component."bom-ref"' "$work/materials/a/$file"
  check "the folder of the sources does not change the bill of materials" accepted \
    diff "$work/materials/a/$file" "$work/materials/playdqmj1-server/$file"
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
  local run=("$scripts/verify-release.sh" "$work/dist" v1.0.0 "$commit")
  create_files
  check "the expected attested files" accepted "${run[@]}"
  check "SHA256SUMS covers the eight files" "accepted 8" grep -c . "$work/dist/SHA256SUMS"
  check "SHA256SUMS already present" "not the expected ones" "${run[@]}"
  create_files
  rm "$work/dist/playdqmj1-server-linux-aarch64.cdx.json"
  check "an absent file" "not the expected ones" "${run[@]}"
  create_files
  echo altered >> "$work/dist/playdqmj1-server-linux-x86_64.tar.gz"
  check "a file altered after its attestation" "is not attested by $identity" "${run[@]}"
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

check_verification
check_materials
check_rebuild
check_tool
check_binaries
[ "$failures" -eq 0 ]
