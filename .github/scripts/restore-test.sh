#!/usr/bin/env bash
set -euo pipefail

# shellcheck source-path=SCRIPTDIR source=interruption-bench.sh
source "$(dirname "$(realpath "$0")")/interruption-bench.sh"

paste_guide() {
  status=0
  output=$("$scripts/guide-commands.sh" Backups | sed "s|/var/backups/playdqmj1|$work/backups|" \
    | PATH="$work/bin:$work:$PATH" bash --norc 2>&1) || status=$?
}

compress_as_copy() {
  zstd --quiet --force "$1" -o "$(newest_copy)"
  rm "$1"
}

truncate_copy() {
  sqlite3 "$work/large" "CREATE TABLE players(name); INSERT INTO players SELECT randomblob(2000) FROM generate_series(1, 2000)"
  compress_as_copy "$work/large"
  truncate -s 1000000 "$(newest_copy)"
}

remove_copies() {
  find "$work/backups" -type f -delete
}

compress_nothing() {
  : > "$work/nothing"
  compress_as_copy "$work/nothing"
}

compress_another_database() {
  sqlite3 "$work/another" "CREATE TABLE players(name)"
  compress_as_copy "$work/another"
}

compress_newer_schema() {
  zstd --quiet --decompress "$(newest_copy)" -o "$work/newer"
  sqlite3 "$work/newer" "INSERT INTO schema_meta VALUES(3)"
  compress_as_copy "$work/newer"
}

fill_disk() {
  touch "$work/state/no-room"
}

refuse_directory() {
  touch "$work/state/no-directory"
}

check_unusable_copies() {
  local name prepare expected
  while IFS='|' read -r name prepare expected; do
    begin
    "$prepare"
    paste_guide
    holds "a restoration is refused with $name" test "$status $(grep -cF -- "$expected" <<< "$output")" = "1 1"
    holds "the server keeps its database" world_is "server 1.0.0 none, running 1.0.0, schema 2, log 1.0.0 player"
    holds "the server is neither stopped nor started" test -z "$(grep -E '^(stop|restart)' "$work/state/systemctl")"
    holds "nothing is prepared or moved aside" test -z "$(find "$work" -maxdepth 1 \( -name '.playdqmj1-restore.*' -o -name 'playdqmj1-replaced-*' \))"
    holds "no activation is left" pending_is ""
  done <<'COPIES'
a truncated copy|truncate_copy|could not be prepared, the database is left as it is
no copy|remove_copies|"" is not the absolute path of a copy
a copy that fails its integrity check|damage_copy|could not be prepared, the database is left as it is
an empty copy|compress_nothing|is not a copy of the database of the server
a copy of another database|compress_another_database|is not a copy of the database of the server
a copy of a newer schema|compress_newer_schema|has schema 3, newer than the schema 2 that server 1.0.0 reads
a full disk|fill_disk|has no room for the whole database
a disk that takes no directory|refuse_directory|has no room for the whole database
COPIES
}

check_restoration() {
  begin
  chown -R 65534:65534 "$work/var"
  paste_guide
  holds "the newest copy is restored" test "$status" = 0
  holds "the server runs on it" world_is "server 1.0.0 none, running 1.0.0, schema 2, log 1.0.0 1.0.0"
  holds "the server is stopped once, then started" \
    test "$(grep -E '^(stop|restart)' "$work/state/systemctl" | cut -d ' ' -f 1 | paste -sd ' ')" = "stop restart"
  holds "the replaced database and its later writes are kept" \
    test "$(sqlite3 "$(kept_databases replaced)" "SELECT COUNT(*) FROM log WHERE version = 'player'")" = 1
  holds "their place is written to the journal" says "the replaced database and its later writes are moved to $work/playdqmj1-replaced-"
  holds "the database belongs to the service" test "$(stat -c '%u %g %a' "$work/var/playdqmj1.sqlite")" = "65534 65534 600"
  holds "no activation is left" pending_is ""
  begin
  touch "$work/behaviour/1.0.0/unhealthy"
  run --restore "$(newest_copy)"
  holds "a server that does not answer afterwards is a failure" test "$status $(grep -c 'does not answer: act by hand' <<< "$output")" = "1 1"
  rm "$work/behaviour/1.0.0/unhealthy"
}

check_return_to_the_replaced_database() {
  begin
  run --restore "$(newest_copy)"
  sqlite3 "$(kept_databases replaced)" "VACUUM INTO '$work/undone'"
  zstd --quiet "$work/undone"
  accepts "the replaced database is a copy like another" "server 1.0.0 none" --restore "$work/undone.zst"
  holds "its later writes are back" world_is "server 1.0.0 none, running 1.0.0, schema 2, log 1.0.0 player 1.0.0"
}

check_large_copy() {
  local size grown
  begin
  size=$(zstd --quiet --decompress --stdout "$(newest_copy)" | wc -c)
  cp "$work/playdqmj1-install" "$work/complete"
  adapt "$work/playdqmj1-install" MAX_DATABASE_BYTES="$((size - 1))"
  rm "$work"/var/playdqmj1.sqlite*
  refuses "a copy larger than any database of the server" "holds more than $((size - 1)) bytes" --restore "$(newest_copy)"
  cp -a "$work"/saved/var/* "$work/var/"
  play
  holds "the server keeps its database after it" world_is "server 1.0.0 none, running 1.0.0, schema 2, log 1.0.0 player"
  holds "nothing is left of the large copy" nothing_is_prepared
  adapt "$work/playdqmj1-install" MAX_DATABASE_BYTES="$size"
  rm "$work"/var/playdqmj1.sqlite*
  accepts "a copy of the largest size is restored" "server 1.0.0 none" --restore "$(newest_copy)"
  adapt "$work/playdqmj1-install" MAX_DATABASE_BYTES=4096
  restore_world
  sqlite3 "$work/var/playdqmj1.sqlite" "CREATE TABLE more(bytes); INSERT INTO more SELECT randomblob(4000) FROM generate_series(1, 200); PRAGMA wal_checkpoint(TRUNCATE)" > /dev/null
  grown=$(stat --format=%s "$work/var/playdqmj1.sqlite")
  touch "$work/behaviour/2.0.0/unhealthy"
  run server 2.0.0
  rm "$work/behaviour/2.0.0/unhealthy"
  holds "a database that outgrew the limit is returned after a refused version" \
    test "$status $(active server) $(rows schema_meta) $(rows log)" = "1 server 1.0.0 none 2 1.0.0 1.0.0"
  sqlite3 "$work/larger" "CREATE TABLE more(bytes); INSERT INTO more SELECT randomblob(4000) FROM generate_series(1, 400)"
  compress_as_copy "$work/larger"
  refuses "a copy larger than such a database is still refused" "holds more than $(stat --format=%s "$work/var/playdqmj1.sqlite") bytes" --restore "$(newest_copy)"
  holds "the database that outgrew the limit is untouched" test "$(stat --format=%s "$work/var/playdqmj1.sqlite")" -ge "$((grown - 8192))"
  mv "$work/complete" "$work/playdqmj1-install"
}

fill_database() {
  sqlite3 -cmd '.dbconfig no_ckpt_on_close on' "$work/var/playdqmj1.sqlite" "PRAGMA wal_autocheckpoint=0;
    CREATE TABLE more(bytes); INSERT INTO more SELECT randomblob(4000) FROM generate_series(1, $1)" > /dev/null
}

size_of() {
  stat --dereference --format=%s "$1"
}

check_measure_of_the_current_database() {
  local database="$work/var/playdqmj1.sqlite" shrink="$work/behaviour/2.0.0/after-start" large="$work/large.sqlite.zst"
  cp "$work/playdqmj1-install" "$work/complete"
  adapt "$work/playdqmj1-install" MAX_DATABASE_BYTES=4096
  begin
  fill_database 200
  "$work/playdqmj1-backup" > /dev/null
  cp "$(newest_copy)" "$large"
  holds "most of the database is in its journal" test "$(size_of "$database")" -lt 100000 -a "$(size_of "$database-wal")" -gt 800000
  accepts "the journal of the database counts in the size that a copy may have" "server 1.0.0 none" --restore "$large"
  restore_world
  cp "$large" "$work/backups/"
  mv "$database" "$work/elsewhere.sqlite"
  rm -f "$database"-*
  ln -s "$work/elsewhere.sqlite" "$database"
  refuses "a copy is not measured by the link to a small database" "holds more than" --restore "$large"
  fill_database 250
  sqlite3 "$database" "PRAGMA wal_checkpoint(TRUNCATE)" > /dev/null
  holds "the database is behind a link" test -L "$database" -a ! -s "$database-wal"
  accepts "the size of a database behind a link is that of its file" "server 1.0.0 none" --restore "$large"
  restore_world
  rm "$work/elsewhere.sqlite"
  fill_database 200
  # shellcheck disable=SC2016
  printf '#!/bin/sh\nsqlite3 "$WORK/var/playdqmj1.sqlite" "DROP TABLE more; VACUUM; PRAGMA wal_checkpoint(TRUNCATE)" > /dev/null\n' > "$shrink"
  chmod +x "$shrink"
  touch "$work/behaviour/2.0.0/unhealthy"
  run server 2.0.0
  rm "$shrink" "$work/behaviour/2.0.0/unhealthy"
  holds "a database that the refused version has shrunk is returned from its larger copy" \
    test "$status $(active server) $(rows schema_meta) $(sqlite3 "$database" 'SELECT COUNT(*) FROM more')" = "1 server 1.0.0 none 2 200"
  mv "$work/complete" "$work/playdqmj1-install"
}

check_other_file_system() {
  local shared
  shared="/dev/shm/playdqmj1-restore-$$.sqlite"
  begin
  cp "$work/playdqmj1-install" "$work/complete"
  adapt "$work/playdqmj1-install" DATABASE="$shared"
  sqlite3 "$shared" "CREATE TABLE log(version)"
  refuses "a restoration on a file system of its own" "/dev/shm is a file system of its own" --restore "$(newest_copy)"
  holds "the server is not stopped for it" test -z "$(grep '^stop' "$work/state/systemctl")"
  rm "$shared"
  mv "$work/complete" "$work/playdqmj1-install"
}

check_lost_databases() {
  local name
  for name in damaged empty absent; do
    begin
    power_off
    rm "$work"/var/playdqmj1.sqlite*
    case "$name" in
      damaged) head -c 8192 /dev/urandom > "$work/var/playdqmj1.sqlite" ;;
      empty) : > "$work/var/playdqmj1.sqlite" ;;
    esac
    accepts "a database that is $name is replaced" "server 1.0.0 none" --restore "$(newest_copy)"
    holds "the server runs on the copy ($name)" world_is "server 1.0.0 none, running 1.0.0, schema 2, log 1.0.0 1.0.0"
  done
  begin
  power_off
  rm "$work"/var/playdqmj1.sqlite*
  head -c 8192 /dev/urandom > "$work/var/playdqmj1.sqlite"
  echo /restored > "$work/state/no-move"
  run --restore "$(newest_copy)"
  rm "$work/state/no-move"
  power_on
  holds "the replacement of a damaged database is finished at the next start" \
    world_is "server 1.0.0 none, running 1.0.0, schema 2, log 1.0.0 1.0.0"
  begin
  cp "$(newest_copy)" "$work/older.sqlite.zst"
  compress_newer_schema
  power_off
  rm "$work"/var/playdqmj1.sqlite*
  run --restore "$(newest_copy)"
  holds "a copy that is newer than the server takes the place of a lost database" test "$status $(rows schema_meta)" = "1 2 3"
  accepts "a second restoration corrects it" "server 1.0.0 none" --restore "$work/older.sqlite.zst"
  holds "the server runs on the second copy" world_is "server 1.0.0 none, running 1.0.0, schema 2, log 1.0.0 1.0.0"
}

check_arguments() {
  begin
  refuses "a restoration without copy" "Usage:" --restore
  refuses "a restoration of two copies" "Usage:" --restore "$(newest_copy)" "$(newest_copy)"
  refuses "a copy given by a relative path" "is not the absolute path of a copy" --restore backups/copy.zst
  refuses "a copy whose name cannot be recorded" "is not the absolute path of a copy" --restore "$(newest_copy)"$'\nblocked=yes'
  ln -s "$(newest_copy)" "$work/link.zst"
  refuses "a copy given by a symbolic link" "is a symbolic link" --restore "$work/link.zst"
  rm "$work/root/current/server"
  refuses "a restoration before any installation" "no version of server is active" --restore "$(newest_copy)"
}

check_cut_during_the_start() {
  begin
  cut_during_health_check server 1.0.0 --restore "$(newest_copy)"
  power_on
  holds "a restoration that is cut while the server starts is finished" \
    world_is "server 1.0.0 none, running 1.0.0, schema 2, log 1.0.0 1.0.0 1.0.0"
  holds "the journal does not deny it" test "$(grep -c 'did not begin' "$work/state/journal")" = 0
  holds "it says that the database is restored" says "the database is restored from $(newest_copy)"
}

check_restoration_that_did_not_begin() {
  begin
  touch "$work/state/no-stop"
  run --restore "$(newest_copy)"
  holds "a server that does not stop keeps its database" \
    test "$status $(rows log) $(find "$work/root/pending" -type f)" = "1 1.0.0 player "
  holds "nothing is left of the copy" nothing_is_prepared
  begin
  echo /current/server > "$work/state/no-remove"
  run --restore "$(newest_copy)"
  holds "a restoration that cannot begin starts the server again on its database" \
    test "$status $(active server) $(cat "$work/state/running") $(rows log)" = "1 server 1.0.0 none 1.0.0 1.0.0 player 1.0.0"
  holds "it leaves no activation" pending_is ""
  holds "it leaves no copy" nothing_is_left_aside
  begin
  mkdir "$work/playdqmj1-replaced-cut" "$work/playdqmj1-refused-kept"
  touch "$work/playdqmj1-replaced-cut/restored" "$work"/playdqmj1-refused-kept/{restored,playdqmj1.sqlite}
  run --status
  power_on
  holds "a copy that no activation names is removed, a database that was moved is not" \
    test "$(find "$work" -maxdepth 1 -name 'playdqmj1-re*-*' -printf '%f ')" = "playdqmj1-refused-kept "
  begin
  echo /current/server > "$work/state/kill-before-removal"
  run --restore "$(newest_copy)"
  rm "$work/state/kill-before-removal"
  power_on
  holds "a restoration that is cut before its first change keeps the database" \
    world_is "server 1.0.0 none, running 1.0.0, schema 2, log 1.0.0 player 1.0.0"
  holds "the journal says that it did not begin" says "did not begin, the database is kept"
  holds "the next start leaves no activation" pending_is ""
  holds "it leaves no copy either" nothing_is_left_aside
}

check_unfinished_restoration() {
  begin
  echo /restored > "$work/state/no-move"
  run --restore "$(newest_copy)"
  holds "a restoration that stops halfway is a failure" test "$status $(grep -c 'rollback or start finishes it first' <<< "$output")" = "1 1"
  run --status
  holds "the status names it" test "$(grep -c "the restoration from $(newest_copy) is not finished" <<< "$output")" = 1
  power_on
  holds "the server never starts without its database" \
    test "$status $(active server) $(cat "$work/state/running" 2> /dev/null || echo nothing) $(find "$work/var" -type f)" = "1 server none none nothing "
  rm "$work/state/no-move"
  power_on
  holds "the next start finishes it" world_is "server 1.0.0 none, running 1.0.0, schema 2, log 1.0.0 1.0.0"
  holds "no activation is left after it" pending_is ""
  begin
  sqlite3 -cmd '.dbconfig no_ckpt_on_close on' "$work/var/playdqmj1.sqlite" "INSERT INTO log VALUES('player')" > /dev/null
  echo /restored > "$work/state/no-move"
  run --restore "$(newest_copy)"
  rm "$work/state/no-move"
  touch "$work/var/playdqmj1.sqlite-wal"
  holds "a program that reads the database halfway leaves a file of the same name" test -s "$(kept_databases replaced)-wal"
  power_on
  holds "the restoration is finished with the copy all the same" world_is "server 1.0.0 none, running 1.0.0, schema 2, log 1.0.0 1.0.0"
  holds "the stray file is kept apart" test -e "$(dirname "$(kept_databases replaced)")"/later.*/playdqmj1.sqlite-wal
  holds "nothing that was moved aside is replaced" \
    test "$(sqlite3 "$(kept_databases replaced)" "SELECT COUNT(*) FROM log WHERE version = 'player'")" = 2
}

check_interrupted_activation() {
  local older="$work/older.sqlite.zst" marker
  begin
  cp "$(newest_copy)" "$older"
  cut_during_health_check server 2.0.0
  accepts "an interrupted activation is undone before a restoration" "server 1.0.0 none" --restore "$older"
  holds "the server then runs on the copy that is given" world_is "server 1.0.0 none, running 1.0.0, schema 2, log 1.0.0 1.0.0"
  wait_for_a_choice
  find "$work/backups" -type f -delete
  touch "$work/behaviour/2.0.0/unhealthy"
  marker=$(cat "$work/root/pending/server")
  run --status
  holds "the status offers another copy when that of the return is lost" test "$(grep -c -- '--restore <copy> returns to 1.0.0 with another copy' <<< "$output")" = 1
  head -c 100 "$older" > "$work/short.sqlite.zst"
  refuses "a damaged copy does not end the activation" "could not be prepared" --restore "$work/short.sqlite.zst"
  holds "the choice still waits, as it was" test "$(cat "$work/root/pending/server")" = "$marker"
  accepts "a version without answer nor copy is left with an older copy" "server 1.0.0 none" --restore "$older"
  holds "the former version runs on the older copy" world_is "server 1.0.0 none, running 1.0.0, schema 2, log 1.0.0 1.0.0"
  holds "the refused database is kept" test "$(sqlite3 "$(kept_databases refused)" "SELECT COUNT(*) FROM log WHERE version = 'player'")" = 1
  holds "the activation is over" pending_is ""
  rm "$work/behaviour/2.0.0/unhealthy"
}

check_restoration_of_a_choice() {
  local older="$work/original.sqlite.zst" marker
  wait_for_a_choice
  marker=$(cat "$work/root/pending/server")
  cp "$(newest_copy)" "$older"
  echo /current/server > "$work/state/no-remove"
  run --restore "$older"
  rm "$work/state/no-remove"
  holds "a restoration that cannot begin leaves the choice and its copy" test "$status $(cat "$work/root/pending/server")" = "1 $marker"
  holds "the refused version runs again after it" running_is 2.0.0
  echo /current/server > "$work/state/kill-before-removal"
  run --restore "$older"
  rm "$work/state/kill-before-removal"
  holds "the copy that the choice needs is still recorded" grep -qxF "$(grep '^copy=' <<< "$marker")" "$work/root/pending/server"
  power_on
  holds "a restoration that is cut before its first change leaves the choice and its copy" \
    test "$(active server) $(cat "$work/root/pending/server")" = "server 2.0.0 1.0.0 $marker"
  holds "it leaves no copy that is not used" nothing_is_left_aside
  holds "the journal says that nothing began" says "the restoration from $older did not begin, the database is kept"
  accepts "the rollback uses the copy of the activation" "server 1.0.0 none" --rollback server
  holds "it names this copy" says "the database is restored from $(newest_copy)"
}

check_unusable_copies
check_restoration
check_return_to_the_replaced_database
check_large_copy
check_measure_of_the_current_database
check_other_file_system
check_lost_databases
check_arguments
check_cut_during_the_start
check_restoration_that_did_not_begin
check_unfinished_restoration
check_interrupted_activation
check_restoration_of_a_choice
[ "$failures" -eq 0 ]
