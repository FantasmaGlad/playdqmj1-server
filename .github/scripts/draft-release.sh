#!/usr/bin/env bash
set -euo pipefail

if [ "$#" -ne 4 ]; then
  echo "usage: draft-release.sh <directory> <tag> <notes file> <digest of SHA256SUMS>" >&2
  exit 2
fi

directory=$1
tag=$2
notes=$3
verified=$4
export LC_ALL=C

fail() {
  echo "ERROR: $tag: $1" >&2
  exit 1
}

check_files() {
  local listed found
  [ "$(sha256sum < "$directory/SHA256SUMS")" = "$verified  -" ] || fail "SHA256SUMS is not the one that the verification wrote"
  (cd "$directory" && sha256sum --check --quiet --strict SHA256SUMS) || fail "the files changed after verification"
  listed=$(cut -c 67- "$directory/SHA256SUMS" | sort)
  found=$(find "$directory" -mindepth 1 ! -name SHA256SUMS -printf '%P\n' | sort)
  diff <(echo "$listed") <(echo "$found") >&2 || fail "the files to publish are not the verified ones"
}

remove_draft() {
  local releases state identifier
  releases=$(gh api --paginate "repos/$GITHUB_REPOSITORY/releases?per_page=100" \
    --jq ".[] | select(.tag_name == \"$tag\") | \"\(.id) \(.draft)\"")
  while read -r identifier state; do
    [ -n "$identifier" ] || continue
    [ "$state" = true ] || fail "already published, a published release is never replaced: publish a new version"
    gh api --method DELETE "repos/$GITHUB_REPOSITORY/releases/$identifier"
    echo "removed the former draft $identifier"
  done <<< "$releases"
}

render_notes() {
  local version=${tag#v}
  sed -e "s|@VERSION@|$version|g" -e "s|@REPOSITORY@|$GITHUB_REPOSITORY|g" "$notes"
  echo
  gh api --method POST "repos/$GITHUB_REPOSITORY/releases/generate-notes" -f tag_name="$tag" --jq .body
}

check_files
rendered=$(mktemp)
trap 'rm -f "$rendered"' EXIT
render_notes > "$rendered"
remove_draft
gh release create "$tag" --repo "$GITHUB_REPOSITORY" --draft --verify-tag \
  --title "${GITHUB_REPOSITORY#*/} ${tag#v}" --notes-file "$rendered" "$directory"/*
echo "$tag: draft created, SHA256SUMS awaits its signature"
