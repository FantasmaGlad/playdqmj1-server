#!/usr/bin/env bash
set -euo pipefail

if [ ! -e /.dockerenv ] && [ ! -e /run/.containerenv ]; then
  echo "ERROR: this script writes to /etc and /srv, run it in a disposable Debian 13 container" >&2
  exit 1
fi

scripts=$(dirname "$(realpath "$0")")
deploy=$(realpath "$scripts/../../deploy")

install_models() {
  local commands
  commands=$("$scripts/guide-commands.sh" Files)
  (cd "$deploy/.." && bash -euo pipefail -c "$commands")
}

check_exposure() {
  local unit=$1 limit=$2 report
  if report=$(systemd-analyze security --offline=true --no-pager --threshold="$limit" "/etc/systemd/system/$unit"); then
    echo "OK exposure of $unit, limit $limit out of 100: $(grep -oE '[0-9]+\.[0-9]+ [A-Z]+' <<< "$report") out of 10"
  else
    echo "ERROR exposure of $unit, above the limit of $limit out of 100:"
    echo "$report"
    return 1
  fi
}

create_certificates() {
  local certs=/etc/nginx/certs
  openssl req -x509 -newkey ed25519 -nodes -days 2 -subj "/CN=Test origin pull CA" \
    -keyout "$certs/pull-ca.key" -out "$certs/cloudflare-origin-pull-ca.pem" 2> /dev/null
  openssl req -x509 -newkey ed25519 -nodes -days 2 -subj "/CN=play.example.org" \
    -addext "subjectAltName=DNS:play.example.org,DNS:example.org,DNS:www.example.org" \
    -keyout "$certs/origin.key" -out "$certs/origin.pem" 2> /dev/null
  openssl req -newkey ed25519 -nodes -subj "/CN=Test edge" \
    -keyout "$certs/edge.key" -out "$certs/edge.csr" 2> /dev/null
  openssl x509 -req -days 2 -in "$certs/edge.csr" -CA "$certs/cloudflare-origin-pull-ca.pem" \
    -CAkey "$certs/pull-ca.key" -out "$certs/edge.pem" 2> /dev/null
}

create_release() {
  local tree=/srv/playdqmj1/releases
  mkdir -p "$tree/web/1.0.0/site" "$tree/web/1.0.0/apex" "$tree/server/1.0.0"
  echo "add_header Content-Security-Policy \"default-src 'self'\" always;" > "$tree/web/1.0.0/headers.conf"
  install -m 0755 /bin/true "$tree/server/1.0.0/playdqmj1-server"
  ln -sfn "$tree/web/1.0.0" /srv/playdqmj1/current/web
  ln -sfn "$tree/server/1.0.0" /srv/playdqmj1/current/server
}

install_models
create_certificates
create_release
nginx -t
nft --check --file /etc/nftables.conf
systemd-analyze verify /etc/systemd/system/playdqmj1-*.service /etc/systemd/system/playdqmj1-*.timer
check_exposure playdqmj1-server.service 9
check_exposure playdqmj1-backup.service 15
check_exposure playdqmj1-resume.service 15
check_exposure playdqmj1-cloudflare.service 27
echo "nginx, nftables and systemd accept the models"
