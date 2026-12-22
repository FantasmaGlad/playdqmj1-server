#!/usr/bin/env bash
set -euo pipefail

if [ "$#" -ne 2 ] && [ "$#" -ne 4 ]; then
  echo "usage: release-tag.sh <tag> <commit> [<key file on main> <primary fingerprint>]" >&2
  exit 2
fi

tag=$1
expected=$2
key_file=${3:-.github/release/playdqmj1-release-key.asc}
fingerprint=${4:-7AF3AFFCF7102D5D244F1D6F73F4573A6E278260}
main=refs/remotes/origin/main

fail() {
  echo "ERROR: $tag: $1" >&2
  exit 1
}

check_annotation() {
  local target
  [[ "$tag" =~ ^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$ ]] || fail "not of the form v1.2.3"
  [ "$(git cat-file -t "refs/tags/$tag" 2> /dev/null)" = tag ] || fail "not an annotated tag"
  [ "$(git for-each-ref --format='%(tag)' "refs/tags/$tag")" = "$tag" ] || fail "the tag object carries another name"
  target=$(git cat-file -t "refs/tags/$tag^{}")
  [ "$target" = commit ] || fail "the tag points to a $target, not to a commit"
}

import_key() {
  GNUPGHOME=$(mktemp -d)
  export GNUPGHOME
  trap 'gpgconf --kill all; rm -rf "$GNUPGHOME"' EXIT
  git show "$main:$key_file" 2> /dev/null | gpg --batch --quiet --import 2> /dev/null \
    || fail "$key_file on origin/main holds no usable public key"
}

field() {
  awk -v word="$1" -v position="$2" '$1 == "[GNUPG:]" && $2 == word {print $position}'
}

check_signature() {
  local status verified=yes good key primary
  status=$(git verify-tag --raw "refs/tags/$tag" 2>&1) || verified=no
  if grep -qE '^\[GNUPG:\] REVKEYSIG ' <<< "$status"; then
    fail "signed by a revoked key"
  fi
  if grep -qE '^\[GNUPG:\] (EXPKEYSIG|EXPSIG) ' <<< "$status"; then
    fail "signed by an expired key or with an expired signature"
  fi
  [ "$verified" = yes ] || fail "no valid signature by a key of $key_file"
  good=$(field GOODSIG 3 <<< "$status")
  key=$(field VALIDSIG 3 <<< "$status")
  primary=$(field VALIDSIG 12 <<< "$status")
  [[ -n "$good" && "$good" = "${key: -16}" ]] || fail "not exactly one good signature"
  [ "$primary" = "$fingerprint" ] || fail "signed by $primary, not by the release key $fingerprint"
}

declared_version() {
  if git cat-file -e "$1:package.json" 2> /dev/null; then
    git show "$1:package.json" | jq -r .version
  else
    git show "$1:Cargo.toml" | sed -n 's/^version = "\(.*\)"$/\1/p' | head -n 1
  fi
}

check_commit() {
  local commit version
  commit=$(git rev-parse "refs/tags/$tag^{commit}")
  [ "$commit" = "$expected" ] || fail "points to commit $commit, not to $expected"
  git merge-base --is-ancestor "$commit" "$main" || fail "commit $commit is not on origin/main"
  version=$(declared_version "$commit")
  [ "$tag" = "v$version" ] || fail "this commit declares version ${version:-nothing}"
}

check_annotation
import_key
check_signature
check_commit
echo "$tag: annotated, signed by $fingerprint, on origin/main, version of this commit"
