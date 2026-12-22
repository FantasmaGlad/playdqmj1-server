#!/usr/bin/env bash
set -euo pipefail

scripts=$(dirname "$(realpath "$0")")
published_key=$(realpath "$scripts/../release/playdqmj1-release-key.asc")
past=20200101T000000!
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
export GNUPGHOME="$work/gnupg" GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1
mkdir -m 0700 "$GNUPGHOME"
repo="$work/repo"
failures=0

new_key() {
  gpg --batch --quiet --pinentry-mode loopback --passphrase '' "${@:4}" \
    --quick-gen-key "$1 <$1@example.invalid>" ed25519 "$2" "$3" 2> /dev/null
  gpg --batch --quiet --no-auto-check-trustdb --with-colons --list-secret-keys "$1@example.invalid" \
    | awk -F: '/^fpr/ {print $10; exit}'
}

export_keys() {
  gpg --batch --armor --export "${@:2}" > "$repo/keys/$1.asc"
}

commit() {
  git -C "$repo" add --all
  git -C "$repo" commit --quiet --allow-empty -m "$1"
  git -C "$repo" rev-parse HEAD
}

declare_version() {
  printf '[package]\nname = "playdqmj1-server"\nversion = "%s"\n' "$1" > "$repo/Cargo.toml"
}

signed_tag() {
  git -C "$repo" "${@:4}" tag -s -u "$2" -m "$1" "$1" "$3" 2> /dev/null
}

check() {
  local name=$1 expected=$2 tag=$3 outcome commit
  shift 3
  commit=${run_commit:-$(git -C "$repo" rev-parse --quiet --verify "refs/tags/$tag^{commit}" 2> /dev/null || echo none)}
  if outcome=$(cd "$repo" && "$scripts/release-tag.sh" "$tag" "$commit" "$@" 2>&1 > /dev/null); then
    outcome=accepted
  fi
  if [[ "$outcome" == *"$expected"* ]]; then
    echo "OK $name"
  else
    echo "ERROR $name: ${outcome:-refused without a message}, expected $expected"
    failures=$((failures + 1))
  fi
}

release=$(new_key release sign never)
other=$(new_key other sign never)
revoked=$(new_key revoked sign never)
expired=$(new_key expired sign 1d --faked-system-time "$past")
split=$(new_key split cert never)
gpg --batch --quiet --pinentry-mode loopback --passphrase '' --quick-add-key "$split" ed25519 sign never
printf '#!/bin/sh\nexec gpg --faked-system-time %s "$@"\n' "$past" > "$work/gpg-past"
chmod +x "$work/gpg-past"

git init --quiet --initial-branch=main "$repo"
git -C "$repo" config user.name Test
git -C "$repo" config user.email test@example.invalid
mkdir -p "$repo/keys" "$repo/.github/release"
cp "$published_key" "$repo/.github/release/"
declare_version 1.0.0
export_keys release "$release"
export_keys both "$release" "$other"
export_keys valid "$revoked"
export_keys revoked "$revoked"
export_keys expired "$expired"
export_keys split "$split"
echo "not a key" > "$repo/keys/broken.asc"
tip=$(commit first)
declare_version 1.1.0
next=$(commit second)
printf '{ "name": "site", "version": "2.0.0" }\n' > "$repo/package.json"
site=$(commit third)
git -C "$repo" switch --quiet --create side
declare_version 1.0.5
side=$(commit side)
git -C "$repo" switch --quiet main

signed_tag v1.0.0 "$release" "$tip"
signed_tag v1.1.0 "$split" "$next"
signed_tag v1.2.0 "$release" "$next"
signed_tag v1.0.5 "$release" "$side"
signed_tag v2.0.0 "$release" "$site"
signed_tag v2.1.0 "$release" "$site"
signed_tag v1.0.0-rc.1 "$release" "$tip"
signed_tag v01.0.0 "$release" "$tip"
signed_tag v3.0.0 "$release" "$tip^{tree}"
git -C "$repo" tag v3.0.1 "$tip"
git -C "$repo" tag -a -m v3.0.2 v3.0.2 "$tip"
signed_tag v3.0.3 "$other" "$tip"
signed_tag v3.0.4 "$revoked" "$tip"
signed_tag v3.0.5 "$expired" "$tip" -c gpg.program="$work/gpg-past"
git -C "$repo" update-ref refs/tags/v3.0.6 "$(git -C "$repo" rev-parse refs/tags/v1.0.0)"

sed 's/^:-----/-----/' "$GNUPGHOME/openpgp-revocs.d/$revoked.rev" | gpg --batch --quiet --import 2> /dev/null
export_keys revoked "$revoked"
git -C "$repo" update-ref refs/remotes/origin/main "$(commit revocation)"
git -C "$repo" switch --quiet --detach "$tip"

check "a tag signed by the release key on main" accepted v1.0.0 keys/release.asc "$release"
check "a tag signed by a subkey" accepted v1.1.0 keys/split.asc "$split"
check "a missing tag" "not an annotated tag" v9.9.9 keys/release.asc "$release"
check "a lightweight tag" "not an annotated tag" v3.0.1 keys/release.asc "$release"
check "an annotated tag without signature" "no valid signature" v3.0.2 keys/release.asc "$release"
check "a tag signed by a key absent from the key file" "no valid signature" v3.0.3 keys/release.asc "$release"
check "a tag signed by another key of the key file" "signed by $other, not by the release key" v3.0.3 keys/both.asc "$release"
check "a tag signed before a revocation, key file from before it" "declares version 1.0.0" v3.0.4 keys/valid.asc "$revoked"
check "a key revoked on main after the tagged commit" "signed by a revoked key" v3.0.4 keys/revoked.asc "$revoked"
check "a tag signed by an expired key" "signed by an expired key" v3.0.5 keys/expired.asc "$expired"
check "a signed tag object under another name" "carries another name" v3.0.6 keys/release.asc "$release"
check "a tag on a tree" "points to a tree, not to a commit" v3.0.0 keys/release.asc "$release"
run_commit=$next check "a tag moved to another commit" "points to commit $tip, not to $next" v1.0.0 keys/release.asc "$release"
check "a commit off main" "is not on origin/main" v1.0.5 keys/release.asc "$release"
check "a version that differs from the manifest" "declares version 1.1.0" v1.2.0 keys/release.asc "$release"
check "a version read from package.json" accepted v2.0.0 keys/release.asc "$release"
check "a version that differs from package.json" "declares version 2.0.0" v2.1.0 keys/release.asc "$release"
check "a preliminary version" "not of the form v1.2.3" v1.0.0-rc.1 keys/release.asc "$release"
check "a version with a leading zero" "not of the form v1.2.3" v01.0.0 keys/release.asc "$release"
check "a key file that holds no key" "holds no usable public key" v1.0.0 keys/broken.asc "$release"
check "a key file absent from main" "holds no usable public key" v1.0.0 keys/absent.asc "$release"
check "the published key by default" "no valid signature by a key of .github/release/playdqmj1-release-key.asc" v1.0.0

pinned=$(sed -n 's/^fingerprint=${4:-\([0-9A-F]*\)}$/\1/p' "$scripts/release-tag.sh")
installed=$pinned
if [ -e "$scripts/../../deploy/playdqmj1-install" ]; then
  installed=$(sed -n 's/^readonly RELEASE_FINGERPRINT=//p' "$scripts/../../deploy/playdqmj1-install")
fi
primary=$(gpg --batch --quiet --with-colons --show-keys "$published_key" | awk -F: '/^fpr/ {print $10; exit}')
if [ -n "$primary" ] && [ "$pinned $installed" = "$primary $primary" ]; then
  echo "OK the published key carries the fingerprint pinned by the workflow and the installer"
else
  echo "ERROR the published key is $primary, the workflow pins $pinned and the installer $installed"
  failures=$((failures + 1))
fi
[ "$failures" -eq 0 ]
