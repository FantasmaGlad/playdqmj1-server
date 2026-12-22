#!/usr/bin/env bash
set -euo pipefail

mkdir -p /var/log/nginx
for rank in 2 12 13 14 27; do
  echo "198.51.100.7 GET /first-day" | gzip > "/var/log/nginx/access.log.$rank.gz"
done
"$(dirname "$(realpath "$0")")/deploy-models.sh"

certs=/etc/nginx/certs
current=/srv/playdqmj1/current/web
previous=/srv/playdqmj1/releases/web/0.9.0
work=$(mktemp -d)
failures=0
api_headers=("cross-origin-resource-policy: cross-origin" "x-content-type-options: nosniff" "referrer-policy: no-referrer"
  "content-security-policy: default-src 'none'; frame-ancestors 'none'" "x-robots-tag: noindex")
trap 'nginx -s quit; rm -rf "$work"' EXIT

compressed() {
  printf '%s\n' "$2" > "$1"
  gzip --keep --force "$1"
  brotli --keep --force "$1"
}

create_site() {
  local site="$current/site"
  mkdir -p "$site/assets" "$site/status" "$site/fr/status" "$previous/site/assets"
  compressed "$site/index.html" "<p>current site</p>"
  compressed "$site/status/index.html" "<p>status page</p>"
  compressed "$site/fr/index.html" "<p>page en français</p>"
  compressed "$site/fr/status/index.html" "<p>état du serveur</p>"
  compressed "$site/404.html" "<p>no such page</p>"
  compressed "$site/assets/engine-AAAA.wasm" "current engine"
  compressed "$site/manifest.webmanifest" "{}"
  compressed "$previous/site/assets/shell-BBBB.js" "previous shell"
  compressed "$previous/site/old.html" "previous page"
  echo "User-agent: *" > "$site/robots.txt"
  chmod -R a+rX /srv/playdqmj1
  ln -sfn "$previous" /srv/playdqmj1/previous/web
}

create_upstream() {
  cat > /etc/nginx/conf.d/upstream.conf <<'NGINX'
server {
    listen 127.0.0.1:8080;
    location / {
        default_type application/json;
        add_header Cache-Control "public, max-age=2";
        add_header Seen "client=$http_x_real_ip upgrade=$http_upgrade connection=$http_connection host=$http_host";
        return 200 "{}";
    }
}
NGINX
}

request() {
  local host=$1 path=$2
  shift 2
  curl --silent --show-error --max-time 5 --cacert "$certs/origin.pem" --cert "$certs/edge.pem" --key "$certs/edge.key" \
    --resolve "$host:443:127.0.0.1" --dump-header "$work/headers" --output "$work/body" "$@" "https://$host$path" 2> "$work/error" || true
  tr -d '\r' < "$work/headers" > "$work/seen"
}

expect() {
  local name=$1 line
  shift
  for line in "$@"; do
    if [[ "$line" = !* ]]; then
      ! grep -qiE -- "^${line#!}" "$work/seen" || break
    else
      grep -qiE -- "^$line\$" "$work/seen" || break
    fi
    line=
  done
  if [ -z "$line" ]; then
    echo "OK $name"
  else
    echo "ERROR $name: \"$line\" is not met by:"
    cat "$work/seen" "$work/error"
    failures=$((failures + 1))
  fi
}

expect_text() {
  if grep -qF -- "$2" "$3"; then
    echo "OK $1"
  else
    echo "ERROR $1: \"$2\" is absent from: $(head -c 300 "$3")"
    failures=$((failures + 1))
  fi
}

check_encodings() {
  local policy="content-security-policy: default-src 'self'"
  local edge="cloudflare-cdn-cache-control: public, max-age=60, stale-while-revalidate=3600"
  local immutable="cache-control: public, max-age=31536000, immutable"
  request play.example.org / -H "Accept-Encoding: br, gzip"
  expect "page in Brotli" "http/2 200 " "content-encoding: br" "vary: accept-encoding" "content-type: text/html" \
    "cache-control: public, max-age=0, must-revalidate" "$edge" "$policy"
  request play.example.org / -H "Accept-Encoding: gzip"
  expect "page in gzip" "http/2 200 " "content-encoding: gzip" "vary: accept-encoding"
  request play.example.org /
  expect "page without compression" "http/2 200 " "!content-encoding" "vary: accept-encoding" "$policy"
  expect_text "page of the current version" "current site" "$work/body"
  request play.example.org /status -H "Accept-Encoding: br"
  expect "directory page" "http/2 200 " "content-encoding: br" "cache-control: public, max-age=0, must-revalidate" "$edge"
  request play.example.org /
  request play.example.org / -H "If-None-Match: $(sed -n 's/^etag: //p' "$work/seen")"
  expect "unchanged page" "http/2 304 " "cache-control: public, max-age=0, must-revalidate" "$edge"
  request play.example.org /assets/engine-AAAA.wasm -H "Accept-Encoding: br"
  expect "module" "http/2 200 " "content-type: application/wasm" "content-encoding: br" "$immutable" "!cloudflare-cdn-cache-control" "$policy"
  request play.example.org /manifest.webmanifest -H "Accept-Encoding: br"
  expect "manifest" "http/2 200 " "content-type: application/manifest\+json" "$policy"
  request play.example.org /robots.txt
  expect "discovery file" "http/2 200 " "content-type: text/plain" "cache-control: public, max-age=3600"
}

check_missing_files() {
  request play.example.org /assets/shell-BBBB.js -H "Accept-Encoding: br"
  expect "asset of the previous version" "http/2 200 " "content-encoding: br" "content-type: (application|text)/javascript" \
    "cache-control: public, max-age=31536000, immutable" "content-security-policy: default-src 'self'"
  request play.example.org /assets/absent-CCCC.js
  expect "absent asset" "http/2 404 " "cache-control: no-store"
  request play.example.org /old.html
  expect "page of the previous version" "http/2 404 " "cache-control: no-store"
  request play.example.org /absent
  expect "absent page" "http/2 404 " "cache-control: no-store" "!cloudflare-cdn-cache-control" "content-security-policy: default-src 'self'"
  expect_text "absent page, in the site" "no such page" "$work/body"
  request play.example.org /absent -H "Accept-Encoding: br"
  expect "absent page in Brotli" "http/2 404 " "content-encoding: br" "cache-control: no-store"
  request play.example.org /404.html
  expect "the page of an absent address has no address" "http/2 404 "
  for path in /healthz /readyz /metrics; do
    request play.example.org "$path"
    expect "administration probe $path" "http/2 404 " "cache-control: no-store"
  done
}

check_proxy() {
  request play.example.org /api/v1/status -H "X-Real-IP: 203.0.113.9" -H "CF-Connecting-IP: 203.0.113.7"
  expect "interface, address header of an unknown proxy ignored" "http/2 200 " "seen: client=127.0.0.1 upgrade= connection= host=play.example.org" \
    "cache-control: public, max-age=2" "cross-origin-resource-policy: cross-origin" "content-security-policy: default-src 'none'; frame-ancestors 'none'"
  request play.example.org /ws --http1.1 -H "Upgrade: websocket" -H "Connection: Upgrade"
  expect "WebSocket upgrade" "seen: client=127.0.0.1 upgrade=websocket connection=upgrade host=play.example.org" "cache-control: no-store" \
    "${api_headers[@]}"
  head -c 300000 /dev/zero > "$work/large"
  request play.example.org /api/v1/status --data-binary "@$work/large"
  expect "request body above the limit" "http/2 413 " "${api_headers[@]}"
  echo "set_real_ip_from 127.0.0.1;" >> /etc/nginx/snippets/playdqmj1-cloudflare.conf
  nginx -s reload
  sleep 1
  request play.example.org /api/v1/status -H "CF-Connecting-IP: 203.0.113.7"
  expect "interface, address header of a known proxy" "seen: client=203.0.113.7 upgrade= connection= host=play.example.org"
}

check_languages() {
  local path
  for path in /fr/ /fr/status; do
    request play.example.org "$path" -H "Accept-Encoding: br"
    expect "page $path" "http/2 200 " "content-encoding: br" "content-type: text/html" "cache-control: public, max-age=0, must-revalidate"
  done
  request play.example.org /fr/status
  expect_text "page of the language asked for" "état du serveur" "$work/body"
}

check_refusals() {
  curl --silent --show-error --max-time 5 --cacert "$certs/origin.pem" --resolve play.example.org:443:127.0.0.1 \
    --dump-header "$work/headers" --output "$work/body" https://play.example.org/ || true
  tr -d '\r' < "$work/headers" > "$work/seen"
  expect "client certificate required" "http/2 400 "
  expect_text "client certificate required, reason" "No required SSL certificate was sent" "$work/body"
  openssl req -x509 -newkey ed25519 -nodes -days 2 -subj "/CN=Stranger" -keyout "$work/key" -out "$work/cert" 2> /dev/null
  request play.example.org / --cert "$work/cert" --key "$work/key"
  expect "client certificate of another authority refused" "http/2 400 "
  request other.example.org /
  expect_text "unknown name refused during the handshake" "unrecognized name" "$work/error"
  request play.example.org / -H "Host: other.example.org"
  expect "unknown name refused after the handshake" "http/2 421 "
  curl --silent --cacert "$certs/origin.pem" --max-time 5 https://127.0.0.1/ 2> "$work/error" --show-error > /dev/null || true
  expect_text "connection without a name refused" "unrecognized name" "$work/error"
  request play.example.org / --tls-max 1.2
  expect_text "TLS 1.2 refused" "protocol version" "$work/error"
}

check_loopback() {
  curl --silent --max-time 5 --dump-header "$work/headers" --output "$work/body" http://127.0.0.1:8088/
  tr -d '\r' < "$work/headers" > "$work/seen"
  expect "loopback server" "http/1.1 200 ok" "content-security-policy: default-src 'self'"
  expect_text "loopback server, same root" "current site" "$work/body"
}

check_stopped_server() {
  local path
  rm /etc/nginx/conf.d/upstream.conf
  nginx -s reload
  sleep 1
  for path in /ws /api/v1/status; do
    request play.example.org "$path"
    expect "headers of $path while the server is stopped" "http/2 502 " "${api_headers[@]}"
  done
  request play.example.org /ws
  expect "answer of /ws while the server is stopped, never stored" "cache-control: no-store"
}

check_quiet_connection() {
  local server
  perl "$(dirname "$(realpath "$0")")/traffic.pl" hold 8080 65 &
  server=$!
  sleep 1
  {
    printf 'GET /ws HTTP/1.1\r\nHost: play.example.org\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\n'
    sleep 67
  } | openssl s_client -quiet -connect 127.0.0.1:443 -servername play.example.org -CAfile "$certs/origin.pem" \
    -cert "$certs/edge.pem" -key "$certs/edge.key" > "$work/body" 2> "$work/error" || true
  wait "$server" || true
  expect_text "a WebSocket opens for a quiet player" "101 Switching Protocols" "$work/body"
  expect_text "it stays open while no message passes for more than a minute" "still open" "$work/body"
}

check_addresses() {
  ip address replace 192.0.2.10/32 dev lo
  request play.example.org / --connect-to play.example.org:443:192.0.2.10:443
  expect "public server on every address" "http/2 200 "
  if curl --silent --max-time 5 --output /dev/null http://192.0.2.10:8088/; then
    echo "ERROR the loopback server answers on another address"
    failures=$((failures + 1))
  else
    echo "OK the loopback server answers on the loopback interface only"
  fi
}

microseconds() {
  local value
  value=$(systemd-analyze cat-config systemd/journald.conf | sed -n "s/^$1=//p" | tail -n 1)
  systemd-analyze timespan "$value" | awk 'NR == 2 {print $2}'
}

report() {
  if [ "$2" = yes ]; then
    echo "OK $1"
  else
    echo "ERROR $1"
    failures=$((failures + 1))
  fi
}

create_systemctl() {
  mkdir "$work/bin"
  cat > "$work/bin/systemctl" <<'STUB'
#!/usr/bin/env bash
case "$*" in
  "is-active --quiet nginx.service") [ ! -e /run/nginx-is-stopped ] ;;
  "kill --kill-whom=main --signal=USR1 nginx.service") kill -USR1 "$(cat /run/nginx.pid)" ;;
  *) exit 1 ;;
esac
STUB
  chmod +x "$work/bin/systemctl"
}

rotate_after_a_day() {
  local yesterday
  yesterday=$(date --date=yesterday +%Y-%-m-%-d-%-H:%-M:%-S)
  printf 'logrotate state -- version 2\n"/var/log/nginx/access.log" %s\n"/var/log/nginx/error.log" %s\n' \
    "$yesterday" "$yesterday" > "$work/rotations"
  PATH="$work/bin:$PATH" logrotate --state "$work/rotations" /etc/logrotate.d/nginx
}

first_day_is_kept() {
  [ -n "$(find /var/log/nginx -type f -exec zgrep -q "GET /first-day" {} \; -print -quit)" ]
}

check_logs() {
  local days=0
  create_systemctl
  report "the ranks above twelve left by the Debian package are removed, the others wait for their turn" \
    "$([ "$(find /var/log/nginx -name '*.gz' -printf '%f\n' | sort | paste -sd ' ')" = "access.log.12.gz access.log.2.gz" ] && echo yes)"
  request play.example.org /first-day
  report "a request is written to the log" "$(first_day_is_kept && echo yes)"
  while first_day_is_kept && [ "$days" -lt 20 ]; do
    rotate_after_a_day
    days=$((days + 1))
  done
  report "an address leaves the logs of nginx in less than fourteen days, without a newer request: $days days" \
    "$([ "$days" -gt 1 ] && [ "$days" -lt 14 ] && echo yes)"
  sleep 1
  request play.example.org /after-rotation
  report "nginx writes to the new log after a rotation" "$(grep -q "GET /after-rotation" /var/log/nginx/access.log && echo yes)"
  touch /run/nginx-is-stopped
  report "a rotation succeeds while nginx is stopped" "$(rotate_after_a_day && echo yes)"
  rm /run/nginx-is-stopped
  report "the logs are closed to others" "$([ -z "$(find /var/log/nginx -type f -perm /007)" ] && echo yes)"
  report "an address leaves the journal in less than fourteen days" \
    "$([ "$(($(microseconds MaxFileSec) + $(microseconds MaxRetentionSec)))" -lt "$((14 * 86400 * 1000000))" ] && echo yes)"
}

create_site
create_upstream
nginx -t -q
nginx
check_encodings
check_missing_files
check_proxy
check_languages
check_refusals
check_loopback
check_addresses
check_logs
check_stopped_server
check_quiet_connection
[ "$failures" -eq 0 ]
