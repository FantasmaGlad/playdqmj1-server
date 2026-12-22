#!/usr/bin/env bash
set -euo pipefail

GLIBC_CEILING=2.36

if [ "$#" -lt 3 ]; then
  echo "usage: check-binary.sh <binary> <version> <revision> [<path that must not appear>...]" >&2
  exit 2
fi

binary=$(realpath "$1")
version=$2
revision=$3
shift 3
export LC_ALL=C

fail() {
  echo "ERROR: $binary: $1" >&2
  exit 1
}

check_hardening() {
  local header segments dynamic stack
  header=$(readelf -hW "$binary")
  segments=$(readelf -lW "$binary")
  dynamic=$(readelf -dW "$binary")
  grep -qE 'Type:[[:space:]]+DYN' <<< "$header" || fail "not a position independent executable"
  grep -qE 'FLAGS_1\).*\bPIE\b' <<< "$dynamic" || fail "the PIE flag is absent"
  grep -qF GNU_RELRO <<< "$segments" || fail "no RELRO segment"
  grep -qE 'BIND_NOW|FLAGS_1\).*\bNOW\b' <<< "$dynamic" || fail "symbols are not bound at load time, RELRO is partial"
  stack=$(awk '$1 == "GNU_STACK" {print $(NF - 1)}' <<< "$segments")
  [ "$stack" = RW ] || fail "the stack is executable or unspecified (GNU_STACK ${stack:-absent})"
  if grep -qE '\((RPATH|RUNPATH)\)' <<< "$dynamic"; then
    fail "it carries a library search path"
  fi
}

check_glibc() {
  local highest
  highest=$(objdump -T "$binary" | grep -oE 'GLIBC_[0-9.]+' | sort -uV | tail -n 1)
  highest=${highest#GLIBC_}
  [ -n "$highest" ] || fail "no glibc symbol version found"
  [ "$(printf '%s\n%s\n' "$highest" "$GLIBC_CEILING" | sort -V | tail -n 1)" = "$GLIBC_CEILING" ] \
    || fail "it needs glibc $highest, the ceiling is $GLIBC_CEILING"
  echo "highest glibc symbol version: $highest"
}

check_paths() {
  local path
  for path in "$HOME" /home/ /root/ "$@"; do
    if grep -qaF -- "$path" "$binary"; then
      fail "it names the build path $path"
    fi
  done
}

check_version() {
  local shown short
  shown=$("$binary" --version) || fail "--version failed"
  short=${shown#"playdqmj1-server $version+"}
  [ "$short" != "$shown" ] || fail "--version prints \"$shown\", expected version $version"
  [[ "${#short}" -ge 7 && "$revision" = "$short"* ]] || fail "--version prints revision $short, expected $revision"
  echo "$shown"
}

check_hardening
check_glibc
check_paths "$@"
check_version
