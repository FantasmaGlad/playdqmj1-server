#!/usr/bin/env bash
set -euo pipefail

scripts=$(dirname "$(realpath "${BASH_SOURCE[0]}")")
deploy=$(realpath "$scripts/../../deploy")
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
export WORK="$work" GNUPGHOME="$work/keys"
export REAL_PATH="$PATH"
failures=0
output=
status=0

# shellcheck source-path=SCRIPTDIR source=fake-release.sh
source "$scripts/fake-release.sh"

run() {
  status=0
  output=$(PATH="$work/bin:$PATH" "$work/playdqmj1-install" "$@" 2>&1) || status=$?
}

report() {
  if [ "$2" = yes ]; then
    echo "OK $1"
  else
    echo "ERROR $1: status $status, $(active server), $(active web), output:"
    echo "$output"
    failures=$((failures + 1))
  fi
}

active() {
  local link result=$1
  for link in current previous; do
    result+=" $(basename "$(readlink "$work/root/$link/$1" || echo none)")"
  done
  echo "$result"
}

accepts() {
  local name=$1 expected=$2 met=no
  shift 2
  run "$@"
  [[ "$status" -ne 0 || "$(active server) $(active web)" != *"$expected"* ]] || met=yes
  report "$name" "$met"
}

refuses() {
  local name=$1 expected=$2 before met=no
  shift 2
  before="$(active server) $(active web)"
  run "$@"
  if [[ "$status" -ne 0 && "$output" == *"$expected"* && "$before" = "$(active server) $(active web)" ]] \
    && [ -z "$(find "$work/root" -name '.staging.*')" ]; then
    met=yes
  fi
  report "$name" "$met"
}

holds() {
  local name=$1 met=no
  shift
  if "$@"; then
    met=yes
  fi
  report "$name" "$met"
}

rows() {
  sqlite3 "$work/var/playdqmj1.sqlite" "SELECT group_concat(version, ' ') FROM (SELECT version FROM $1 ORDER BY rowid)"
}

releases_are() {
  [ "$(find "$work/root/releases/$1" -mindepth 1 -maxdepth 1 -printf '%f\n' | sort | paste -sd ' ')" = "$2" ]
}

running_is() {
  [ "$(cat "$work/state/running")" = "$1" ]
}

kept_databases() {
  find "$work" -maxdepth 2 -path "$work/playdqmj1-$1-*/playdqmj1.sqlite"
}

says() {
  [[ "$output" == *"$1"* ]] && grep -qF -- "$1" "$work/state/journal"
}

wait_for() {
  local attempt
  for ((attempt = 0; attempt < 100; attempt++)); do
    [ ! -e "$1" ] || return 0
    sleep 0.1
  done
  return 1
}

mkdir -m 0700 "$GNUPGHOME"
mkdir -p "$work"/{root,var,backups,state,behaviour,remote}
echo PLAYDQMJ1_SERVER_NAME=play.example.org > "$work/server.env"
release=$(new_key release sign never)
other=$(new_key other sign never)
gpg --batch --armor --export "$release" "$other" > "$work/remote/key.asc"
create_commands
cp "$deploy/playdqmj1-install" "$deploy/playdqmj1-backup" "$work/"
adapt "$work/playdqmj1-install" RELEASE_FINGERPRINT="$release" ROOT="$work/root" DATABASE="$work/var/playdqmj1.sqlite" \
  PENDING="$work/root/pending" BACKUP="$work/playdqmj1-backup" ENVIRONMENT="$work/server.env" LOCK="$work/lock" HEALTH_ATTEMPTS=2
adapt "$work/playdqmj1-backup" DATABASE="$work/var/playdqmj1.sqlite" DIRECTORY="$work/backups" READERS="$(id -gn)" \
  PENDING="$work/root/pending"
