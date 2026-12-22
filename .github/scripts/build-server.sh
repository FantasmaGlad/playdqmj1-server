#!/usr/bin/env bash
set -euo pipefail

if [ "$#" -ne 3 ]; then
  echo "usage: build-server.sh <checkout> <target directory> <target triple>" >&2
  exit 2
fi

checkout=$(realpath "$1")
target_directory=$(realpath -m "$2")
triple=$3
cargo_home=$(realpath "${CARGO_HOME:-$HOME/.cargo}")
sysroot=$(cd "$checkout" && rustc --print sysroot)

prefixes=(
  "$checkout=/build"
  "$target_directory=/target"
  "$cargo_home=/cargo"
  "$sysroot=/rust"
)

rust_flags=()
c_flags=()
for prefix in "${prefixes[@]}"; do
  case "$prefix" in
    *[[:space:]]*)
      echo "ERROR: ${prefix%=*} contains white space, which CFLAGS cannot carry: build from another directory" >&2
      exit 1
      ;;
  esac
  rust_flags+=("--remap-path-prefix=$prefix")
  c_flags+=("-ffile-prefix-map=$prefix")
done

unset RUSTFLAGS RUSTC_WRAPPER RUSTC_WORKSPACE_WRAPPER CARGO_BUILD_RUSTFLAGS
CARGO_ENCODED_RUSTFLAGS=$(IFS=$'\x1f' && echo "${rust_flags[*]}")
CFLAGS="${c_flags[*]}"
SOURCE_DATE_EPOCH=$(git -C "$checkout" log -1 --format=%ct)
export CARGO_ENCODED_RUSTFLAGS CFLAGS SOURCE_DATE_EPOCH CARGO_INCREMENTAL=0

(cd "$checkout" && cargo build --release --locked --bin playdqmj1-server \
  --target "$triple" --target-dir "$target_directory")
