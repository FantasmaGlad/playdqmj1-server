#!/usr/bin/env bash
set -euo pipefail

# shellcheck source-path=SCRIPTDIR source=interruption-bench.sh
source "$(dirname "$(realpath "$0")")/interruption-bench.sh"

check_power_cut() {
  restore_world
  cut_during_health_check server 2.0.0
  power_on
  holds "a power cut is undone before the server starts" world_is "server 1.0.0 none, running 1.0.0, schema 2, log 1.0.0 1.0.0"
  holds "the return at start succeeds" test "$status" = 0
  holds "the return at start asks only for the state of the service" test "$(cat "$work/state/asked")" = show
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
a write just after the ten minutes|900|298|298
a late write of the journal alone|700|0|690
a late write of the database alone|700|690|0
DATES
  restore_world
  cut_during_health_check server 2.0.0
  age_marker 900
  date_writes 302 895
  power_on
  holds "writes of the activation alone are undone, however old" world_is "server 1.0.0 none, running 1.0.0, schema 2, log 1.0.0 1.0.0"
}

check_slow_backup() {
  restore_world
  # shellcheck disable=SC2016
  printf '#!/usr/bin/env bash\nset -euo pipefail\n"$WORK/playdqmj1-backup"\nsleep 2\ndate +%%s > "$WORK/state/saved-at"\n' > "$work/slow-backup"
  chmod +x "$work/slow-backup"
  cp "$work/playdqmj1-install" "$work/complete"
  adapt "$work/playdqmj1-install" BACKUP="$work/slow-backup"
  cut_during_health_check server 2.0.0
  holds "an activation is dated once its copy is made" \
    test "$(sed -n 's/^began=//p' "$work/root/pending/server")" -ge "$(cat "$work/state/saved-at")"
  mv "$work/complete" "$work/playdqmj1-install"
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

check_power_cut
check_missing_copy
check_damaged_copy
check_later_writes
check_dates
check_slow_backup
check_two_databases
check_unfinished_move
check_refused_move
check_site_and_state
[ "$failures" -eq 0 ]
