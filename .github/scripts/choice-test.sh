#!/usr/bin/env bash
set -euo pipefail

# shellcheck source-path=SCRIPTDIR source=interruption-bench.sh
source "$(dirname "$(realpath "$0")")/interruption-bench.sh"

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
  : > "$work/state/journal"
  run --status
  holds "the status names the newer version" test "$(grep -c 'server <version> to replace it by a newer version' <<< "$output")" = 1
  accepts "it is replaced by a newer version" "server 3.0.0 2.0.0" server 3.0.0
  holds "the newer version runs on the database as it is" world_is "server 3.0.0 2.0.0, running 3.0.0, schema 2 3, log 1.0.0 2.0.0 player 2.0.0 3.0.0"
  holds "the replaced activation is forgotten" pending_is ""
  lose_every_way_back
  marker=$(cat "$work/root/pending/server")
  touch "$work/behaviour/3.0.0/broken"
  run server 3.0.0
  holds "a newer version that is refused gives the place back" test "$status $(active server) $(rows log | grep -c player)" = "1 server 2.0.0 1.0.0 1"
  holds "the choice waits again, as it was" test "$(cat "$work/root/pending/server")" = "$marker"
  holds "the journal says so" says "server 3.0.0 was refused, the activation of 2.0.0 waits for the same choice as before"
  rm "$work/behaviour/3.0.0/broken"
  accepts "the next newer version is accepted" "server 3.0.0 2.0.0" server 3.0.0
  rm "$work/behaviour/2.0.0/unhealthy"
}

check_cut_replacement() {
  local marker
  lose_every_way_back
  marker=$(cat "$work/root/pending/server")
  echo 4 > "$work/behaviour/3.0.0/schema"
  cut_during_health_check server 3.0.0
  holds "a replacement that migrates is cut after its switch" test "$(active server) $(rows schema_meta)" = "server 3.0.0 2.0.0 2 3 4"
  power_on
  holds "its cut gives back the choice and the database of before" \
    test "$(active server) $(rows schema_meta) $(cat "$work/root/pending/server")" = "server 2.0.0 1.0.0 2 3 $marker"
  echo 3 > "$work/behaviour/3.0.0/schema"
  cut_during_health_check server 3.0.0
  holds "a replacement is cut after its switch" test "$(active server)" = "server 3.0.0 2.0.0"
  power_on
  holds "a replacement that is cut leaves the choice as it was" test "$status $(active server) $(cat "$work/root/pending/server")" = "0 server 2.0.0 1.0.0 $marker"
  cut_during_health_check server 3.0.0
  run --rollback server
  holds "a rollback of a cut replacement goes no further" test "$status $(active server) $(cat "$work/root/pending/server")" = "0 server 2.0.0 1.0.0 $marker"
  cut_during_health_check server 3.0.0
  accepts "a cut replacement is resumed by its number" "server 3.0.0 2.0.0" server 3.0.0
  rm "$work/behaviour/2.0.0/unhealthy"
}

check_usable_copy() {
  local marker
  wait_for_a_choice
  marker=$(cat "$work/root/pending/server")
  refuses "a version whose return is possible is not replaced" "whose return is not known to be impossible (copy sound)" server 3.0.0
  holds "the refusal names the two ways out and no other" \
    test "$(grep -c -- '--accept server to keep 2.0.0 if it answers, or --rollback server to return to 1.0.0$' <<< "$output") $(grep -c 'to replace it' <<< "$output")" = "1 0"
  run --status
  holds "the status offers no replacement either" test "$(grep -c 'waits for a choice' <<< "$output") $(grep -c 'to replace it' <<< "$output")" = "1 0"
  holds "nothing is left of the check of the copy" nothing_is_prepared
  holds "the activation is untouched" test "$(cat "$work/root/pending/server")" = "$marker"
  damage_copy
  run --status
  holds "a damaged copy is seen when the command runs" test "$(grep -c 'server <version> to replace it by a newer version; --rollback server fails' <<< "$output")" = 1
  accepts "a version whose copy is damaged is replaced" "server 3.0.0 2.0.0" server 3.0.0
  wait_for_a_choice
  sqlite3 "$work/larger" "CREATE TABLE more(bytes); INSERT INTO more SELECT randomblob(4000) FROM generate_series(1, 200)"
  zstd --quiet --force "$work/larger" -o "$(find "$work/backups" -type f)"
  cp "$work/playdqmj1-install" "$work/complete"
  adapt "$work/playdqmj1-install" MAX_DATABASE_BYTES=4096
  run --status
  holds "a copy that is too large is seen as unusable" test "$(grep -c -- '--rollback server fails' <<< "$output")" = 1
  mv "$work/complete" "$work/playdqmj1-install"
  wait_for_a_choice
  accepts "the rollback that is offered works" "server 1.0.0 none" --rollback server
}

check_unchecked_copy() {
  local cause marker
  for cause in no-room no-directory; do
    wait_for_a_choice
    marker=$(cat "$work/root/pending/server")
    touch "$work/state/$cause"
    refuses "a version is not replaced while its copy cannot be checked ($cause)" "whose return is not known to be impossible (copy unchecked)" server 3.0.0
    run --status
    holds "the status says what the check needs" \
      test "$(grep -c 'could not be checked, which needs room for the whole database' <<< "$output") $(grep -c 'missing or damaged\|to replace it' <<< "$output")" = "1 0"
    run --rollback server
    holds "a rollback without room changes nothing" \
      test "$status $(cat "$work/state/running") $(cat "$work/root/pending/server")" = "1 2.0.0 $marker"
    rm "$work/state/$cause"
    accepts "it succeeds once there is room ($cause)" "server 1.0.0 none" --rollback server
  done
}

check_interrupted_status() {
  local signal pid
  wait_for_a_choice
  cat > "$work/bin/sqlite3" <<'STUB'
#!/usr/bin/env bash
if [[ "$*" == *immutable* ]]; then
  touch "$WORK/state/checking"
  if [ -e "$WORK/state/cut-short" ]; then
    rm -r "$WORK"/.playdqmj1-restore.*
  else
    sleep 5
  fi
fi
PATH=$REAL_PATH exec sqlite3 "$@"
STUB
  chmod +x "$work/bin/sqlite3"
  for signal in TERM HUP; do
    rm -f "$work/state/checking"
    PATH="$work/bin:$PATH" setsid "$work/playdqmj1-install" --status > "$work/first" 2>&1 &
    pid=$!
    wait_for "$work/state/checking"
    holds "the status checks the copy on the disk" test -n "$(find "$work" -maxdepth 1 -name '.playdqmj1-restore.*')"
    kill -"$signal" -- "-$pid"
    wait "$pid" 2> /dev/null || true
    sleep 0.5
    holds "a status that is interrupted leaves no copy of the database ($signal)" nothing_is_prepared
  done
  touch "$work/state/cut-short"
  run --status
  holds "a check that another command cuts short does not call the copy damaged" \
    test "$(grep -c 'could not be checked' <<< "$output") $(grep -c 'missing or damaged' <<< "$output")" = "1 0"
  rm "$work/bin/sqlite3" "$work/state/cut-short"
}

check_ordinary_user() {
  wait_for_a_choice
  echo 1000 > "$work/state/user"
  run --status
  holds "an account that cannot read the copy is told to ask root" \
    test "$status $(grep -c 'run playdqmj1-install --status as root' <<< "$output") $(grep -c -- '--accept\|missing or damaged' <<< "$output")" = "0 1 0"
  rm "$work/state/user"
}

check_unblocked() {
  local command
  restore_world
  cut_during_health_check server 2.0.0
  run --status
  holds "an interrupted activation that waits for no choice offers none" test "$(grep -c -- '--accept\|--rollback\|<version>' <<< "$output")" = 0
  accepts "it is undone before a newer version is installed" "server 3.0.0 1.0.0" server 3.0.0
  restore_world
  cut_during_health_check server 2.0.0
  find "$work/backups" -type f -delete
  refuses "a newer version does not replace it before the choice is known" "its return waits for a choice" server 3.0.0
  for command in no-stop no-move; do
    restore_world
    cut_during_health_check server 2.0.0
    echo playdqmj1-refused- > "$work/state/$command"
    run web 1.0.0
    holds "a return stopped by $command names no choice" \
      test "$status $(grep -c 'tries this return again first' <<< "$output") $(grep -c -- '--accept\|<version>' <<< "$output")" = "1 1 0"
    rm "$work/state/$command"
    accepts "the next command finishes it once the cause is gone ($command)" "server 1.0.0 none" web 1.0.0
  done
}

check_other_active_version() {
  restore_world
  cut_during_health_check server 2.0.0
  find "$work/backups" -type f -delete
  ln -sfn "$work/root/releases/server/1.0.0" "$work/root/current/server"
  run web 1.0.0
  refuses "only the version that is active is replaced" "waits for a choice" server 3.0.0
}

check_resume_unit() {
  wait_for_a_choice
  touch "$work/state/not-enabled"
  accepts "a version is kept while the return at start is not enabled" "server 2.0.0 1.0.0" --accept server
  rm "$work/state/not-enabled"
}

check_choice
check_replacement
check_cut_replacement
check_usable_copy
check_unchecked_copy
check_interrupted_status
check_ordinary_user
check_unblocked
check_other_active_version
check_resume_unit
[ "$failures" -eq 0 ]
