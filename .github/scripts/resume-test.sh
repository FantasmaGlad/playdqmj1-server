#!/usr/bin/env bash
set -euo pipefail

scripts=$(dirname "$(realpath "$0")")

# shellcheck source-path=SCRIPTDIR source=install-bench.sh
source "$scripts/install-bench.sh"

create_failing_commands() {
  cat > "$work/bin/mv" <<'STUB'
#!/usr/bin/env bash
[ ! -e "$WORK/state/no-move" ] || [[ "$*" != *$(cat "$WORK/state/no-move")* ]] || exit 1
PATH=$REAL_PATH exec mv "$@"
STUB
  cat > "$work/bin/rm" <<'STUB'
#!/usr/bin/env bash
[ ! -e "$WORK/state/no-remove" ] || [[ "$*" != *$(cat "$WORK/state/no-remove")* ]] || exit 1
PATH=$REAL_PATH exec rm "$@"
STUB
  chmod +x "$work/bin/mv" "$work/bin/rm"
}

save_world() {
  mkdir "$work/saved"
  cp -a "$work"/{root,var,backups,state} "$work/saved/"
}

restore_world() {
  find "$work" -mindepth 1 -maxdepth 1 \( -name root -o -name var -o -name backups -o -name state -o -name 'playdqmj1-refused-*' \) \
    -exec rm -r {} +
  cp -a "$work"/saved/* "$work/"
}

cut_during_health_check() {
  local pid
  touch "$work/behaviour/$2/unhealthy"
  rm -f "$work/state/probed"
  PATH="$work/bin:$PATH" setsid "$work/playdqmj1-install" "$1" "$2" > "$work/first" 2>&1 &
  pid=$!
  wait_for "$work/root/pending/$1"
  if [ "$1" = server ]; then
    wait_for "$work/state/probed"
  else
    sleep 1
  fi
  kill -KILL -- "-$pid"
  wait "$pid" 2> /dev/null || true
  flock "$work/lock" true
  rm "$work/behaviour/$2/unhealthy"
}

power_off() {
  rm -f "$work/state/running"
  : > "$work/state/systemctl"
}

start_server() {
  PATH="$work/bin:$PATH" systemctl restart playdqmj1-server.service
}

power_on() {
  power_off
  run --resume
  asked=$(cut -d ' ' -f 1 "$work/state/systemctl" | paste -sd ' ')
  start_server || true
}

play() {
  sqlite3 "$work/var/playdqmj1.sqlite" "INSERT INTO log VALUES('player')"
}

world_is() {
  local found
  found="$(active server), running $(cat "$work/state/running" 2> /dev/null || echo nothing), schema $(rows schema_meta), log $(rows log)"
  [ "$found" = "$1" ] || { echo "found: $found" && return 1; }
}

pending_is() {
  [ "$(find "$work/root/pending" -type f -printf '%f ')" = "$1" ]
}

seconds_ago() {
  echo "$(($(date +%s) - $1))"
}

age_marker() {
  sed -i "s/^began=.*/began=$(seconds_ago "$1")/" "$work/root/pending/server"
}

date_writes() {
  touch --date="@$(seconds_ago "$1")" "$work/var/playdqmj1.sqlite-wal"
  touch --date="@$(seconds_ago "$2")" "$work/var/playdqmj1.sqlite"
}

check_power_cut() {
  restore_world
  cut_during_health_check server 2.0.0
  power_on
  holds "a power cut is undone before the server starts" world_is "server 1.0.0 none, running 1.0.0, schema 2, log 1.0.0 1.0.0"
  holds "the return at start succeeds" test "$status" = 0
  holds "the return at start asks only for the state of the service" test "$asked" = show
  holds "no activation is left" pending_is ""
  play
  accepts "a later installation after a power cut" "server 1.0.0 none web 1.0.0" web 1.0.0
  holds "the writes made since the power cut stay in the database" test "$(rows log)" = "1.0.0 1.0.0 player"
}

check_missing_copy() {
  restore_world
  cut_during_health_check server 2.0.0
  find "$work/backups" -type f -delete
  power_on
  holds "a return without its copy lets the server start on its own database" \
    world_is "server 2.0.0 1.0.0, running 2.0.0, schema 2 3, log 1.0.0 2.0.0 2.0.0"
  holds "a return without its copy is not a failure of the start" test "$status" = 0
  holds "the missing copy is written to the journal" says "could not be prepared, the database is left as it is"
  holds "the activation is kept for a choice" pending_is "server "
  power_on
  holds "the next start waits for the same choice" says "still waits for a choice"
  play
  refuses "an installation while a choice is awaited" "waits for a choice" web 1.0.0
  holds "the service runs while a choice is awaited" world_is "server 2.0.0 1.0.0, running 2.0.0, schema 2 3, log 1.0.0 2.0.0 2.0.0 2.0.0 player"
  run --rollback server
  holds "a rollback without its copy leaves the service running" \
    test "$status $(cat "$work/state/running") $(rows log)" = "1 2.0.0 1.0.0 2.0.0 2.0.0 2.0.0 player"
  touch "$work/behaviour/2.0.0/unhealthy"
  refuses "a version that does not answer is not kept" "does not answer as expected and is not kept" --accept server
  holds "the activation is still there" pending_is "server "
  rm "$work/behaviour/2.0.0/unhealthy"
  accepts "a version that answers is kept" "server 2.0.0 1.0.0" --accept server
  holds "its database is untouched" test "$(rows log)" = "1.0.0 2.0.0 2.0.0 2.0.0 player"
  holds "a version that is kept leaves no activation" pending_is ""
  refuses "nothing to keep" "no activation of server is interrupted" --accept server
}

damage_copy() {
  local copy
  copy=$(find "$work/backups" -type f)
  zstd --quiet --decompress "$copy" -o "$work/damaged"
  sqlite3 -cmd '.dbconfig defensive off' "$work/damaged" "CREATE TABLE pairs(first, second); CREATE INDEX sorted ON pairs(first);
    INSERT INTO pairs VALUES(1, 2); PRAGMA writable_schema=ON;
    UPDATE sqlite_schema SET sql='CREATE INDEX sorted ON pairs(second)' WHERE name = 'sorted'" > /dev/null
  zstd --quiet --force "$work/damaged" -o "$copy"
  rm "$work/damaged"
}

check_damaged_copy() {
  restore_world
  cut_during_health_check server 2.0.0
  damage_copy
  run web 1.0.0
  holds "a copy that fails its integrity check is not put in place" \
    world_is "server 2.0.0 1.0.0, running 2.0.0, schema 2 3, log 1.0.0 2.0.0"
  holds "the service is never stopped for such a copy" test "$status $(grep -c '^stop' "$work/state/systemctl")" = "1 0"
}

check_later_writes() {
  local command
  for command in "web 1.0.0" --resume; do
    restore_world
    cut_during_health_check server 2.0.0
    play
    age_marker 700
    [ "$command" != --resume ] || power_off
    # shellcheck disable=SC2086
    run $command
    holds "writes made long after the activation are not taken away by $command" test "$(active server) $(rows log)" = "server 2.0.0 1.0.0 1.0.0 2.0.0 player"
    holds "the reason is written to the journal by $command" says "a return would take these writes away"
  done
  start_server
  accepts "a rollback that is asked for returns to the former version" "server 1.0.0 none" --rollback server
  holds "the later writes are kept beside the database" \
    test "$(sqlite3 "$(kept_databases)" "SELECT COUNT(*) FROM log WHERE version = 'player'")" = 1
}

check_dates() {
  local name marker log main
  while IFS='|' read -r name marker log main; do
    restore_world
    cut_during_health_check server 2.0.0
    age_marker "$marker"
    date_writes "$log" "$main"
    power_off
    run --resume
    holds "$name leaves the choice" test "$status $(active server) $(sed -n 's/^blocked=//p' "$work/root/pending/server")" = "0 server 2.0.0 1.0.0 yes"
  done <<'DATES'
an activation dated in the future|-7200|0|0
writes dated before the activation|5|100|100
writes dated in the future|10|-300|-300
a late write of the journal alone|700|0|690
a late write of the database alone|700|690|0
DATES
  restore_world
  cut_during_health_check server 2.0.0
  age_marker 700
  date_writes 690 695
  power_on
  holds "writes of the activation alone are undone, however old" world_is "server 1.0.0 none, running 1.0.0, schema 2, log 1.0.0 1.0.0"
}

wait_for_a_choice() {
  restore_world
  cut_during_health_check server 2.0.0
  play
  age_marker 700
  power_on
}

check_choice() {
  local marker
  wait_for_a_choice
  marker=$(cat "$work/root/pending/server")
  refuses "a rollback of the site decides nothing for the server" "waits for a choice" --rollback web
  echo /current/server > "$work/state/no-remove"
  run --rollback server
  holds "a rollback that cannot begin leaves the activation as it was" test "$status $(cat "$work/root/pending/server")" = "1 $marker"
  holds "the refused version runs again after it" test "$(cat "$work/state/running")" = 2.0.0
  rm "$work/state/no-remove"
  power_on
  holds "the next start still waits for the choice" test "$(active server) $(rows log | grep -c player)" = "server 2.0.0 1.0.0 1"
  mkdir "$work/.playdqmj1-restore.left" "$work/root/releases/server/0.9.0"
  accepts "the version is kept after a rollback that failed" "server 2.0.0 1.0.0" --accept server
  holds "a version that is kept leaves no prepared copy" test ! -e "$work/.playdqmj1-restore.left"
  holds "a version that is kept removes the older releases" releases_are server "1.0.0 2.0.0"
  restore_world
  cut_during_health_check server 2.0.0
  age_marker 700
  play
  run --rollback web
  holds "a rollback of the site takes no late write of the server away" test "$status $(active server) $(rows log)" = "1 server 2.0.0 1.0.0 1.0.0 2.0.0 player"
}

lose_every_way_back() {
  wait_for_a_choice
  find "$work/backups" -type f -delete
  touch "$work/behaviour/2.0.0/unhealthy"
}

check_replacement() {
  local marker version
  lose_every_way_back
  marker=$(cat "$work/root/pending/server")
  refuses "a version that does not answer, without a copy, is not kept" "is not kept" --accept server
  run --rollback server
  holds "it has no way back" test "$status $(active server)" = "1 server 2.0.0 1.0.0"
  for version in "" 1.5.0 2.0.0; do
    # shellcheck disable=SC2086
    refuses "it is not replaced by ${version:-the latest version without its number}" "waits for a choice" server $version
  done
  refuses "a newer site does not replace it" "waits for a choice" web 3.0.0
  refuses "it is not replaced by a version that cannot be verified" "could not be downloaded" server 8.8.8
  holds "the activation still waits after these refusals" test "$(cat "$work/root/pending/server")" = "$marker"
  run --status
  holds "the status names the newer version" test "$(grep -c 'server <version> to replace it by a newer version' <<< "$output")" = 1
  accepts "it is replaced by a newer version" "server 3.0.0 2.0.0" server 3.0.0
  holds "the newer version runs on the database as it is" world_is "server 3.0.0 2.0.0, running 3.0.0, schema 2 3, log 1.0.0 2.0.0 player 2.0.0 3.0.0"
  holds "the replaced activation is forgotten" pending_is ""
  lose_every_way_back
  touch "$work/behaviour/3.0.0/broken"
  run server 3.0.0
  holds "a newer version that is refused gives the place back" test "$status $(active server) $(rows log | grep -c player)" = "1 server 2.0.0 1.0.0 1"
  rm "$work/behaviour/3.0.0/broken"
  accepts "the next newer version is accepted" "server 3.0.0 2.0.0" server 3.0.0
  rm "$work/behaviour/2.0.0/unhealthy"
}

check_two_databases() {
  local kept="$work/playdqmj1-refused-before"
  restore_world
  cut_during_health_check server 2.0.0
  mkdir "$kept"
  zstd --quiet --decompress "$(find "$work/backups" -type f)" -o "$kept/restored"
  sqlite3 "$kept/playdqmj1.sqlite" "CREATE TABLE log(version); INSERT INTO log VALUES('kept')"
  sed -i "s|^moving=.*|moving=$kept|" "$work/root/pending/server"
  echo "$work/playdqmj1-refused-2" > "$work/state/no-move"
  run web 1.0.0
  holds "a new move that cannot begin starts the refused version again" test "$status $(cat "$work/state/running")" = "1 2.0.0"
  rm "$work/state/no-move"
  power_on
  holds "a database already moved aside is never replaced" test "$(sqlite3 "$kept/playdqmj1.sqlite" 'SELECT version FROM log')" = kept
  holds "the return then uses another directory" world_is "server 1.0.0 none, running 1.0.0, schema 2, log 1.0.0 1.0.0"
}

check_unfinished_move() {
  restore_world
  cut_during_health_check server 2.0.0
  echo /restored > "$work/state/no-move"
  power_on
  holds "a database that is half moved is a failure of the start" test "$status" = 1
  holds "the server has no version to start and creates no database" \
    test "$(active server) $(cat "$work/state/running" 2> /dev/null || echo nothing) $(find "$work/var" -type f)" = "server none 1.0.0 nothing "
  refuses "a version whose database is half moved is not kept" "is not the active version and cannot be kept" --accept server
  rm "$work/state/no-move"
  power_on
  holds "the next start finishes the move" world_is "server 1.0.0 none, running 1.0.0, schema 2, log 1.0.0 1.0.0"
}

check_refused_move() {
  restore_world
  echo playdqmj1-refused- > "$work/state/no-move"
  touch "$work/behaviour/2.0.0/unhealthy"
  run server 2.0.0
  holds "a move that cannot begin starts the refused version again" world_is "server 2.0.0 1.0.0, running 2.0.0, schema 2 3, log 1.0.0 2.0.0 2.0.0"
  rm "$work/state/no-move" "$work/behaviour/2.0.0/unhealthy"
}

check_site_and_state() {
  restore_world
  cut_during_health_check web 1.1.0
  holds "the site is cut after its switch" test "$(active web)" = "web 1.1.0 1.0.0"
  run --resume
  holds "a service that runs is never undone under its feet" test "$status $(active web)" = "1 web 1.1.0 1.0.0"
  power_off
  echo activating > "$work/state/unit-state"
  run --resume
  holds "a service that is starting is not undone either" test "$status $(active web)" = "1 web 1.1.0 1.0.0"
  rm "$work/state/unit-state"
  power_on
  holds "the site returns before nginx starts" test "$status $(active web)" = "0 web 1.0.0 none"
  echo "former=../.." > "$work/root/pending/server"
  power_on
  holds "a file that does not describe an activation is a failure of the start" test "$status" = 1
}

create_failing_commands
publish server 1.0.0
publish web 1.0.0
publish server 2.0.0
publish web 1.1.0
publish web 3.0.0
publish server 1.5.0
publish server 3.0.0
echo 3 > "$work/behaviour/3.0.0/schema"
echo 3 > "$work/behaviour/2.0.0/schema"
run server 1.0.0
run web 1.0.0
save_world
check_power_cut
check_missing_copy
check_damaged_copy
check_later_writes
check_dates
check_choice
check_replacement
check_two_databases
check_unfinished_move
check_refused_move
check_site_and_state
[ "$failures" -eq 0 ]
