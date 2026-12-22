#!/usr/bin/env bash
set -euo pipefail

if [ "$#" -ne 3 ]; then
  echo "usage: draft-release.sh <directory> <tag> <notes file>" >&2
  exit 2
fi

directory=$1
tag=$2
notes=$3

fail() {
  echo "ERROR: $tag: $1" >&2
  exit 1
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

(cd "$directory" && sha256sum --check --quiet --strict SHA256SUMS) || fail "the files changed after verification"
rendered=$(mktemp)
trap 'rm -f "$rendered"' EXIT
render_notes > "$rendered"
remove_draft
gh release create "$tag" --repo "$GITHUB_REPOSITORY" --draft --verify-tag \
  --title "${GITHUB_REPOSITORY#*/} ${tag#v}" --notes-file "$rendered" "$directory"/*
echo "$tag: draft created, SHA256SUMS awaits its signature"
