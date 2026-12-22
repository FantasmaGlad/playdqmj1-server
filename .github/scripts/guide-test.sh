#!/usr/bin/env bash
set -euo pipefail

if [ "$#" -ne 1 ] || [ ! -f "$1" ]; then
  echo "usage: guide-test.sh <server archive>" >&2
  exit 2
fi
if [ ! -e /run/.containerenv ] && [ ! -e /.dockerenv ] || [ ! -d /run/systemd/system ]; then
  echo "ERROR: this test installs a whole host, run it in a disposable Debian 13 container started by systemd" >&2
  exit 1
fi

scripts=$(dirname "$(realpath "$0")")
archive=$(realpath "$1")
export WORK=/opt/guide
export GNUPGHOME="$WORK/keys"
work="$WORK"
certs=/etc/nginx/certs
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

create_remote_commands() {
  cat > /usr/local/bin/curl <<'STUB'
#!/usr/bin/env bash
set -euo pipefail
output=/dev/stdout address=
arguments=("$@")
while [ "$#" -gt 0 ]; do
  case "$1" in
    --output | -o) output=$2 && shift ;;
    https://*) address=$1 ;;
  esac
  shift
done
case "$address" in
  https://github.com/*/releases/latest)
    component=${address%/releases/latest}
    printf '%s/tag/v%s' "${address%/latest}" "$(cat "/opt/guide/remote/${component##*-}/latest")"
    ;;
  https://github.com/*)
    path=${address#*playdqmj1-}
    cp "/opt/guide/remote/${path%%/*}/${path#*/download/}" "$output"
    ;;
  https://raw.githubusercontent.com/*) cp /opt/guide/remote/key.asc "$output" ;;
  https://www.cloudflare.com/*) cp "/opt/guide/remote/${address##*/}" "$output" ;;
  *) exec /usr/bin/curl "${arguments[@]}" ;;
esac
STUB
  sed '1,/bin\/cosign" <</d; /^STUB$/,$d' "$scripts/fake-release.sh" > /usr/local/bin/cosign
  chmod +x /usr/local/bin/curl /usr/local/bin/cosign
}

create_host_values() {
  openssl req -x509 -newkey ed25519 -nodes -days 2 -subj "/CN=Test origin pull CA" \
    -keyout "$WORK/pull-ca.key" -out "$certs/cloudflare-origin-pull-ca.pem" 2> /dev/null
  openssl req -x509 -newkey ed25519 -nodes -days 2 -subj "/CN=play.example.org" \
    -addext "subjectAltName=DNS:play.example.org,DNS:example.org" -keyout "$certs/origin.key" -out "$certs/origin.pem" 2> /dev/null
  openssl req -newkey ed25519 -nodes -subj "/CN=Test edge" -keyout "$WORK/edge.key" -out "$WORK/edge.csr" 2> /dev/null
  openssl x509 -req -days 2 -in "$WORK/edge.csr" -CA "$certs/cloudflare-origin-pull-ca.pem" \
    -CAkey "$WORK/pull-ca.key" -out "$WORK/edge.pem" 2> /dev/null
  head -c 2048 /dev/zero > /srv/playdqmj1/data/DamageTbl.bin
  head -c 10240 /dev/zero > /srv/playdqmj1/data/TokugiDataTbl.bin
  { printf 'EKT\0\1\0\0\0' && head -c 136 /dev/zero; } > /srv/playdqmj1/data/EnmyKindTbl.bin
}

create_network() {
  ip netns add cloudflare
  ip link add outside type veth peer name edge netns cloudflare
  ip address add 192.0.2.10/24 dev outside
  ip link set outside up
  nsenter --net=/run/netns/cloudflare ip link set edge up
  nsenter --net=/run/netns/cloudflare ip address add 192.0.2.1/24 dev edge
  nsenter --net=/run/netns/cloudflare ip address add 173.245.48.5/32 dev edge
  nsenter --net=/run/netns/cloudflare ip address add 198.51.100.7/32 dev edge
  ip route replace default via 192.0.2.1
}

request() {
  local source=$1 path=$2
  shift 2
  nsenter --net=/run/netns/cloudflare /usr/bin/curl --silent --max-time 5 --interface "$source" --cacert "$certs/origin.pem" \
    --cert "$WORK/edge.pem" --key "$WORK/edge.key" --resolve play.example.org:443:192.0.2.10 --output /dev/null \
    --write-out '%{http_code}' "$@" "https://play.example.org$path" || true
}

server_tree() {
  tar --extract --file "$archive" --directory .
  sed -i "s/\"version\": *\"[0-9.]*\"/\"version\": \"$1\"/" version.json
}

unhealthy_server_tree() {
  server_tree "$1"
  printf '#!/bin/sh\n%s\n' "$2" > playdqmj1-server
}

crashing_server_tree() {
  # shellcheck disable=SC2016
  unhealthy_server_tree "$1" 'exec perl -MIO::Socket::UNIX -e '"'"'
    my $address = $ENV{NOTIFY_SOCKET};
    $address =~ s/^@/\0/;
    IO::Socket::UNIX->new(Type => SOCK_DGRAM, Peer => $address)->send("READY=1");
    exit 1;
  '"'"
}

site_tree() {
  echo "add_header Content-Security-Policy \"default-src 'self'\" always;" > headers.conf
  echo "<p>page</p>" > site/index.html
  mkdir apex
}

publish_releases() {
  apt-get install --no-install-recommends gpg-agent > /dev/null
  mkdir -m 0700 "$GNUPGHOME"
  release=$(new_key release sign never)
  gpg --batch --armor --export "$release" > "$WORK/remote/key.asc"
  adapt "$WORK/release/deploy/playdqmj1-install" RELEASE_FINGERPRINT="$release"
  publish server 102.0.0 crashing_server_tree 102.0.0
  publish server 101.0.0 unhealthy_server_tree 101.0.0 "sqlite3 $database 'INSERT INTO schema_meta VALUES (99, 0)'; exit 1"
  publish server 100.0.0 unhealthy_server_tree 100.0.0 'exit 1'
  publish server "$version" server_tree "$version"
  publish web 1.0.0 site_tree
  apt-get purge gpg-agent > /dev/null
  sed 's/^elements = { //; s/ }$//; s/,/\n/g' "$scripts/../../deploy/nftables/cloudflare-ipv4.nft" > "$WORK/remote/ips-v4"
  sed 's/^elements = { //; s/ }$//; s/,/\n/g' "$scripts/../../deploy/nftables/cloudflare-ipv6.nft" > "$WORK/remote/ips-v6"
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

firewall_is_loaded() {
  nft list table inet playdqmj1 > /dev/null
}

check_firewall_step() {
  follow Firewall
  check "the firewall is loaded" firewall_is_loaded
  check "the firewall starts with the host" systemctl is-enabled --quiet nftables.service
  check "the return of the firewall is cancelled" test -z "$(systemctl list-timers --no-legend playdqmj1-firewall-undo.timer)"
}

check_first_installation() {
  follow "First installation"
  check "the server and the timers run" active playdqmj1-server.service playdqmj1-backup.timer playdqmj1-cloudflare.timer nginx.service
  check "the server starts with the host" systemctl is-enabled --quiet playdqmj1-server.service
  check "both components are active" test "$(playdqmj1-install --status)" = \
    "server: active $version, previous none"$'\n'"web: active 1.0.0, previous none"
  check "the backup unit writes a copy" test "$(find /var/backups/playdqmj1 -name '*.zst' | wc -l)" -ge 1
  check "the ranges unit loads the ranges" journal_says playdqmj1-cloudflare.service "the ranges have not changed, they are loaded again"
  check "nothing listens on port 80" test -z "$(ss -Hltn 'sport = :80')"
}

check_public_access() {
  check "the site answers to Cloudflare" test "$(request 173.245.48.5 /)" = 200
  check "the interface answers to Cloudflare" test "$(request 173.245.48.5 /api/v1/status)" = 200
  check "a WebSocket opens through nginx" test "$(request 173.245.48.5 /ws --http1.1 -H "Connection: Upgrade" -H "Upgrade: websocket" \
    -H "Sec-WebSocket-Version: 13" -H "Sec-WebSocket-Key: AAAAAAAAAAAAAAAAAAAAAA==")" = 101
  check "another address is refused by the firewall" test "$(request 198.51.100.7 /)" = 000
}

refused_with_return() {
  ! playdqmj1-install server "$1" && active playdqmj1-server.service && server_answers \
    && [ "$(playdqmj1-install --status | head -n 1)" = "server: active $version, previous none" ]
}

check_refused_versions() {
  local attempt
  check "a version that stops at once is refused, the former one runs" refused_with_return 100.0.0
  systemctl reset-failed playdqmj1-server.service
  for attempt in 1 2 3 4; do
    systemctl restart playdqmj1-server.service || echo "restart $attempt is refused"
  done
  check "the start limit of the service does not stop a return" refused_with_return 100.0.0
  check "a version that migrates is refused, the former one runs on its database" refused_with_return 101.0.0
  check "a version that stops again and again is refused, the former one runs" refused_with_return 102.0.0
  check "the refused database is kept for root" test \
    "$(find /var/lib/private -maxdepth 1 -name 'playdqmj1-refused-*' -printf '%u %m\n')" = "root 700"
}

check_restoration() {
  sqlite3 "$database" "CREATE TABLE written_after_the_copy(x)"
  follow Backups
  check "the server runs on the restored copy" server_answers
  check "the restored copy replaces the database" test "$(sqlite3 -readonly "$database" "SELECT COUNT(*) FROM sqlite_master WHERE name = 'written_after_the_copy'")" = 0
  check "the replaced database is kept" test "$(find /var/lib/private -path '*playdqmj1-replaced.*/playdqmj1.sqlite' | wc -l)" = 1
}

mkdir -p "$WORK/remote" "$WORK/behaviour" "$WORK/release"
tar --extract --file "$archive" --directory "$WORK/release"
cp -r "$scripts/../../deploy/." "$WORK/release/deploy/"
version=$(sed -n 's/.*"version": *"\([0-9.]*\)".*/\1/p' "$WORK/release/version.json")
echo 'APT::Get::Assume-Yes "true";' > /etc/apt/apt.conf.d/90-unattended
rm -f /usr/sbin/policy-rc.d
export DEBIAN_FRONTEND=noninteractive

# shellcheck source-path=SCRIPTDIR source=fake-release.sh
WORK="$WORK" source "$scripts/fake-release.sh"

follow Packages
create_remote_commands
publish_releases
follow Files
create_host_values
create_network
check_firewall_step
check_first_installation
check_public_access
check_refused_versions
check_restoration
[ "$failures" -eq 0 ]
