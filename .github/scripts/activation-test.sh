#!/usr/bin/env bash
set -euo pipefail

scripts=$(dirname "$(realpath "$0")")

if [ "$#" -eq 0 ]; then
  logs=$(mktemp -d)
  trap 'rm -rf "$logs"' EXIT
  failed=0
  pids=()
  breakages=(kill power boot resume replace restore choose terminate interrupt hang-up terminal pipe logger)
  for breakage in "${breakages[@]}"; do
    "$0" "$breakage" > "$logs/$breakage" 2>&1 &
    pids+=("$!")
  done
  for index in "${!breakages[@]}"; do
    wait "${pids[$index]}" || failed=1
    cat "$logs/${breakages[$index]}"
  done
  exit "$failed"
fi

breakage=$1

# shellcheck source-path=SCRIPTDIR source=install-bench.sh
source "$scripts/install-bench.sh"

readonly COMMANDS=(systemctl curl sqlite3 zstd mv sync ln rm mktemp chown logger)

create_counter() {
  local name
  mkdir "$work/counted"
  cat > "$work/counted/counter" <<'STUB'
#!/usr/bin/env bash
count=$(($(cat "$WORK/state/count") + 1))
echo "$count" > "$WORK/state/count"
if [ "$count" -eq "$(cat "$WORK/state/break-at")" ]; then
  "$WORK/break"
fi
PATH=${PATH#"$WORK/counted:"} exec "${0##*/}" "$@"
STUB
  chmod +x "$work/counted/counter"
  for name in "${COMMANDS[@]}"; do
    ln -s counter "$work/counted/$name"
  done
  printf '#!/bin/sh\n' > "$work/bin/sleep"
  chmod +x "$work/bin/sleep"
}

create_breakage() {
  local action
  # shellcheck disable=SC2016
  case "$breakage" in
    kill | power | boot | resume | replace | restore | choose) action='kill -KILL -- "-$(cat "$WORK/state/pid")"' ;;
    terminate) action='kill -TERM "$(cat "$WORK/state/pid")"' ;;
    interrupt) action='kill -INT -- "-$(cat "$WORK/state/pid")"' ;;
    hang-up) action='kill -HUP -- "-$(cat "$WORK/state/pid")"' ;;
    terminal | pipe) action='other=$(cat "$WORK/state/other")
kill -KILL "$other"
while grep -qs "^State:.[^Z]" "/proc/$other/status"; do /usr/bin/sleep 0.01; done' ;;
    logger) action='touch "$WORK/state/no-logger"' ;;
  esac
  printf '#!/usr/bin/env bash\ntrap "" INT\n%s\n' "$action" > "$work/break"
  chmod +x "$work/break"
}

launch() {
  local command="$work/playdqmj1-install $1"
  export PATH="$work/counted:$work/bin:$PATH"
  rm -f "$work/tube"
  case "$breakage" in
    terminal)
      script -qfc "$command" /dev/null > "$work/output" 2>&1 &
      echo "$!" > "$work/state/other"
      wait "$!" 2> /dev/null || true
      ;;
    pipe)
      mkfifo "$work/tube"
      cat "$work/tube" > "$work/output" &
      echo "$!" > "$work/state/other"
      $command > "$work/tube" 2>&1 || true
      wait "$!" 2> /dev/null || true
      ;;
    *)
      # shellcheck disable=SC2016
      setsid --wait bash -c 'echo "$$" > "$WORK/state/pid" && exec $1' _ "$command" > "$work/output" 2>&1 || true
      ;;
  esac
  flock "$work/lock" true
}

restart_after_power_cut() {
  PATH="$work/bin:$PATH" systemctl restart playdqmj1-server.service || true
}

save_world() {
  mkdir "$work/saved"
  cp -a "$work"/{root,var,backups,state} "$work/saved/"
}

restore_world() {
  find "$work" -mindepth 1 -maxdepth 1 \( -name root -o -name var -o -name backups -o -name state -o -name 'playdqmj1-refused-*' -o -name 'playdqmj1-replaced-*' \) \
    -exec rm -r {} +
  cp -a "$work"/saved/* "$work/"
  echo 0 > "$work/state/count"
  echo "$1" > "$work/state/break-at"
}

identifiers() {
  sqlite3 "$1" 'SELECT id FROM writes' 2> /dev/null || true
}

lost_writes() {
  local database
  {
    identifiers "$work/var/playdqmj1.sqlite"
    while IFS= read -r database; do
      if grep -qsF "$(dirname "$database")" "$work/state/journal" "$work/output"; then
        identifiers "$database"
      fi
    done < <(kept_databases refused && kept_databases replaced)
  } | sort -u > "$work/found"
  sort -u "$work/state/writes" | comm -23 - "$work/found"
}

nothing_is_left() {
  [ -z "$(find "$work" -maxdepth 4 \( -name '.staging.*' -o -name '.playdqmj1-restore.*' \) -not -path "$work/saved/*")" ]
}

consistent() {
  local expected=$1 schema=2
  [ "$expected" != 2.0.0 ] || schema="2 3"
  [ -z "$(find "$work/root/pending" -type f)" ] \
    && [ "$(active server) $(cat "$work/state/running")" = "server $expected $([ "$expected" = 2.0.0 ] && echo 1.0.0 || echo none) $expected" ] \
    && [ "$(rows schema_meta)" = "$schema" ] \
    && [ -z "$(lost_writes)" ] \
    && nothing_is_left
}

start_host() {
  rm -f "$work/state/running"
  PATH="$work/bin:$PATH" "$work/playdqmj1-install" --resume >> "$work/output" 2>&1 || return 1
  restart_after_power_cut
}

activation_began() {
  [ "$(find "$work/backups" -type f | wc -l)" -gt "$(find "$work/saved/backups" -type f | wc -l)" ]
}

replacement_is_right() {
  local expected="server 2.0.0 1.0.0 2.0.0"
  start_host || return 1
  if [ "$1" = accepted ] && [ -z "$(find "$work/root/pending" -type f)" ]; then
    expected="server 3.0.0 2.0.0 3.0.0"
  else
    cmp "$work/saved/root/pending/server" "$work/root/pending/server" || return 1
  fi
  [ "$(active server) $(cat "$work/state/running")" = "$expected" ] \
    && [ "$(rows schema_meta)" = "2 3" ] \
    && [ -z "$(lost_writes)" ] \
    && nothing_is_left
}

tells_the_truth() {
  [ -z "$(kept_databases replaced && kept_databases refused)" ] || ! grep -q 'did not begin' "$work/state/journal"
}

choice_is_right() {
  start_host || return 1
  if [ -e "$work/root/pending/server" ]; then
    cmp "$work/saved/root/pending/server" "$work/root/pending/server" \
      && [ "$(active server) $(cat "$work/state/running") $(rows schema_meta)" = "server 2.0.0 1.0.0 2.0.0 2 3" ] || return 1
  else
    [ "$(active server) $(cat "$work/state/running") $(rows schema_meta)" = "server 1.0.0 none 1.0.0 1 2" ] || return 1
  fi
  tells_the_truth && [ -z "$(lost_writes)" ] && nothing_is_left
}

outcome_is_right() {
  local version
  if [ "$breakage" = choose ]; then
    choice_is_right
    return
  fi
  if [ "$breakage" = replace ]; then
    replacement_is_right "$1"
    return
  fi
  if [[ "$breakage" = kill || "$breakage" = power ]]; then
    if [ "$breakage" = power ]; then
      restart_after_power_cut
    fi
    run web 1.0.0
    [ "$status" -eq 0 ] || return 1
  elif [[ "$breakage" = boot || "$breakage" = resume || "$breakage" = restore ]]; then
    start_host || return 1
  fi
  if [ "$1" = restored ]; then
    tells_the_truth || return 1
  fi
  version=$(basename "$(readlink "$work/root/current/server")")
  if [[ "$1" = refused || "$1" = resumed || "$1" = restored ]] || [[ "$breakage" = interrupt || "$breakage" = terminate || "$breakage" = hang-up ]]; then
    consistent "$version" && [[ "$1" = accepted || "$version" = 1.0.0 ]]
  elif [[ "$breakage" = kill || "$breakage" = power || "$breakage" = boot ]]; then
    consistent "$version"
  elif activation_began; then
    consistent 2.0.0
  else
    consistent 1.0.0
  fi
}

check_every_command() {
  local kind=$1 command=${2:-server 2.0.0} count=0 met=yes
  while :; do
    count=$((count + 1))
    restore_world "$count"
    (launch "$command")
    if ! outcome_is_right "$kind"; then
      met=no
      echo "ERROR $breakage before command $count: $(active server), running $(cat "$work/state/running" 2> /dev/null || echo nothing)," \
        "schema $(rows schema_meta), lost writes: $(lost_writes | paste -sd ' '), output:"
      cat "$work/output"
      echo "next run: $output"
    fi
    [ "$(cat "$work/state/count")" -ge "$count" ] || break
  done
  report "$breakage before each of the $((count - 1)) commands of an activation that is $kind" "$([ "$met" = yes ] && [ "$count" -gt 20 ] && echo yes)"
}

cut_during_health_check() {
  restore_world 0
  # shellcheck disable=SC2016
  printf '#!/usr/bin/env bash\nkill -KILL -- "-$(cat "$WORK/state/pid")"\n' > "$work/bin/sleep"
  (launch "server 2.0.0")
  printf '#!/bin/sh\n' > "$work/bin/sleep"
  rm -r "$work/saved"
  rm -f "$work/state/running"
  save_world
}

create_counter
create_breakage
publish server 1.0.0
publish web 1.0.0
run server
run web
publish server 2.0.0
echo 3 > "$work/behaviour/2.0.0/schema"
touch "$work/behaviour/2.0.0/unhealthy"
run server 2.0.0
adapt "$work/playdqmj1-install" HEALTH_ATTEMPTS=1
identifiers "$work/var/playdqmj1.sqlite" > "$work/state/writes"
save_world
wait_for_a_choice() {
  cut_during_health_check
  find "$work/backups" -type f -delete
  run --resume
  restart_after_power_cut
  rm -r "$work/saved"
  save_world
  publish server 3.0.0
  echo 3 > "$work/behaviour/3.0.0/schema"
}

if [ "$breakage" = replace ]; then
  wait_for_a_choice
  touch "$work/behaviour/3.0.0/unhealthy"
  check_every_command refused "server 3.0.0"
  rm "$work/behaviour/3.0.0/unhealthy"
  check_every_command accepted "server 3.0.0"
elif [ "$breakage" = resume ]; then
  cut_during_health_check
  check_every_command resumed --resume
elif [ "$breakage" = restore ]; then
  copy=$(find "$work/backups" -type f | sort | head -n 1)
  check_every_command restored "--restore $copy"
elif [ "$breakage" = choose ]; then
  wait_for_a_choice
  sqlite3 "$work/older" "CREATE TABLE schema_meta(version INTEGER PRIMARY KEY); INSERT INTO schema_meta VALUES(1); CREATE TABLE log(version TEXT)"
  touch --date="3 days ago" "$work/older"
  zstd --quiet "$work/older" -o "$work/older.zst"
  check_every_command chosen "--restore $work/older.zst"
else
  check_every_command refused
  rm "$work/behaviour/2.0.0/unhealthy"
  check_every_command accepted
  if [[ "$breakage" = terminate || "$breakage" = interrupt || "$breakage" = hang-up ]]; then
    copy=$(find "$work/backups" -type f | sort | head -n 1)
    check_every_command restored "--restore $copy"
  fi
fi
[ "$failures" -eq 0 ]
