#!/usr/bin/env bash
set -euo pipefail

scripts=$(dirname "$(realpath "$0")")

# shellcheck source-path=SCRIPTDIR source=install-bench.sh
source "$scripts/install-bench.sh"

check_first_installs() {
  refuses "a component without release" "playdqmj1-server has no published release" server
  publish server 1.0.0
  touch "$work/behaviour/1.0.0/broken"
  refuses "a first version that does not start" "server 1.0.0 was refused, no version is active" server
  rm "$work/behaviour/1.0.0/broken"
  publish web 1.0.0
  rm -r "$work/root" && mkdir "$work/root"
  umask 000
  accepts "first installation of the server" "server 1.0.0 none" server
  umask 077
  accepts "first installation of the site" "web 1.0.0 none" web
  umask 022
  holds "nothing installed is writable by others" test -z "$(find "$work/root" ! -type l -perm /022)"
  holds "everything installed is readable by the services" test -z "$(find "$work/root" ! -type l ! -perm -044)"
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
  touch "$work/state/not-enabled"
  refuses "an update while the return at start is not enabled" "run systemctl enable playdqmj1-resume.service" server 1.2.0
  refuses "a rollback while the return at start is not enabled" "run systemctl enable playdqmj1-resume.service" --rollback web
  rm "$work/state/not-enabled"
}

check_public_name() {
  local named="PLAYDQMJ1_SERVER_NAME=play.example.org" missing="does not set PLAYDQMJ1_SERVER_NAME" case
  publish server 2.0.0
  : > "$work/state/systemctl"
  rm "$work/server.env"
  refuses "a host without environment file" "$missing" server 2.0.0
  for case in '' '# '"$named" 'PLAYDQMJ1_SERVER_NAME=' 'PLAYDQMJ1_SERVER_NAME=""' "$named"$'\nPLAYDQMJ1_SERVER_NAME='; do
    echo "$case" > "$work/server.env"
    refuses "a host whose environment file is \"${case//$'\n'/ then }\"" "$missing" server 2.0.0
  done
  holds "the running version is neither stopped nor started again" \
    test "$(cut -d ' ' -f 1 "$work/state/systemctl" | sort -u | paste -sd ' ') $(cat "$work/state/running")" = "cat is-enabled 1.2.0"
  holds "nothing was downloaded" test ! -e "$work/root/releases/server/2.0.0"
  accepts "the site does not need the name" "web 1.1.0 1.0.0" web 1.1.0
  accepts "the former site again" "web 1.0.0 1.1.0" --rollback web
  accepts "a rollback does not need the name" "server 1.1.0 1.2.0" --rollback server
  printf '%s\n' 'RUST_LOG=info' 'PLAYDQMJ1_SERVER_NAME="play.example.org"' > "$work/server.env"
  accepts "a name between quotes" "server 1.2.0 1.1.0" server 1.2.0
  echo "$named" > "$work/server.env"
}

check_proofs() {
  local file
  file="$work/remote/server/v2.0.0/$(archive_of server 2.0.0)"
  publish server 2.0.0
  echo altered >> "$file"
  refuses "an altered archive" "does not match its checksum" server 2.0.0
  publish server 2.0.0
  sed -i -E 's/^(.)(.{63})/\2\1/' "$work/remote/server/v2.0.0/SHA256SUMS"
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
  echo altered >> "$file.sigstore.json"
  refuses "an altered attestation" "$(basename "$file").sigstore.json does not match its checksum" server 2.0.0
  publish server 2.0.0
  sed -i 's|refs/tags/v2.0.0|refs/tags/v1.2.0|' "$file.sigstore.json"
  (cd "$(dirname "$file")" && sha256sum -- playdqmj1-* > SHA256SUMS)
  sign server 2.0.0 "$release"
  refuses "an attestation of another tag" "is not attested by $owner/playdqmj1-server/.github/workflows/release.yml@refs/tags/v2.0.0" server 2.0.0
}

check_keys() {
  local revoked expired
  revoked=$(new_key revoked sign never)
  expired=$(new_key expired sign 1d --faked-system-time 20200101T000000!)
  publish server 2.0.0
  sign server 2.0.0 "$other"
  refuses "a signature by another key" "signed by $other, not by the release key" server 2.0.0
  sign server 2.0.0 "$release" --local-user "$other!"
  refuses "a second signature beside that of the release key" "carries no valid signature" server 2.0.0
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
  publish server 2.0.0 truncate -s 300M large
  refuses "an archive that is too large once extracted" "bytes once extracted, more than the limit of 268435456" server 2.0.0
  adapt "$work/playdqmj1-install" MAX_TREE_BYTES=1048576
  publish server 2.0.0 touch file-{1..300}
  refuses "an archive of too many files" "more than the limit of 1048576" server 2.0.0
  adapt "$work/playdqmj1-install" MAX_TREE_BYTES=268435456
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

check_unsafe_databases() {
  local shared
  shared="/dev/shm/playdqmj1-$$.sqlite"
  publish server 2.0.0
  cp "$work/playdqmj1-install" "$work/complete"
  adapt "$work/playdqmj1-install" DATABASE="$shared"
  sqlite3 "$shared" "CREATE TABLE log(version)"
  refuses "a database on a file system of its own" "/dev/shm is a file system of its own" server 2.0.0
  rm "$shared"
  mv "$work/complete" "$work/playdqmj1-install"
  sqlite3 "$work/var/playdqmj1.sqlite" "ALTER TABLE schema_meta RENAME COLUMN version TO other"
  refuses "a schema that is unreadable" "is unreadable, server is left as it is" server 2.0.0
  sqlite3 "$work/var/playdqmj1.sqlite" "ALTER TABLE schema_meta RENAME COLUMN other TO version"
}

check_failed_health() {
  local before
  touch "$work/behaviour/2.0.0/other-build"
  refuses "an answer of another build" "in http://127.0.0.1:9090/metrics is missing" server 2.0.0
  rm "$work/behaviour/2.0.0/other-build"
  before=$(rows log)
  publish server 2.0.0 chmod 7755 playdqmj1-server deploy
  touch "$work/behaviour/2.0.0/unhealthy"
  refuses "a version that is not ready" "2.0.0 was refused, 1.2.0 is active again" server 2.0.0
  holds "no special permission is installed" test -z "$(find "$work/root" -perm /7000)"
  holds "the former binary runs again" running_is 1.2.0
  holds "the unchanged schema is written to the journal" says "schema 2 unchanged, the database is kept"
  holds "writes are kept when the schema is unchanged" test "$(rows log)" = "$before 2.0.0 1.2.0"
  touch "$work/behaviour/2.0.0/broken"
  refuses "a version that does not start" "server 2.0.0 does not start" server 2.0.0
  before=$(rows log)
  echo 3 > "$work/behaviour/2.0.0/schema"
  chown -R 65534:65534 "$work/var"
  : > "$work/state/systemctl"
  refuses "a version that migrates then fails" "2.0.0 was refused, 1.2.0 is active again" server 2.0.0
  holds "the restoration is written to the journal" says "the refused database and its later writes are moved to $work/playdqmj1-refused-"
  holds "the reason of the restoration is written to the journal" says "schema went from 2 to 3"
  holds "the schema is the former one" test "$(rows schema_meta)" = 2
  holds "the restored database is the copy made before the update" test "$(rows log)" = "$before 1.2.0"
  holds "the restored database belongs to the service" \
    test "$(stat -c '%u %g %a' "$work/var/playdqmj1.sqlite")" = "65534 65534 600"
  holds "the migrated database and its later writes are kept" kept_database_holds "$before 2.0.0"
  holds "the service is stopped before its database is replaced" \
    test "$(cut -d ' ' -f 1 "$work/state/systemctl" | paste -sd ' ')" = "cat is-enabled reset-failed restart stop reset-failed restart"
  rm "$work/behaviour/2.0.0/broken" "$work/behaviour/2.0.0/unhealthy"
  accepts "the same version once it is healthy" "server 2.0.0 1.2.0" server 2.0.0
  refuses "a rollback across a migration" "1.2.0 was refused, 2.0.0 is active again" --rollback server
  holds "the migrated database is untouched by the refused rollback" test "$(rows schema_meta)" = "2 3"
  publish web 1.2.0 touch refused-by-nginx
  refuses "a site refused by nginx" "web 1.2.0 was refused, 1.0.0 is active again" web
  publish web 1.3.0
  touch "$work/behaviour/1.3.0/unhealthy"
  refuses "a site that does not answer" "web 1.3.0 was refused, 1.0.0 is active again" web
  rm "$work/behaviour/1.3.0/unhealthy"
  touch "$work/behaviour/1.3.0/other-site"
  refuses "a site of another version" "does not serve $work/root/current/web/site/version.json with its security headers" web
  rm "$work/behaviour/1.3.0/other-site"
  touch "$work/behaviour/1.3.0/without-policy"
  refuses "a site without its security headers" "does not serve $work/root/current/web/site/version.json with its security headers" web
}

kept_database_holds() {
  [ "$(kept_databases refused | wc -l)" -eq 1 ] \
    && [ "$(stat -c %a "$(dirname "$(kept_databases refused)")")" = 700 ] \
    && [ "$(sqlite3 "$(kept_databases refused)" "SELECT group_concat(version, ' ') FROM (SELECT version FROM log ORDER BY rowid)")" = "$1" ]
}

forget_kept_databases() {
  find "$work" -maxdepth 1 -name 'playdqmj1-refused-*' -exec rm -r {} +
}

after_start() {
  printf '#!/usr/bin/env bash\nset -euo pipefail\n%s\n' "$2" > "$work/behaviour/$1/after-start"
  chmod +x "$work/behaviour/$1/after-start"
}

check_hostile_service() {
  local before state="$work/var"
  forget_kept_databases
  before=$(rows log)
  mkdir "$work/outside"
  publish server 2.1.0
  touch "$work/behaviour/2.1.0/broken"
  # shellcheck disable=SC2016
  after_start 2.1.0 'for name in .restored restored playdqmj1.sqlite playdqmj1.sqlite-wal playdqmj1.sqlite-shm playdqmj1.sqlite-journal; do
    ln -sfn "$WORK/outside/$name" "$WORK/var/$name"
  done'
  refuses "a service that leaves links behind" "2.1.0 was refused, 2.0.0 is active again" server 2.1.0
  holds "nothing is written through these links" test -z "$(find "$work/outside" -mindepth 1)"
  holds "the database is a file again" test "$(stat -c '%F %u %a' "$state/playdqmj1.sqlite")" = "regular file 65534 600"
  holds "the writes made before are all there" test "$(rows log)" = "$before 2.0.0"
  # shellcheck disable=SC2016
  after_start 2.1.0 'unlink "$WORK/var/playdqmj1.sqlite"; mkdir "$WORK/var/playdqmj1.sqlite"'
  refuses "a service that replaces its database by a directory" "2.1.0 was refused, 2.0.0 is active again" server 2.1.0
  holds "the writes made before are still all there" test "$(rows log)" = "$before 2.0.0 2.0.0"
  chown -R root "$state"
  mv "$state/playdqmj1.sqlite" "$state/aside"
  ln -s "$work/outside/absent" "$state/playdqmj1.sqlite"
  refuses "a database that is a broken link" "the database could not be saved, server is left as it is" server 2.1.0
  mv --no-target-directory "$state/aside" "$state/playdqmj1.sqlite"
}

check_unfinished_return() {
  local before
  forget_kept_databases
  before="$(rows log)"
  echo 4 > "$work/behaviour/2.1.0/schema"
  after_start 2.1.0 ':'
  touch "$work/state/no-stop"
  run server 2.1.0
  holds "a service that does not stop keeps its database" test "$status $(rows schema_meta) $(kept_databases refused)" = "1 2 3 4 "
  holds "the reason is written to the journal" says "playdqmj1-server.service did not stop, the database is left as it is"
  rm "$work/state/no-stop"
  accepts "the next run finishes the return" "server 2.0.0 1.2.0 web 1.0.0" web 1.0.0
  holds "the database of the former version is back" test "$(rows schema_meta) $(rows log)" = "2 3 $before 2.0.0"
  forget_kept_databases
  before="$(rows log)"
  # shellcheck disable=SC2016
  after_start 2.1.0 'mv "$WORK/backups" "$WORK/moved"'
  run server 2.1.0
  holds "a copy that is missing leaves the refused database in place" \
    test "$status $(rows schema_meta) $(rows log) $(kept_databases refused)" = "1 2 3 4 $before 2.1.0 "
  holds "the missing copy is named in the journal" says "could not be prepared, the database is left as it is"
  mv "$work/moved" "$work/backups"
  run --status
  holds "the status names the unfinished return" \
    test "$(sed -n 2p <<< "$output")" = "server: the activation of 2.1.0 is not finished and waits for a choice: run playdqmj1-install --accept server to keep 2.1.0 if it answers, or --rollback server to return to 2.0.0"
  after_start 2.1.0 ':'
  accepts "a rollback finishes the return and goes no further" "server 2.0.0 1.2.0" --rollback server
  holds "the copy is back once it is found" test "$(rows log)" = "$before 2.0.0"
  holds "the refused writes are kept" kept_database_holds "$before 2.1.0"
  echo "former=../.." > "$work/root/pending/server"
  refuses "a file that does not describe an activation" "does not describe an activation" server
  rm "$work/root/pending/server"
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

check_first_installs
check_arguments
check_public_name
check_proofs
check_archives
check_unsafe_databases
check_failed_health
check_hostile_service
check_unfinished_return
check_interruptions
[ "$failures" -eq 0 ]
