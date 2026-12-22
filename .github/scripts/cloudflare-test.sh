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
[ "$1" != --check ] || ! grep -qF "$(cat "$WORK/refused-by-nft" 2> /dev/null || echo none)" "$WORK/etc/v4.nft"
STUB
  cat > "$work/bin/nginx" <<'STUB'
#!/usr/bin/env bash
! grep -qF "$(cat "$WORK/refused-by-nginx" 2> /dev/null || echo none)" "$WORK/etc/real-ip.conf"
STUB
  cat > "$work/bin/systemctl" <<'STUB'
#!/usr/bin/env bash
echo "systemctl $*" >> "$WORK/calls"
[ "$1" != is-active ] || [ ! -e "$WORK/stopped" ]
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
  report "nothing is written nor reloaded without a change" "$([ "$before $(cat "$work/calls")" = "$(snapshot) " ] && echo yes)"
  publish 198.41.128.0/17
  accepts "a new range" "the ranges are updated"
  report "the new range is written for nftables and nginx" \
    "$(grep -qF 198.41.128.0/17 "$work/etc/v4.nft" && grep -qxF 'set_real_ip_from 198.41.128.0/17;' "$work/etc/real-ip.conf" && echo yes)"
  report "both services are reloaded" \
    "$(grep -qx 'nft --file' "$work/calls" && grep -qx 'systemctl reload nginx.service' "$work/calls" && echo yes)"
  touch "$work/stopped"
  publish
  accepts "a change while the services are stopped" "the ranges are updated"
  report "stopped services are not started" "$(grep -qE 'nft --file|reload' "$work/calls" || echo yes)"
  rm "$work/stopped"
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

check_refused_reloads() {
  local pid attempt before
  publish 198.41.128.0/17
  echo 198.41.128.0/17 > "$work/refused-by-nft"
  refuses "ranges refused by nftables" "the former ones are back in place"
  rm "$work/refused-by-nft"
  echo 198.41.128.0/17 > "$work/refused-by-nginx"
  refuses "ranges refused by nginx" "the former ones are back in place"
  rm "$work/refused-by-nginx"
  before=$(contents)
  touch "$work/slow"
  PATH="$work/bin:$PATH" "$script" > "$work/first" 2>&1 &
  pid=$!
  for ((attempt = 0; attempt < 100; attempt++)); do
    [ ! -e "$work/reached" ] || break
    sleep 0.1
  done
  kill -TERM "$pid"
  rm "$work/slow"
  status=0
  wait "$pid" || status=$?
  output=$(cat "$work/first")
  report "an interruption during the reload" "$([ "$status $before" = "1 $(contents)" ] && echo yes)"
}

mkdir "$work/etc" "$work/remote"
create_commands
cp "$deploy/playdqmj1-cloudflare" "$script"
set_constant NFT_CONFIG "$work/etc/nftables.conf"
set_constant NFT_V4 "$work/etc/v4.nft"
set_constant NFT_V6 "$work/etc/v6.nft"
set_constant REAL_IP "$work/etc/real-ip.conf"
check_updates
check_refused_lists
check_refused_reloads
[ "$failures" -eq 0 ]
