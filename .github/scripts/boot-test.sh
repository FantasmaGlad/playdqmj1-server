#!/usr/bin/env bash
set -euo pipefail

if [ "$#" -ne 1 ]; then
  echo "usage: boot-test.sh prepare-return|after-return|prepare-unfinished-move|after-unfinished-move|prepare-missing-copy|after-missing-copy" >&2
  exit 2
fi

# shellcheck source-path=SCRIPTDIR source=guide-bench.sh
source "$(dirname "$(realpath "$0")")/guide-bench.sh"

version=$(sed -n 's/.*"version": *"\([0-9.]*\)".*/\1/p' "$WORK/release/version.json")
next=103.0.0
state=$(realpath /var/lib/playdqmj1)
kept=/var/lib/private/playdqmj1-refused-unfinished
slow=/usr/local/bin/zstd
obstacle=/etc/systemd/system/playdqmj1-resume.service.d/obstacle.conf

begin_activation() {
  local attempt
  playdqmj1-install server "$next" > /dev/null 2>&1 &
  for ((attempt = 0; attempt < 100; attempt++)); do
    if [ -e /srv/playdqmj1/pending/server ] && active playdqmj1-server.service && schema_is 99; then
      check "an activation is in progress" status_is \
        "server: active $next, previous $version"$'\n'"server: the activation of $next is not finished: unless a run is in progress, the next one returns to $version first; what stopped a return is in journalctl --identifier playdqmj1-install"
      return
    fi
    sleep 0.1
  done
  check "an activation is in progress" false
}

check_return() {
  check "the server runs on the former version" status_is "server: active $version, previous none"
  check "the server answers" server_answers
  check "the schema is the former one" schema_is 3
  check "no activation is left" test -z "$(find /srv/playdqmj1/pending -type f)"
}

slow_decompression() {
  printf '#!/bin/sh\nsleep 10\nexec /usr/bin/zstd "$@"\n' > "$slow"
  chmod +x "$slow"
}

after_return() {
  rm "$slow"
  check "the return ran at start" journal_says playdqmj1-resume.service "server $next is undone, $version is the version to start"
  check "the return succeeded" test "$(systemctl show --property=Result --value playdqmj1-resume.service)" = success
  check_return
  check "nginx and the firewall start with the host" active nginx.service nftables.service
  check "the writes made before the activation are there" test "$(sqlite3 -readonly "$database" "SELECT COUNT(*) FROM before_the_cut")" = 1
}

prepare_unfinished_move() {
  systemctl stop playdqmj1-server.service
  install -d -m 0700 "$kept"
  cp --preserve=ownership "$state/playdqmj1.sqlite" "$kept/restored"
  mv "$state"/playdqmj1.sqlite* "$kept/"
  rm /srv/playdqmj1/current/server
  printf '%s\n' "refused=$next" "former=$version" former_previous= schema=3 copy=/var/backups/playdqmj1/absent "moving=$kept" blocked= "began=$(date +%s)" \
    > /srv/playdqmj1/pending/server
  install -d "$(dirname "$obstacle")"
  printf '[Service]\nReadWritePaths=\nReadWritePaths=/srv/playdqmj1 /run\n' > "$obstacle"
}

after_unfinished_move() {
  check "a return that cannot be finished is a failure" test "$(systemctl show --property=Result --value playdqmj1-resume.service)" = exit-code
  check "the server is not started" test "$(systemctl show --property=ActiveState --value playdqmj1-server.service)" != active
  check "no empty database is created" test -z "$(find "$state/" -name '*.sqlite*')"
  rm "$obstacle"
  systemctl daemon-reload
  systemctl start playdqmj1-resume.service playdqmj1-server.service
  check "the server runs on the former version" status_is "server: active $version, previous none"
  check "the server answers" server_answers
  check "the schema is the former one" schema_is 3
}

after_missing_copy() {
  check "the server runs on the version whose return is impossible" status_is \
    "server: active $next, previous $version"$'\n'"server: the activation of $next is not finished and waits for a choice: run playdqmj1-install --accept server to keep $next if it answers, or server <version> to replace it by a newer version; --rollback server fails, because $(sed -n 's/^copy=//p' /srv/playdqmj1/pending/server) is missing or damaged, and --restore <copy> returns to $version with another copy"
  check "this version runs on its own database" schema_is 99
  check "the return is not a failure" test "$(systemctl show --property=Result --value playdqmj1-resume.service)" = success
  check "the reason is in the journal" journal_says playdqmj1-resume.service "could not be prepared, the database is left as it is"
  check "an installation is refused" test "$(playdqmj1-install web 2> /dev/null || echo refused)" = refused
  check "the service is not stopped" active playdqmj1-server.service
  check "the service was not started twice" test "$(systemctl show --property=NRestarts --value playdqmj1-server.service)" = 0
  (sleep 5 && touch /srv/playdqmj1/data/answers) &
  follow "Interrupted activation"
  check "the version is kept" status_is "server: active $next, previous $version"
}

case "$1" in
  prepare-return)
    sqlite3 "$database" "CREATE TABLE before_the_cut(x); INSERT INTO before_the_cut VALUES(1)"
    begin_activation
    slow_decompression
    ;;
  after-return) after_return ;;
  prepare-unfinished-move) prepare_unfinished_move ;;
  after-unfinished-move) after_unfinished_move ;;
  prepare-missing-copy)
    begin_activation
    find /var/backups/playdqmj1 -name '*.zst' -delete
    ;;
  after-missing-copy) after_missing_copy ;;
esac
[ "$failures" -eq 0 ]
