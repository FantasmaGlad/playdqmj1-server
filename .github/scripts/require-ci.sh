#!/usr/bin/env bash
set -euo pipefail

CHECK="ci result"
GITHUB_ACTIONS_APP=15368

if [ "$#" -ne 1 ]; then
  echo "usage: require-ci.sh <commit>" >&2
  exit 2
fi

commit=$1
runs=$(gh api --method GET "repos/$GITHUB_REPOSITORY/commits/$commit/check-runs" \
  -f check_name="$CHECK" -f filter=latest -f per_page=100)
if ! jq -e --arg commit "$commit" --argjson app "$GITHUB_ACTIONS_APP" '
  [.check_runs[] | select(.app.id == $app)]
  | length > 0 and all(.[]; .head_sha == $commit and .status == "completed" and .conclusion == "success")
' <<< "$runs" > /dev/null; then
  echo "ERROR: \"$CHECK\" did not succeed on $commit, run the ci workflow on this commit first:" >&2
  jq -r '.check_runs[] | "\(.html_url) \(.status) \(.conclusion)"' <<< "$runs" >&2
  exit 1
fi
echo "\"$CHECK\" succeeded on $commit"
