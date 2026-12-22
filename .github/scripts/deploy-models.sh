#!/usr/bin/env bash
set -euo pipefail

if [ ! -e /.dockerenv ] && [ ! -e /run/.containerenv ]; then
  echo "ERROR: this script writes to /etc and /srv, run it in a disposable Debian 13 container" >&2
  exit 1
fi

deploy=$(realpath "$(dirname "$0")/../../deploy")

install_models() {
  install -d /etc/nginx/certs /etc/nginx/snippets /etc/nftables.d /etc/sysusers.d /etc/tmpfiles.d
  install -m 0755 "$deploy"/playdqmj1-* /usr/local/sbin/
  install -m 0644 "$deploy"/systemd/* /etc/systemd/system/
  install -m 0644 "$deploy/sysusers.d/playdqmj1.conf" /etc/sysusers.d/
  install -m 0644 "$deploy/tmpfiles.d/playdqmj1.conf" /etc/tmpfiles.d/
  install -m 0644 "$deploy/nginx/nginx.conf" /etc/nginx/nginx.conf
  install -m 0644 "$deploy/nginx/playdqmj1.conf" /etc/nginx/sites-available/playdqmj1.conf
  install -m 0644 "$deploy"/nginx/snippets/* /etc/nginx/snippets/
  install -m 0644 "$deploy"/nftables/cloudflare-*.nft /etc/nftables.d/
  install -m 0755 "$deploy/nftables/nftables.conf" /etc/nftables.conf
  rm -f /etc/nginx/sites-enabled/default
  ln -sf ../sites-available/playdqmj1.conf /etc/nginx/sites-enabled/playdqmj1.conf
  systemd-sysusers playdqmj1.conf
  systemd-tmpfiles --create playdqmj1.conf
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
echo "nginx, nftables and systemd accept the models"
