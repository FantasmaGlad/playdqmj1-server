#!/usr/bin/env bash
set -euo pipefail

if [ ! -e /run/.containerenv ] && [ ! -e /.dockerenv ] || [ ! -d /run/systemd/system ]; then
  echo "ERROR: this test installs a whole host, run it in a disposable Debian 13 container started by systemd" >&2
  exit 1
fi

scripts=$(dirname "$(realpath "${BASH_SOURCE[0]}")")
export WORK=/opt/guide
database=/var/lib/playdqmj1/playdqmj1.sqlite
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

follow() {
  local commands
  commands=$("$scripts/guide-commands.sh" "$1")
  echo "Commands under \"$1\":"
  (cd "$WORK/release" && bash -euxo pipefail -c "$commands")
}

paste_commands() {
  local commands
  commands=$("$scripts/guide-commands.sh" "$1")
  echo "Commands pasted from \"$1\":"
  (cd "$WORK/release" && bash --norc <<< "$commands")
}

active() {
  systemctl is-active --quiet "$@"
}

server_answers() {
  curl --fail --silent --max-time 5 --retry 10 --retry-connrefused --output /dev/null http://127.0.0.1:9090/readyz
}

journal_says() {
  journalctl --quiet --no-pager --unit "$1" | grep -qF -- "$2"
}

status_is() {
  [ "$(playdqmj1-install --status | sed -n '/^server: /p')" = "$1" ]
}

schema_is() {
  [ "$(sqlite3 -readonly "$database" "SELECT MAX(version) FROM schema_meta")" = "$1" ]
}

create_tables() {
  head -c 2048 /dev/zero > "$1/DamageTbl.bin"
  head -c 10240 /dev/zero > "$1/TokugiDataTbl.bin"
  head -c 8 /dev/zero > "$1/DamageItemTbl.bin"
  head -c 3168 /dev/zero > "$1/AbilityTbl.bin"
  head -c 24 /dev/zero > "$1/SkillBonusTbl.bin"
  head -c 256 /dev/zero > "$1/AI_ActionTBL.bin"
  head -c 2048 /dev/zero > "$1/AI_CorrectTbl.bin"
  head -c 2560 /dev/zero > "$1/AI_IntelTBL.bin"
  head -c 240 /dev/zero > "$1/AI_PatternTbl.bin"
  head -c 1280 /dev/zero > "$1/AI_TargetSelectAllyTbl.bin"
  head -c 768 /dev/zero > "$1/AI_TargetSelectEnemyTbl.bin"
  head -c 32 /dev/zero > "$1/AI_TargetSelectItemTbl.bin"
  { printf 'ITEM\1\0\0\0' && head -c 92 /dev/zero; } > "$1/ItemTbl.bin"
  { printf 'EKT\0\1\0\0\0' && head -c 136 /dev/zero; } > "$1/EnmyKindTbl.bin"
  { printf 'BEPT\1\0\0\0' && head -c 88 /dev/zero; } > "$1/BtlEnmyPrm.bin"
  { printf 'SKIL\1\0\0\0' && head -c 240 /dev/zero; } > "$1/SkillTbl.bin"
}
