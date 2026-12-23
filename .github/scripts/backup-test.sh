#!/usr/bin/env bash
set -euo pipefail

deploy=$(realpath "$(dirname "$0")/../../deploy")
work=$(mktemp -d)
writer=
trap '[ -z "$writer" ] || kill "$writer" 2> /dev/null || true; rm -rf "$work"' EXIT
database="$work/live.sqlite"
backups="$work/backups"
script="$work/playdqmj1-backup"
failures=0

check() {
  local name=$1
  shift
  if "$@"; then
    echo "OK $name"
  else
    echo "ERROR $name"
    failures=$((failures + 1))
  fi
}

refused() {
  local expected=$1 outcome
  if outcome=$("$script" 2>&1); then
    return 1
  fi
  [[ "$outcome" == *"$expected"* ]] || { echo "$outcome" && return 1; }
  [ -z "$(find "$backups" -name '.partial.*')" ]
}

set_constant() {
  grep -q "^readonly $1=" "$script"
  sed -i "s|^readonly $1=.*|readonly $1=$2|" "$script"
}

restored() {
  zstd --quiet --decompress --force "$1" -o "$work/restored.sqlite"
  sqlite3 -readonly "$work/restored.sqlite" "$2"
}

keep_writing() {
  while :; do
    sqlite3 -cmd '.timeout 5000' "$database" \
      "BEGIN; INSERT INTO pairs VALUES('a'); INSERT INTO pairs VALUES('b'); COMMIT;"
  done
}

names() {
  find "$backups" -mindepth 1 -printf '%f\n' | sort | paste -sd ' '
}

cp "$deploy/playdqmj1-backup" "$script"
set_constant DATABASE "$database"
set_constant DIRECTORY "$backups"
set_constant READERS "$(id -gn)"
set_constant PENDING "$work/pending"
mkdir "$backups"

check "an absent database" refused "does not exist"
sqlite3 "$database" "PRAGMA journal_mode=WAL; PRAGMA user_version=7; CREATE TABLE pairs(side TEXT);
  CREATE TABLE filler(bytes BLOB);
  WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 20000)
  INSERT INTO filler SELECT randomblob(1000) FROM n;" > /dev/null

keep_writing &
writer=$!
sleep 1
before=$(sqlite3 -cmd '.timeout 5000' "$database" "SELECT COUNT(*) FROM pairs")
file=$("$script")
after=$(sqlite3 -cmd '.timeout 5000' "$database" "SELECT COUNT(*) FROM pairs")
kill "$writer"
wait "$writer" 2> /dev/null || true
writer=
copied=$(restored "$file" "SELECT COUNT(*) FROM pairs")
echo "$before pairs before the copy, $copied in the copy, $after afterwards"
check "the database is written during the copy" test "$after" -gt "$before"
check "the copy holds whole transactions" test "$(restored "$file" "SELECT SUM(side = 'a') = SUM(side = 'b') FROM pairs")" = 1
check "the copy holds the writes made before it" test "$copied" -ge "$before"
check "the copy is complete" test "$(restored "$file" "SELECT COUNT(*) FROM filler; PRAGMA user_version; PRAGMA integrity_check")" = $'20000\n7\nok'
check "the copy is readable by its group only" test "$(stat -c '%a %G' "$file")" = "640 $(id -gn)"

sqlite3 "$database" "PRAGMA locking_mode=EXCLUSIVE; INSERT INTO pairs VALUES('a'), ('b');" ".shell touch '$work/locked'" ".shell sleep 2" > /dev/null &
writer=$!
while [ ! -e "$work/locked" ]; do sleep 0.1; done
check "the database is locked by another program" test "$(sqlite3 -readonly "$database" "SELECT 1 FROM pairs LIMIT 1" 2>&1 | grep -c 'database is locked')" = 1
check "a copy waits for the end of the lock" test -s "$("$script")"
wait "$writer"
writer=
rm -f "$backups"/*
"$script" > /dev/null

for days in 0 5 13 15 20 30; do
  touch "$backups/playdqmj1-$(date --utc --date="$days days ago" +%Y%m%dT%H%M%S.000Z).sqlite.zst"
done
newest=$("$script")
check "copies older than fourteen days are removed" test "$(find "$backups" -name '*.zst' | wc -l)" -eq 5
rm -f "$backups"/*
for days in 40 50 60 70; do
  touch "$backups/playdqmj1-$(date --utc --date="$days days ago" +%Y%m%dT%H%M%S.000Z).sqlite.zst"
done
newest=$(basename "$("$script")")
oldest="playdqmj1-$(date --utc --date='50 days ago' +%Y%m%dT)"
check "three copies are kept whatever their age" test "$(names | wc -w)" -eq 3
check "the newest copies are the ones kept" test "$(names | grep -c "^$oldest.* $newest\$")" -eq 1

mkdir "$work/pending"
in_use="playdqmj1-$(date --utc --date='90 days ago' +%Y%m%dT%H%M%S.000Z).sqlite.zst"
touch "$backups/$in_use" "$backups/${in_use/.000Z/.001Z}"
printf 'refused=2.0.0\nschema=2\ncopy=%s\nmoving=\n' "$backups/$in_use" > "$work/pending/server"
"$script" > /dev/null
check "the copy that an interrupted activation names is never removed" test -e "$backups/$in_use"
check "a copy of the same age that nothing names is removed" test ! -e "$backups/${in_use/.000Z/.001Z}"
mv "$work/pending/server" "$work/marker"
mkdir "$work/pending/server"
check "an unreadable activation" refused "is unreadable, no copy is removed"
check "no copy is removed while an activation is unreadable" test -e "$backups/$in_use"
rmdir "$work/pending/server"
"$script" > /dev/null
check "the copy is removed once the activation is finished" test ! -e "$backups/$in_use"

sqlite3 -cmd '.dbconfig defensive off' "$work/unsorted.sqlite" "CREATE TABLE pairs(first, second); CREATE INDEX sorted ON pairs(first);
  INSERT INTO pairs VALUES(1, 2); PRAGMA writable_schema=ON;
  UPDATE sqlite_schema SET sql='CREATE INDEX sorted ON pairs(second)' WHERE name = 'sorted'" > /dev/null
kept=$(names)
set_constant DATABASE "$work/unsorted.sqlite"
check "a copy that fails its integrity check" refused "fails its integrity check, no backup is kept: row 1 missing from index sorted"
check "a copy that fails its integrity check is not kept" test "$(names)" = "$kept"
set_constant DATABASE "$database"

kept=$(names)
printf 'garbage' | dd of="$database" bs=1 seek=8192 count=7 conv=notrunc status=none
truncate -s -4096 "$database"
check "a damaged database" refused "$database"
check "a refused copy leaves the former ones" test "$(names)" = "$kept"
set_constant READERS absent-group
check "an absent group of readers" refused "the group absent-group does not exist"
set_constant DIRECTORY "$work/absent"
check "an absent directory" refused "run systemd-tmpfiles"
echo "Restoration:"
"$(dirname "$(realpath "$0")")/restore-test.sh" || failures=$((failures + 1))
[ "$failures" -eq 0 ]
