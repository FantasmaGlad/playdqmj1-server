#!/usr/bin/env bash
set -euo pipefail

if [ "$#" -ne 3 ]; then
  echo "usage: crate-licenses.sh <checkout> <target triple> <output directory>" >&2
  exit 2
fi

checkout=$(realpath "$1")
triple=$2
out=$(realpath -m "$3")

fail() {
  echo "ERROR: $1" >&2
  exit 1
}

linked_crates() {
  (cd "$checkout" && cargo tree --locked --target "$triple" --edges normal,no-proc-macro \
    --prefix none --format '{p}') | awk 'NF {print $1 "\t" substr($2, 2)}' | LC_ALL=C sort -u
}

described_crates() {
  (cd "$checkout" && cargo metadata --locked --format-version 1 --filter-platform "$triple") \
    | jq -r '.packages[] | [.name, .version, .license // "none", .source // "path", .manifest_path] | @tsv' \
    | LC_ALL=C sort
}

license_files() {
  find "$1" -maxdepth 1 -type f -regextype posix-extended \
    -iregex '.*/(licen[sc]e|copying|copyright|notice|unlicense)[^/]*'
}

license_directory() {
  local source=$1 directory=$2
  if [[ "$source" != registry+* ]]; then
    while [ -z "$(license_files "$directory")" ] && [ ! -e "$directory/Cargo.lock" ] && [ "$directory" != / ]; do
      directory=$(dirname "$directory")
    done
  fi
  echo "$directory"
}

copy_crate() {
  local name=$1 version=$2 license=$3 source=$4 manifest=$5 directory file found=0
  directory=$(license_directory "$source" "$(dirname "$manifest")")
  mkdir -p "$out/$name-$version"
  while IFS= read -r file; do
    install -m 0644 "$file" "$out/$name-$version/"
    found=1
  done < <(license_files "$directory")
  if [ "$found" -eq 0 ]; then
    [[ " ${license//\// OR } " == *" Apache-2.0 "* ]] \
      || fail "$name $version ships no license text and is not offered under Apache-2.0"
    install -m 0644 "$notices/licenses/Apache-2.0.txt" "$out/$name-$version/LICENSE-APACHE"
  fi
  printf '%s\t%s\t%s\n' "$name" "$version" "$license" >> "$out/crates.tsv"
}

copy_sqlite() {
  local manifest=$1 header
  header="$(dirname "$manifest")/sqlite3/sqlite3.h"
  mkdir -p "$out/sqlite"
  sed '/^\*\*\*\*\*/,$d; 1d; s/^\*\* \{0,1\}//' "$header" > "$out/sqlite/COPYRIGHT"
  grep -qF 'The author disclaims copyright' "$out/sqlite/COPYRIGHT" || fail "$header carries no copyright notice"
}

notices=$(cd "$checkout" && rustc --print sysroot)/share/doc/rust
rm -rf "$out"
mkdir -p "$out/rust-standard-library"
install -m 0644 "$notices/COPYRIGHT-library.html" "$out/rust-standard-library/"

linked=$(linked_crates)
described=$(described_crates)
while IFS=$'\t' read -r name version; do
  row=$(awk -F '\t' -v name="$name" -v version="$version" '$1 == name && $2 == version' <<< "$described")
  [ "$(grep -c . <<< "$row")" -eq 1 ] || fail "cargo metadata does not describe $name $version exactly once"
  IFS=$'\t' read -r _ _ license source manifest <<< "$row"
  copy_crate "$name" "$version" "$license" "$source" "$manifest"
  if [ "$name" = libsqlite3-sys ]; then
    copy_sqlite "$manifest"
  fi
done <<< "$linked"
[ -s "$out/sqlite/COPYRIGHT" ] || fail "libsqlite3-sys is not linked, the SQLite notice is missing"
echo "licenses of $(grep -c . <<< "$linked") crates, SQLite and the Rust standard library"
