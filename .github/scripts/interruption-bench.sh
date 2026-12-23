#!/usr/bin/env bash
set -euo pipefail

scripts=$(dirname "$(realpath "${BASH_SOURCE[0]}")")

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
if [ -e "$WORK/state/kill-before-removal" ] && [[ "$*" = *$(cat "$WORK/state/kill-before-removal") ]]; then
  kill -KILL "$PPID"
  exit 1
fi
[ ! -e "$WORK/state/no-remove" ] || [[ "$*" != *$(cat "$WORK/state/no-remove")* ]] || exit 1
PATH=$REAL_PATH exec rm "$@"
STUB
  cat > "$work/bin/mktemp" <<'STUB'
#!/usr/bin/env bash
[ ! -e "$WORK/state/no-directory" ] || [[ "$*" != *.playdqmj1-restore.* ]] || exit 1
PATH=$REAL_PATH exec mktemp "$@"
STUB
  cat > "$work/bin/zstd" <<'STUB'
#!/usr/bin/env bash
export PATH=$REAL_PATH
[[ "$*" == *--decompress* ]] || exec zstd "$@"
if [ -e "$WORK/state/no-room" ]; then
  exec zstd "$@" > /dev/full
fi
if [ -e "$WORK/state/write-meanwhile" ]; then
  rm "$WORK/state/write-meanwhile"
  sqlite3 "$WORK/var/playdqmj1.sqlite" "INSERT INTO log VALUES('player')"
fi
exec zstd "$@"
STUB
  chmod +x "$work"/bin/{mv,rm,mktemp,zstd}
}

save_world() {
  mkdir "$work/saved"
  cp -a "$work"/{root,var,backups,state} "$work/saved/"
}

restore_world() {
  find "$work" -mindepth 1 -maxdepth 1 \( -name root -o -name var -o -name backups -o -name state -o -name 'playdqmj1-refused-*' -o -name 'playdqmj1-replaced-*' \) \
    -exec rm -r {} +
  cp -a "$work"/saved/* "$work/"
}

cut_during_health_check() {
  local pid command=("$1" "$2")
  if [ "$#" -gt 2 ]; then
    command=("${@:3}")
  fi
  touch "$work/behaviour/$2/unhealthy"
  rm -f "$work/state/probed"
  PATH="$work/bin:$PATH" setsid "$work/playdqmj1-install" "${command[@]}" > "$work/first" 2>&1 &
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
  cut -d ' ' -f 1 "$work/state/systemctl" | paste -sd ' ' > "$work/state/asked"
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

nothing_is_prepared() {
  [ -z "$(find "$work" -maxdepth 1 -name '.playdqmj1-restore.*')" ]
}

nothing_is_left_aside() {
  [ -z "$(find "$work" -maxdepth 1 \( -name 'playdqmj1-refused-*' -o -name 'playdqmj1-replaced-*' \))" ]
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

wait_for_a_choice() {
  restore_world
  cut_during_health_check server 2.0.0
  play
  age_marker 700
  power_on
}

newest_copy() {
  find "$work/backups" -type f | sort | tail -n 1
}

begin() {
  restore_world
  "$work/playdqmj1-backup" > /dev/null
  play
  : > "$work/state/systemctl"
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
