#!/usr/bin/env bash
set -euo pipefail

scripts=$(dirname "$(realpath "$0")")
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

says() {
  [[ "$output" == *"$1"* ]] && grep -qF -- "$1" "$work/state/journal"
}

check_first_installs() {
  refuses "a component without release" "playdqmj1-server has no published release" server
  publish server 1.0.0
  touch "$work/behaviour/1.0.0/broken"
  refuses "a first version that does not start" "server 1.0.0 was refused, no version is active" server
  rm "$work/behaviour/1.0.0/broken"
  publish web 1.0.0
  accepts "first installation of the server" "server 1.0.0 none" server
  accepts "first installation of the site" "web 1.0.0 none" web
  holds "installed files belong to nobody else and are not writable by others" \
    test -z "$(find "$work/root/releases" -type f -perm /022)"
  accepts "the active version again" "server 1.0.0 none" server
  refuses "a rollback without previous version" "has no previous version" --rollback server
  publish server 1.1.0
  accepts "update to the latest version" "server 1.1.0 1.0.0" server
  publish server 1.2.0
  accepts "update to a given version" "server 1.2.0 1.1.0" server 1.2.0
  holds "two versions are kept" releases_are server "1.1.0 1.2.0"
  refuses "an older version" "1.0.0 is older than the active 1.2.0" server 1.0.0
  accepts "rollback" "server 1.1.0 1.2.0" --rollback server
  holds "the previous binary runs after a rollback" running_is 1.1.0
  accepts "return to the newer version" "server 1.2.0 1.1.0" server 1.2.0
  publish web 1.1.0
  accepts "update of the site" "web 1.1.0 1.0.0" web
  accepts "rollback of the site" "web 1.0.0 1.1.0" --rollback web
  run --status
  holds "status" test "$output" = $'server: active 1.2.0, previous 1.1.0\nweb: active 1.0.0, previous 1.1.0'
}

check_arguments() {
  refuses "a version that is a path" "is not a version" server ../../etc
  refuses "a version absent from the releases" "could not be downloaded" server 8.8.8
  refuses "an unknown component" "Usage:" client
  refuses "an unknown option" "Usage:" --force server
  refuses "a version given to a rollback" "Usage:" --rollback server 1.0.0
  cp "$work/playdqmj1-install" "$work/complete"
  adapt "$work/playdqmj1-install" TOOLS="(curl absent-a gpg absent-b)"
  refuses "missing commands" "missing commands, install them first: absent-a absent-b" server
  mv "$work/complete" "$work/playdqmj1-install"
}

check_proofs() {
  local file
  file="$work/remote/server/v2.0.0/$(archive_of server 2.0.0)"
  publish server 2.0.0
  echo altered >> "$file"
  refuses "an altered archive" "does not match its checksum" server 2.0.0
  publish server 2.0.0
  sed -i 's/^./0/; s/^0\(.\)/f\1/' "$work/remote/server/v2.0.0/SHA256SUMS"
  refuses "altered checksums" "carries no valid signature" server 2.0.0
  sign server 2.0.0 "$release"
  refuses "checksums that do not match, signed" "does not match its checksum" server 2.0.0
  publish server 2.0.0
  sed -i "/ $(basename "$file")\$/d" "$work/remote/server/v2.0.0/SHA256SUMS"
  sign server 2.0.0 "$release"
  refuses "an archive that is not listed" "does not list $(basename "$file") exactly once" server 2.0.0
  publish server 2.0.0
  rm "$work/remote/server/v2.0.0/SHA256SUMS.asc"
  refuses "unsigned checksums" "SHA256SUMS.asc could not be downloaded" server 2.0.0
  check_keys
  publish server 2.0.0
  sed -i 's|refs/tags/v2.0.0|refs/tags/v1.2.0|' "$file.sigstore.json"
  (cd "$(dirname "$file")" && sha256sum -- playdqmj1-* > SHA256SUMS)
  sign server 2.0.0 "$release"
  refuses "an attestation of another tag" "is not attested by $owner/playdqmj1-server/.github/workflows/release.yml@refs/tags/v2.0.0" server 2.0.0
}

check_keys() {
  publish server 2.0.0
  sign server 2.0.0 "$other"
  refuses "a signature by another key" "signed by $other, not by the release key" server 2.0.0
  gpg --batch --armor --export "$release" > "$work/remote/key.asc"
  refuses "a signature by a key that is not published" "carries no valid signature" server 2.0.0
  echo "no key" > "$work/remote/key.asc"
  refuses "a key file without key" "holds no usable public key" server 2.0.0
  gpg --batch --armor --export "$expired" > "$work/remote/key.asc"
  sign server 2.0.0 "$expired" --faked-system-time 20200101T000000!
  adapt "$work/playdqmj1-install" RELEASE_FINGERPRINT="$expired"
  refuses "a signature by an expired key" "signed by an expired key" server 2.0.0
  sign server 2.0.0 "$revoked"
  sed 's/^:-----/-----/' "$GNUPGHOME/openpgp-revocs.d/$revoked.rev" | gpg --batch --quiet --import 2> /dev/null
  gpg --batch --armor --export "$revoked" > "$work/remote/key.asc"
  adapt "$work/playdqmj1-install" RELEASE_FINGERPRINT="$revoked"
  refuses "a signature by a revoked key" "signed by a revoked key" server 2.0.0
  adapt "$work/playdqmj1-install" RELEASE_FINGERPRINT="$release"
  gpg --batch --armor --export "$release" "$other" > "$work/remote/key.asc"
}

check_archives() {
  publish server 2.0.0 ln -s /etc/passwd link
  refuses "a symbolic link in the archive" "neither a file nor a directory" server 2.0.0
  publish server 2.0.0 ln playdqmj1-server link
  refuses "a hard link in the archive" "neither a file nor a directory" server 2.0.0
  publish server 2.0.0 mkfifo pipe
  refuses "a pipe in the archive" "neither a file nor a directory" server 2.0.0
  repack "s|^\./deploy|../deploy|"
  refuses "a path that leaves the archive" "holds a path that leaves the archive" server 2.0.0
  repack "s|^\./deploy|/tmp/deploy|"
  refuses "an absolute path in the archive" "holds a path that leaves the archive" server 2.0.0
  publish server 2.0.0 touch $'line\nbreak'
  refuses "a control character in a name" "holds an unexpected name" server 2.0.0
  publish server 2.0.0 sed -i 's/2\.0\.0/1.9.0/' version.json
  refuses "a description of another version" "does not describe version 2.0.0" server 2.0.0
  publish server 2.0.0 sed -i 's/-unknown-linux-gnu/-apple-darwin/' version.json
  refuses "a description of another target" "version.json describes playdqmj1-server for" server 2.0.0
  publish server 2.0.0 rm playdqmj1-server
  refuses "an archive without binary" "holds no executable" server 2.0.0
}

repack() {
  local tree file
  tree=$(mktemp -d -p "$work")
  publish server 2.0.0
  file="$work/remote/server/v2.0.0/$(archive_of server 2.0.0)"
  write_tree server 2.0.0 "$tree"
  tar --create --gzip --absolute-names --transform "$1" --file "$file" -C "$tree" .
  seal server 2.0.0
}

check_failed_health() {
  local before
  before=$(rows log)
  publish server 2.0.0
  touch "$work/behaviour/2.0.0/unhealthy"
  refuses "a version that is not ready" "2.0.0 was refused, 1.2.0 is active again" server 2.0.0
  holds "the former binary runs again" running_is 1.2.0
  holds "the unchanged schema is written to the journal" says "schema 2 unchanged, the database is kept"
  holds "writes are kept when the schema is unchanged" test "$(rows log)" = "$before 2.0.0 1.2.0"
  touch "$work/behaviour/2.0.0/broken"
  refuses "a version that does not start" "server 2.0.0 does not start" server 2.0.0
  before=$(rows log)
  echo 3 > "$work/behaviour/2.0.0/schema"
  refuses "a version that migrates then fails" "2.0.0 was refused, 1.2.0 is active again" server 2.0.0
  holds "the restoration is written to the journal" says "schema went from 2 to 3, the database is restored from"
  holds "the schema is the former one" test "$(rows schema_meta)" = 2
  holds "the restored database is the copy made before the update" test "$(rows log)" = "$before 1.2.0"
  holds "the migrated database is kept in a copy" migrated_copy_exists
  rm "$work/behaviour/2.0.0/broken" "$work/behaviour/2.0.0/unhealthy"
  accepts "the same version once it is healthy" "server 2.0.0 1.2.0" server 2.0.0
  refuses "a rollback across a migration" "1.2.0 was refused, 2.0.0 is active again" --rollback server
  holds "the migrated database is untouched by the refused rollback" test "$(rows schema_meta)" = "2 3"
  publish web 1.2.0 touch refused-by-nginx
  refuses "a site refused by nginx" "web 1.2.0 was refused, 1.0.0 is active again" web
  publish web 1.3.0
  touch "$work/behaviour/1.3.0/unhealthy"
  refuses "a site that does not answer" "web 1.3.0 was refused, 1.0.0 is active again" web
}

migrated_copy_exists() {
  local file
  for file in "$work"/backups/*.zst; do
    zstd --quiet --decompress --force "$file" -o "$work/seen.sqlite"
    if [ "$(sqlite3 "$work/seen.sqlite" 'SELECT MAX(version) FROM schema_meta')" = 3 ]; then
      return 0
    fi
  done
  return 1
}

wait_for() {
  local attempt
  for ((attempt = 0; attempt < 100; attempt++)); do
    [ ! -e "$1" ] || return 0
    sleep 0.1
  done
  return 1
}

check_interruptions() {
  local pid before
  before=$(active server)
  publish server 3.0.0
  echo 3 > "$work/behaviour/3.0.0/schema"
  touch "$work/state/slow"
  PATH="$work/bin:$PATH" "$work/playdqmj1-install" server > "$work/first" 2>&1 &
  pid=$!
  wait_for "$work/state/reached"
  status=0
  output=$(PATH="$work/bin:$PATH" "$work/playdqmj1-install" server 2>&1) || status=$?
  holds "a second run at the same time" test "$status $output" = "1 ERROR: another run holds $work/lock"
  kill -TERM "$pid"
  wait "$pid" || status=$?
  holds "an interrupted download leaves nothing" test "$status $(active server) $(find "$work/root" -name '.staging.*')" = "1 $before "
  rm "$work/state/reached"
  PATH="$work/bin:$PATH" "$work/playdqmj1-install" server > "$work/first" 2>&1 &
  pid=$!
  wait_for "$work/state/reached"
  kill -KILL "$pid"
  wait "$pid" 2> /dev/null || true
  holds "a killed download leaves the active version" test "$(active server)" = "$before"
  rm "$work/state/slow" "$work/state/probed"
  flock "$work/lock" true
  touch "$work/behaviour/3.0.0/unhealthy"
  PATH="$work/bin:$PATH" "$work/playdqmj1-install" server > "$work/first" 2>&1 &
  pid=$!
  wait_for "$work/state/probed"
  output=$(cat "$work/first")
  holds "the new version is linked during its health check" test "$(active server)" = "server 3.0.0 2.0.0"
  kill -TERM "$pid"
  status=0
  wait "$pid" || status=$?
  output=$(cat "$work/first")
  holds "an interruption after the switch returns to the former version" \
    test "$status $(active server) $(cat "$work/state/running")" = "1 $before 2.0.0"
  holds "leftovers of a killed run are removed" test -z "$(find "$work/root" -name '.staging.*')"
  rm "$work/behaviour/3.0.0/unhealthy"
  accepts "the next run succeeds" "server 3.0.0 2.0.0" server
}

mkdir -m 0700 "$GNUPGHOME"
mkdir -p "$work"/{root,var,backups,state,behaviour,remote}
release=$(new_key release sign never)
other=$(new_key other sign never)
revoked=$(new_key revoked sign never)
expired=$(new_key expired sign 1d --faked-system-time 20200101T000000!)
gpg --batch --armor --export "$release" "$other" > "$work/remote/key.asc"
create_commands
cp "$deploy/playdqmj1-install" "$deploy/playdqmj1-backup" "$work/"
adapt "$work/playdqmj1-install" RELEASE_FINGERPRINT="$release" ROOT="$work/root" DATABASE="$work/var/playdqmj1.sqlite" \
  BACKUP="$work/playdqmj1-backup" LOCK="$work/lock" HEALTH_ATTEMPTS=2
adapt "$work/playdqmj1-backup" DATABASE="$work/var/playdqmj1.sqlite" DIRECTORY="$work/backups" READERS="$(id -gn)"

check_first_installs
check_arguments
check_proofs
check_archives
check_failed_health
check_interruptions
[ "$failures" -eq 0 ]
