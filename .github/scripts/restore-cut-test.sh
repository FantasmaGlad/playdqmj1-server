#!/usr/bin/env bash
set -euo pipefail

# shellcheck source-path=SCRIPTDIR source=interruption-bench.sh
source "$(dirname "$(realpath "$0")")/interruption-bench.sh"

cut_before_first_change() {
  echo /current/server > "$work/state/kill-before-removal"
  run "$@"
  rm "$work/state/kill-before-removal"
}

stop_halfway() {
  echo /restored > "$work/state/no-move"
  run "$@"
  rm "$work/state/no-move"
}

check_lost_copy() {
  local asked="$work/asked.sqlite.zst"
  begin
  cp "$(newest_copy)" "$asked"
  stop_halfway --restore "$asked"
  rm "$asked"
  sqlite3 "$work/var/playdqmj1.sqlite" "CREATE TABLE stray(version)"
  power_on
  holds "a restoration is finished without its copy, whatever took the place of the database" \
    world_is "server 1.0.0 none, running 1.0.0, schema 2, log 1.0.0 1.0.0"
  holds "what took its place is kept" test "$(sqlite3 "$work"/playdqmj1-replaced-*/later.*/playdqmj1.sqlite "SELECT name FROM sqlite_master")" = stray
  holds "the replaced database is whole" \
    test "$(sqlite3 "$(kept_databases replaced)" "SELECT COUNT(*) FROM log WHERE version = 'player'")" = 1
  begin
  cp "$(newest_copy)" "$asked"
  echo /var/playdqmj1.sqlite > "$work/state/no-move"
  run --restore "$asked"
  rm "$work/state/no-move" "$asked"
  power_on
  holds "a restoration that is cut before its first move is finished without its copy" \
    world_is "server 1.0.0 none, running 1.0.0, schema 2, log 1.0.0 1.0.0"
}

check_lost_directory() {
  local marker original="$work/original.sqlite.zst"
  wait_for_a_choice
  marker=$(cat "$work/root/pending/server")
  cp "$(newest_copy)" "$original"
  cut_before_first_change --restore "$original"
  run --status
  holds "the status of a cut restoration names the choice" \
    test "$(grep -c 'waits for a choice' <<< "$output") $(grep -c 'is not finished: unless a run' <<< "$output")" = "1 0"
  rm -r "$work"/playdqmj1-refused-*
  power_on
  holds "a restoration that did not begin leaves the choice, even when its directory is removed" \
    test "$(active server) $(cat "$work/state/running") $(cat "$work/root/pending/server")" = "server 2.0.0 1.0.0 2.0.0 $marker"
  restore_world
  cut_during_health_check server 2.0.0
  cut_before_first_change web 1.0.0
  rm -r "$work"/playdqmj1-refused-*
  power_on
  holds "a return that did not begin is done, even when its directory is removed" \
    world_is "server 1.0.0 none, running 1.0.0, schema 2, log 1.0.0 1.0.0"
  restore_world
  cut_during_health_check server 2.0.0
  cut_before_first_change web 1.0.0
  power_on
  holds "a return that is done again leaves no copy that is not used" \
    test "$(find "$work" -maxdepth 1 -name 'playdqmj1-re*-*' | wc -l) $(find "$work"/playdqmj1-refused-* -name restored | wc -l)" = "1 0"
  restore_world
  cut_during_health_check server 2.0.0
  cut_before_first_change web 1.0.0
  rm "$work"/playdqmj1-refused-*/restored
  power_on
  holds "a return that did not begin is done, even when its prepared copy is removed" \
    world_is "server 1.0.0 none, running 1.0.0, schema 2, log 1.0.0 1.0.0"
  begin
  cut_before_first_change --restore "$(newest_copy)"
  rm -r "$work"/playdqmj1-replaced-*
  power_on
  holds "a restoration of an active version that did not begin is not said to be done" \
    test "$(rows log) $(grep -c 'did not begin' "$work/state/journal") $(grep -c 'is restored from' "$work/state/journal")" = "1.0.0 player 1.0.0 1 0"
  begin
  stop_halfway --restore "$(newest_copy)"
  rm "$work"/playdqmj1-replaced-*/restored
  power_on
  holds "a restoration whose prepared copy is removed uses its copy again" \
    world_is "server 1.0.0 none, running 1.0.0, schema 2, log 1.0.0 1.0.0"
}

check_moved_database() {
  begin
  sqlite3 "$work/var/playdqmj1.sqlite" "CREATE TABLE more(bytes); INSERT INTO more SELECT randomblob(4000) FROM generate_series(1, 200); PRAGMA wal_checkpoint(TRUNCATE)" > /dev/null
  "$work/playdqmj1-backup" > /dev/null
  cp "$work/playdqmj1-install" "$work/complete"
  adapt "$work/playdqmj1-install" MAX_DATABASE_BYTES=4096
  stop_halfway --restore "$(newest_copy)"
  rm "$work"/playdqmj1-replaced-*/restored
  power_on
  holds "the size that a copy may have is that of the database already moved" \
    test "$(active server) $(sqlite3 "$work/var/playdqmj1.sqlite" 'SELECT COUNT(*) FROM more')" = "server 1.0.0 none 200"
  mv "$work/complete" "$work/playdqmj1-install"
  begin
  stop_halfway --restore "$(newest_copy)"
  echo stray > "$work/var/playdqmj1.sqlite-journal"
  power_on
  holds "a journal that appears after the move never joins the replaced database" \
    test "$(cat "$work"/playdqmj1-replaced-*/later.*/playdqmj1.sqlite-journal) $(find "$work"/playdqmj1-replaced-* -maxdepth 1 -name '*-journal' | wc -l)" = "stray 0"
  holds "the restoration is finished all the same" world_is "server 1.0.0 none, running 1.0.0, schema 2, log 1.0.0 1.0.0"
}

check_restoration_of_a_replacement() {
  local original="$work/original.sqlite.zst"
  wait_for_a_choice
  cp "$(newest_copy)" "$original"
  find "$work/backups" -type f -delete
  touch "$work/behaviour/2.0.0/unhealthy"
  echo 4 > "$work/behaviour/3.0.0/schema"
  cut_during_health_check server 3.0.0
  find "$work/backups" -type f -delete
  power_on
  holds "a replacement waits for a choice of its own" \
    test "$(grep -c '^blocked=yes$\|^replaced=1.0.0,' "$work/root/pending/server")" = 2
  zstd --quiet --decompress "$original" -o "$work/middle"
  sqlite3 "$work/middle" "INSERT INTO schema_meta VALUES(3)"
  zstd --quiet --force "$work/middle" -o "$work/middle.sqlite.zst"
  rm "$work/middle"
  run --restore "$work/middle.sqlite.zst"
  holds "the activation that was replaced waits again, without the copy that was asked for" \
    test "$(active server) $(grep -c '^asked=$' "$work/root/pending/server") $(grep -cF "$work/middle.sqlite.zst" "$work/root/pending/server")" = "server 2.0.0 1.0.0 1 0"
  rm "$work/behaviour/2.0.0/unhealthy"
  echo 3 > "$work/behaviour/3.0.0/schema"
}

check_lost_copy
check_lost_directory
check_moved_database
check_restoration_of_a_replacement
[ "$failures" -eq 0 ]
