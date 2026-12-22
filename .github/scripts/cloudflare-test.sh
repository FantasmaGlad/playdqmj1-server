#!/usr/bin/env bash
set -euo pipefail

deploy=$(realpath "$(dirname "$0")/../../deploy")
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
export WORK="$work"
script="$work/playdqmj1-cloudflare"
failures=0
output=
status=0

set_constant() {
  grep -q "^readonly $1=" "$script"
  sed -i "s|^readonly $1=.*|readonly $1=$2|" "$script"
}

create_commands() {
  mkdir "$work/bin"
  cat > "$work/bin/curl" <<'STUB'
#!/usr/bin/env bash
[[ " $* " == *" --proto =https "*" --max-filesize 65536 "* ]] || exit 2
url=${*: -3:1}
[ -e "$WORK/remote/${url##*/}" ] || exit 22
cp "$WORK/remote/${url##*/}" "${*: -1}"
STUB
  cat > "$work/bin/nft" <<'STUB'
#!/usr/bin/env bash
echo "nft $1" >> "$WORK/calls"
if [ -e "$WORK/slow" ]; then
  touch "$WORK/reached"
  sleep 1
fi
! grep -qF "$(cat "$WORK/refused-by-nft$1" 2> /dev/null || echo none)" "$WORK/etc/v4.nft"
STUB
  cat > "$work/bin/nginx" <<'STUB'
#!/usr/bin/env bash
! grep -qF "$(cat "$WORK/refused-by-nginx" 2> /dev/null || echo none)" "$WORK/etc/real-ip.conf"
STUB
  cat > "$work/bin/systemctl" <<'STUB'
#!/usr/bin/env bash
echo "systemctl $*" >> "$WORK/calls"
case "$1" in
  is-active) [ ! -e "$WORK/stopped-$3" ] ;;
  reload) ! grep -qF "$(cat "$WORK/refused-by-reload" 2> /dev/null || echo none)" "$WORK/etc/real-ip.conf" ;;
esac
STUB
  chmod +x "$work"/bin/*
}

run() {
  status=0
  : > "$work/calls"
  output=$(PATH="$work/bin:$PATH" "$script" 2>&1) || status=$?
}

report() {
  if [ "$2" = yes ]; then
    echo "OK $1"
  else
    echo "ERROR $1: status $status, $output"
    failures=$((failures + 1))
  fi
}

snapshot() {
  (cd "$work/etc" && stat -c '%n %i %y' -- * && sha256sum -- *)
}

contents() {
  (cd "$work/etc" && sha256sum -- *)
}

refuses() {
  local before met=no
  before=$(contents)
  run
  if [[ "$status" -ne 0 && "$output" == *"$2"* && "$before" = "$(contents)" ]]; then
    met=yes
  fi
  report "$1" "$met"
}

accepts() {
  local met=no
  run
  if [[ "$status" -eq 0 && "$output" == *"$2"* ]]; then
    met=yes
  fi
  report "$1" "$met"
}

publish() {
  printf '%s\n' 173.245.48.0/20 103.21.244.0/22 141.101.64.0/18 104.16.0.0/13 131.0.72.0/22 "$@" > "$work/remote/ips-v4"
  printf '2400:cb00::/32\n2606:4700::/32\n2a06:98c0::/29' > "$work/remote/ips-v6"
}

check_updates() {
  local before
  publish
  accepts "first download" "the ranges are updated"
  before=$(snapshot)
  accepts "identical ranges" "the ranges have not changed"
  report "nothing is written nor reloaded without a change" \
    "$([ "$before $(cat "$work/calls")" = "$(snapshot) systemctl is-active --quiet nftables.service" ] && echo yes)"
  publish 198.41.128.0/17
  accepts "a new range" "the ranges are updated"
  report "the new range is written for nftables and nginx" \
    "$(grep -qF 198.41.128.0/17 "$work/etc/v4.nft" && grep -qxF 'set_real_ip_from 198.41.128.0/17;' "$work/etc/real-ip.conf" && echo yes)"
  report "both services are reloaded" \
    "$(grep -qx 'nft --file' "$work/calls" && grep -qx 'systemctl reload nginx.service' "$work/calls" && echo yes)"
  touch "$work/stopped-nginx.service"
  publish
  accepts "a change while nginx is stopped" "the ranges are updated"
  report "nginx is not started, the firewall is reloaded" \
    "$(grep -qx 'nft --file' "$work/calls" && ! grep -q reload "$work/calls" && echo yes)"
  rm "$work/stopped-nginx.service"
  touch "$work/stopped-nftables.service"
  publish 198.41.128.0/17
  refuses "a firewall that is not loaded" "nftables.service is not active, the firewall is not loaded"
  rm "$work/stopped-nftables.service"
  accepts "the same change once the firewall is loaded" "the ranges are updated"
  rm "$work/applied"
  accepts "ranges that no run has applied" "the ranges have not changed, they are loaded again"
  report "both services are reloaded without a new file" "$(both_reloaded 1 && echo yes)"
  accepts "ranges that are applied" "the ranges have not changed"
}

both_reloaded() {
  [ "$(grep -cx 'nft --file' "$work/calls")" -eq "$1" ] && [ "$(grep -cx 'systemctl reload nginx.service' "$work/calls")" -eq "$1" ]
}

use_ranges() {
  (IFS=, && echo "elements = { $* }") > "$work/etc/v4.nft"
}

check_shrunk_lists() {
  local all
  publish
  accepts "a list before its reduction" "the ranges"
  mapfile -t all < <(seq -f '198.%g.0.0/16' 21 30)
  use_ranges "${all[@]}" 173.245.48.0/20
  refuses "a list without most ranges in use" "ips-v4 no longer holds 10 of the 11 ranges in use"
  use_ranges "${all[@]:0:5}" 173.245.48.0/20 103.21.244.0/22 141.101.64.0/18 104.16.0.0/13
  refuses "a list without one range more than half of those in use" "ips-v4 no longer holds 5 of the 9 ranges in use"
  use_ranges "${all[@]:0:5}" 173.245.48.0/20 103.21.244.0/22 141.101.64.0/18 104.16.0.0/13 131.0.72.0/22
  accepts "a list without half of the ranges in use" "the ranges are updated"
  printf '2606:4700::/32\n2400:cb01::/32\n2400:cb02::/32\n' > "$work/remote/ips-v6"
  refuses "an IPv6 list without most ranges in use" "ips-v6 no longer holds 2 of the 3 ranges in use"
}

check_refused_lists() {
  local range
  for range in 0.0.0.0/0 10.0.0.0/8 100.64.0.0/10 127.0.0.0/8 169.254.0.0/16 172.16.0.0/12 192.168.0.0/16 224.0.0.0/4 \
    198.41.128.0/7 198.41.128.1/17 198.41.128.0/33 198.41.256.0/24 198.041.128.0/17 198.41.128.0 "8.0.0.0/8; }" "<html>"; do
    publish "$range"
    refuses "IPv4 $range" "which is not a public range"
  done
  for range in ::/0 fc00::/7 fe80::/10 2000::/3 2606:4700::/129 2606:4700:: "2606:4700::/32 }"; do
    publish
    printf '\n%s\n' "$range" >> "$work/remote/ips-v6"
    refuses "IPv6 $range" "which is not a public range"
  done
  publish
  head -n 4 "$work/remote/ips-v4" > "$work/short" && mv "$work/short" "$work/remote/ips-v4"
  refuses "a truncated list" "holds 4 ranges, at least 5 are expected"
  rm "$work/remote/ips-v6"
  publish
  rm "$work/remote/ips-v6"
  refuses "an unreachable list" "ips-v6 could not be downloaded"
}

wait_for_reload() {
  local attempt
  for ((attempt = 0; attempt < 100; attempt++)); do
    [ ! -e "$work/reached" ] || return 0
    sleep 0.1
  done
  return 1
}

check_refused_reloads() {
  publish
  accepts "ranges before a refusal" "the ranges"
  publish 198.41.128.0/17
  echo 198.41.128.0/17 > "$work/refused-by-nft--check"
  refuses "ranges refused by nftables" "the former ones are back in place"
  mv "$work/refused-by-nft--check" "$work/refused-by-nft--file"
  refuses "ranges that nftables does not load" "the former ones are back in place"
  report "the former ranges are loaded again in nftables" "$([ "$(grep -cx 'nft --file' "$work/calls")" -eq 2 ] && echo yes)"
  mv "$work/refused-by-nft--file" "$work/refused-by-reload"
  refuses "ranges that nginx does not reload" "the former ones are back in place"
  report "the former ranges are loaded again in both services" "$(both_reloaded 2 && echo yes)"
  rm "$work/refused-by-reload"
  echo 198.41.128.0/17 > "$work/refused-by-nginx"
  refuses "ranges refused by nginx" "the former ones are back in place"
  rm "$work/refused-by-nginx"
}

check_interruptions() {
  local pid before
  echo 198.41.128.0/17 > "$work/refused-by-nginx"
  mkfifo "$work/tube"
  cat "$work/tube" > /dev/null &
  pid=$!
  exec 8> "$work/tube"
  kill -KILL "$pid"
  wait "$pid" 2> /dev/null || true
  before=$(contents)
  : > "$work/calls"
  status=0
  PATH="$work/bin:$PATH" TMPDIR="$work/temporary" "$script" >&8 2>&8 || status=$?
  exec 8>&-
  report "ranges refused while nobody reads the messages" \
    "$([ "$status $before $(ls "$work/temporary")" = "1 $(contents) " ] && grep -qx 'nft --file' "$work/calls" && echo yes)"
  rm "$work/refused-by-nginx"
  touch "$work/slow"
  PATH="$work/bin:$PATH" "$script" > "$work/first" 2>&1 &
  pid=$!
  wait_for_reload
  kill -TERM "$pid"
  rm "$work/slow"
  status=0
  wait "$pid" || status=$?
  output=$(cat "$work/first")
  report "an interruption during the reload" "$([ "$status $before" = "1 $(contents)" ] && echo yes)"
  touch "$work/slow"
  rm "$work/reached"
  PATH="$work/bin:$PATH" setsid "$script" > "$work/first" 2>&1 &
  pid=$!
  wait_for_reload
  kill -KILL -- "-$pid"
  wait "$pid" 2> /dev/null || true
  rm "$work/slow"
  accepts "the run after one killed before the reload" "the ranges have not changed, they are loaded again"
  report "both services hold the ranges written by the killed run" "$(both_reloaded 1 && echo yes)"
}

mkdir "$work/etc" "$work/remote" "$work/temporary"
create_commands
cp "$deploy/playdqmj1-cloudflare" "$script"
set_constant NFT_CONFIG "$work/etc/nftables.conf"
set_constant NFT_V4 "$work/etc/v4.nft"
set_constant NFT_V6 "$work/etc/v6.nft"
set_constant REAL_IP "$work/etc/real-ip.conf"
set_constant APPLIED "$work/applied"
check_updates
check_refused_lists
check_shrunk_lists
check_refused_reloads
check_interruptions
[ "$failures" -eq 0 ]
