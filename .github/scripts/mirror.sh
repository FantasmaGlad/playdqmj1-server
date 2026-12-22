#!/usr/bin/env bash
set -euo pipefail

readonly HOST_KEY="codeberg.org ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIIVIC02vnjFyL+I4RHfvIGNtOgJMe769VTF1VR4EB3ZB"
readonly ATTEMPTS=4
remote=${1:-ssh://git@codeberg.org/$GITHUB_REPOSITORY.git}
pause=${2:-60}
longest_push=${3:-240}

if [ "$#" -eq 0 ]; then
  work=$(mktemp -d)
  trap 'ssh-agent -k > /dev/null; rm -rf "$work"' EXIT
  eval "$(ssh-agent -s)" > /dev/null
  ssh-add -q - <<< "${CODEBERG_KEY:?}"
  unset CODEBERG_KEY
  echo "$HOST_KEY" > "$work/known_hosts"
  export GIT_SSH_COMMAND="ssh -o UserKnownHostsFile=$work/known_hosts -o StrictHostKeyChecking=yes -o BatchMode=yes -o ConnectTimeout=20"
fi

refs=(refs/remotes/origin/main:refs/heads/main)
strangers=()
listed=yes
published=$(gh release list --exclude-drafts --limit 1000 --json tagName --jq '.[].tagName') || listed=no
while read -r version; do
  if [ -z "$version" ]; then
    continue
  fi
  if [[ "$version" =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]] && git merge-base --is-ancestor "refs/tags/$version" refs/remotes/origin/main; then
    refs+=("refs/tags/$version:refs/tags/$version")
  else
    strangers+=("$version")
  fi
done <<< "$published"

for ((attempt = 1; attempt <= ATTEMPTS; attempt++)); do
  outcome=$(timeout "$longest_push" git push --porcelain "$remote" "${refs[@]}" 2>&1) && status=0 || status=$?
  echo "$outcome"
  if [ "$status" -eq 0 ] || grep -q '^!.*\[rejected\]' <<< "$outcome"; then
    break
  fi
  if [ "$attempt" -lt "$ATTEMPTS" ]; then
    sleep "$pause"
  fi
done

if grep -q '^!.*\[rejected\]' <<< "$outcome"; then
  echo "ERROR: the copy holds a commit or a tag that this repository no longer has" >&2
  exit 1
fi
if [ "$status" -ne 0 ]; then
  echo "ERROR: $remote did not take the copy after $ATTEMPTS attempts" >&2
  exit 1
fi
if [ "$listed" = no ]; then
  echo "ERROR: main is copied, the published versions could not be read" >&2
  exit 1
fi
if [ "${#strangers[@]}" -gt 0 ]; then
  echo "ERROR: not copied, a published version is a commit of main: ${strangers[*]}" >&2
  exit 1
fi
