#!/usr/bin/env bash
set -euo pipefail

if [ "$#" -ne 1 ] || [ ! -f "$1" ]; then
  echo "usage: guide-test.sh <server archive>" >&2
  exit 2
fi

# shellcheck source-path=SCRIPTDIR source=guide-bench.sh
source "$(dirname "$(realpath "$0")")/guide-bench.sh"

archive=$(realpath "$1")
export GNUPGHOME="$WORK/keys"
work="$WORK"
certs=/etc/nginx/certs

create_remote_commands() {
  cat > /usr/local/bin/curl <<'STUB'
#!/usr/bin/env bash
set -euo pipefail
output=/dev/stdout address=
arguments=("$@")
while [ "$#" -gt 0 ]; do
  case "$1" in
    --output | -o) output=$2 && shift ;;
    -*O) output= ;;
    https://*) address=$1 ;;
  esac
  shift
done
output=${output:-${address##*/}}
case "$address" in
  https://github.com/*/releases/latest)
    component=${address%/releases/latest}
    printf '%s/tag/v%s' "${address%/latest}" "$(cat "/opt/guide/remote/${component##*-}/latest")"
    ;;
  https://github.com/*)
    path=${address#*playdqmj1-}
    cp "/opt/guide/remote/${path%%/*}/${path#*/download/}" "$output"
    ;;
  https://raw.githubusercontent.com/* | https://security.dqmj1.wiki/release.asc) cp /opt/guide/remote/key.asc "$output" ;;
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
    -addext "subjectAltName=DNS:play.example.org" -keyout "$certs/origin.key" -out "$certs/origin.pem" 2> /dev/null
  openssl req -newkey ed25519 -nodes -subj "/CN=Test edge" -keyout "$WORK/edge.key" -out "$WORK/edge.csr" 2> /dev/null
  openssl x509 -req -days 2 -in "$WORK/edge.csr" -CA "$certs/cloudflare-origin-pull-ca.pem" \
    -CAkey "$WORK/pull-ca.key" -out "$WORK/edge.pem" 2> /dev/null
  create_tables /srv/playdqmj1/data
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

migrating_server_tree() {
  unhealthy_server_tree "$1" "sqlite3 $database 'INSERT INTO schema_meta VALUES (99, 0)' 2> /dev/null
exec perl \"\$(dirname \"\$0\")/answer.pl\" $1"
  cat > answer.pl <<'PERL'
use strict;
use IO::Socket::INET;
use IO::Socket::UNIX;
my ($version) = @ARGV;
my ($revision) = do { local (@ARGV, $/) = '/srv/playdqmj1/current/server/version.json'; <> } =~ /"revision": *"(.{7})/;
my $server = IO::Socket::INET->new(LocalAddr => '127.0.0.1:9090', Listen => 16, ReuseAddr => 1, Timeout => 5) or die $!;
(my $address = $ENV{NOTIFY_SOCKET}) =~ s/^@/\0/;
my $systemd = IO::Socket::UNIX->new(Type => SOCK_DGRAM, Peer => $address) or die $!;
$systemd->send('READY=1');
while (1) {
  my $client = $server->accept;
  $systemd->send('WATCHDOG=1');
  next unless $client;
  <$client>;
  my $status = -e '/srv/playdqmj1/data/answers' ? '200 OK' : '503 Service Unavailable';
  print $client "HTTP/1.0 $status\r\n\r\nplaydqmj1_build_info{version=\"$version\",revision=\"$revision\"} 1\n";
  shutdown $client, 1;
  1 while <$client>;
}
PERL
}

site_tree() {
  echo "add_header Content-Security-Policy \"default-src 'self'\" always;" > headers.conf
  echo "<p>page</p>" > site/index.html
}

publish_releases() {
  apt-get install --no-install-recommends gpg-agent > /dev/null
  mkdir -m 0700 "$GNUPGHOME"
  release=$(new_key release sign never)
  gpg --batch --armor --export "$release" > "$WORK/remote/key.asc"
  adapt "$WORK/release/deploy/playdqmj1-install" RELEASE_FINGERPRINT="$release"
  publish server 103.0.0 migrating_server_tree 103.0.0
  publish server 102.0.0 crashing_server_tree 102.0.0
  publish server 101.0.0 unhealthy_server_tree 101.0.0 "sqlite3 $database 'INSERT INTO schema_meta VALUES (99, 0)'; exit 1"
  publish server 100.0.0 unhealthy_server_tree 100.0.0 'exit 1'
  publish_with_another_identity 105.0.0
  publish server "$version" server_tree "$version"
  publish web 1.0.0 site_tree
  apt-get purge gpg-agent > /dev/null
  sed 's/^elements = { //; s/ }$//; s/,/\n/g' "$scripts/../../deploy/nftables/cloudflare-ipv4.nft" > "$WORK/remote/ips-v4"
  sed 's/^elements = { //; s/ }$//; s/,/\n/g' "$scripts/../../deploy/nftables/cloudflare-ipv6.nft" > "$WORK/remote/ips-v6"
}

firewall_is_loaded() {
  nft list table inet playdqmj1 > /dev/null
}

verify_with_notes() {
  local notes="$WORK/notes.md"
  sed -e "s|@VERSION@|$1|g" -e "s|@REPOSITORY@|FantasmaGlad/playdqmj1-server|g" "$scripts/../release/notes.md" > "$notes"
  rm -rf "$WORK/download"
  mkdir "$WORK/download"
  (cd "$WORK/download" && bash -euo pipefail -c "$("$scripts/guide-commands.sh" Verification "$notes")")
}

publish_with_another_identity() {
  local directory="$WORK/remote/server/v$1"
  publish server "$1" server_tree "$1"
  sed -i 's/release.yml/ci.yml/' "$directory"/*.sigstore.json
  (cd "$directory" && sha256sum -- playdqmj1-* > SHA256SUMS)
  sign server "$1" "$release"
}

check_notes() {
  local outcome
  check "the commands of the release notes accept a release" verify_with_notes "$version"
  outcome=$(verify_with_notes 105.0.0 2>&1) && outcome=accepted
  check "they refuse an attestation of another workflow" test "$(tail -n 1 <<< "$outcome")" = "Error: none of the expected identities matched"
}

check_listeners() {
  local listeners
  listeners=$(ss -Hltn '( sport = :8080 or sport = :8088 or sport = :9090 )' | awk '{print $4}' | sort | paste -sd ' ')
  check "the server and the local site listen on the loopback interface only" test "$listeners" = "127.0.0.1:8080 127.0.0.1:8088 127.0.0.1:9090"
}

main_process() {
  systemctl show --property=MainPID --value playdqmj1-server.service
}

check_watchdog() {
  local frozen attempt
  frozen=$(main_process)
  kill -STOP "$frozen"
  for ((attempt = 0; attempt < 60; attempt++)); do
    [ "$(main_process)" = "$frozen" ] || [ "$(main_process)" = 0 ] || break
    sleep 1
  done
  check "a server that no longer responds is seen by the watchdog" journal_says playdqmj1-server.service "Watchdog timeout"
  check "it is replaced" test "$(main_process)" != "$frozen"
  check "the server answers again" server_answers
}

rotate_logs() {
  printf 'logrotate state -- version 2\n"/var/log/nginx/access.log" 2020-1-1-0:0:0\n"/var/log/nginx/error.log" 2020-1-1-0:0:0\n' \
    > /var/lib/logrotate/status
  systemctl start logrotate.service && [ "$(systemctl show --property=ConditionResult --value logrotate.service)" = yes ]
}

rotate_on_battery() {
  install -d /etc/systemd/system/logrotate.service.d
  printf '[Unit]\nConditionACPower=\n' > /etc/systemd/system/logrotate.service.d/battery.conf
  systemctl daemon-reload
}

check_rotation() {
  local stranger
  rotate_on_battery
  check "the logs rotate under systemd" rotate_logs
  check "the former log is kept" test -s /var/log/nginx/access.log.1
  request 173.245.48.5 /after-rotation > /dev/null
  check "nginx writes to the new log" grep -q "GET /after-rotation" /var/log/nginx/access.log
  systemctl stop nginx.service
  sleep 600 &
  stranger=$!
  echo "$stranger" > /run/nginx.pid
  check "the logs rotate while nginx is stopped" rotate_logs
  check "the process that a stale file names is left alone" kill -0 "$stranger"
  kill "$stranger"
  rm /run/nginx.pid
  systemctl start nginx.service
}

ssh_opens() {
  nsenter --net=/run/netns/cloudflare perl "$scripts/traffic.pl" probe tcp 198.51.100.7 192.0.2.10 22
}

set_local_network() {
  sed -i 's|^define LAN4 = .*|define LAN4 = 198.51.100.0/24|' /etc/nftables.conf
}

refresh_every_second() {
  local directory=/etc/systemd/system/playdqmj1-cloudflare.timer.d
  install -d "$directory"
  printf '[Timer]\nOnCalendar=\nOnCalendar=*:*:*\nRandomizedDelaySec=0\nAccuracySec=1ms\n' > "$directory/often.conf"
  mkdir -p /etc/systemd/system/playdqmj1-cloudflare.service.d
  printf '[Unit]\nStartLimitIntervalSec=0\n' > /etc/systemd/system/playdqmj1-cloudflare.service.d/often.conf
  systemctl daemon-reload
  systemctl restart playdqmj1-cloudflare.timer
}

range_is_loaded() {
  local attempt
  for ((attempt = 0; attempt < 20; attempt++)); do
    ! nft list set inet playdqmj1 cloudflare_ipv4 | grep -qF "$1" || return 0
    sleep 1
  done
  return 1
}

check_update() {
  local server update
  perl "$scripts/traffic.pl" serve tcp 192.0.2.10 22 &
  server=$!
  set_local_network
  systemctl reload nftables.service
  refresh_every_second
  echo 198.41.0.0/20 >> "$WORK/remote/ips-v4"
  check "the ranges are refreshed before the update" range_is_loaded 198.41.0.0/20
  check "SSH opens from the local network" ssh_opens
  update=$("$scripts/guide-commands.sh" "Update of the files")
  (cd "$WORK/release" && bash -euxo pipefail -c "$(head -n 2 <<< "$update")")
  follow Files
  echo 198.41.16.0/20 >> "$WORK/remote/ips-v4"
  sleep 5
  check "SSH opens while the files hold the documentation values" ssh_opens
  set_local_network
  sed -i 's|^define LAN6 = .*|define LAN6 = 2001:db8:1::/48|' /etc/nftables.conf
  follow Firewall
  check "the values that were set are loaded" grep -qF "ip6 daddr 2001:db8:1::/48" <(nft list chain inet playdqmj1 output)
  check "the removal of the firewall is cancelled again" test -z "$(systemctl list-timers --no-legend playdqmj1-firewall-undo.timer)"
  check "SSH opens once the values are set" ssh_opens
  (cd "$WORK/release" && bash -euxo pipefail -c "$(tail -n +3 <<< "$update")")
  check "the refresh runs again after the update" range_is_loaded 198.41.16.0/20
  check "SSH opens after the update" ssh_opens
  rm -r /etc/systemd/system/playdqmj1-cloudflare.timer.d /etc/systemd/system/playdqmj1-cloudflare.service.d
  systemctl daemon-reload
  systemctl restart playdqmj1-cloudflare.timer
  kill "$server"
}

check_order() {
  local unit
  for unit in playdqmj1-server playdqmj1-backup nginx; do
    check "the return precedes $unit at start" \
      grep -qw "$unit.service" <(systemctl show --property=Before --value playdqmj1-resume.service)
  done
}

check_firewall_step() {
  follow Firewall
  check "the firewall is loaded" firewall_is_loaded
  check "the firewall starts with the host" systemctl is-enabled --quiet nftables.service
  check "the return of the firewall is cancelled" test -z "$(systemctl list-timers --no-legend playdqmj1-firewall-undo.timer)"
}

check_missing_name() {
  local outcome
  outcome=$(playdqmj1-install server 2>&1) && outcome=accepted
  check "a host without the name of the game is refused" grep -qF "does not set PLAYDQMJ1_SERVER_NAME" <<< "$outcome"
  install -d /etc/playdqmj1
  echo PLAYDQMJ1_SERVER_NAME=play.example.org > /etc/playdqmj1/server.env
}

check_first_installation() {
  follow "First installation"
  check "the server and the timers run" active playdqmj1-server.service playdqmj1-backup.timer playdqmj1-cloudflare.timer nginx.service
  check "the server starts with the host" systemctl is-enabled --quiet playdqmj1-server.service
  check "an interrupted activation is undone when the host starts" systemctl is-enabled --quiet playdqmj1-resume.service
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
  local truncated=/var/backups/playdqmj1/playdqmj1-99991231T235959.000Z.sqlite.zst process
  sqlite3 "$database" "CREATE TABLE written_after_the_copy(x)"
  head -c 100 "$(find /var/backups/playdqmj1 -name '*.zst' | sort | tail -n 1)" > "$truncated"
  process=$(main_process)
  check "a restoration from a truncated copy fails" test "$(paste_commands Backups > "$WORK/pasted" 2>&1 || echo refused)" = refused
  check "the truncated copy is named" grep -qF "$truncated could not be prepared" "$WORK/pasted"
  check "the server is not stopped" test "$(main_process)" = "$process"
  check "the database is left as it is" test "$(sqlite3 -readonly "$database" "SELECT COUNT(*) FROM sqlite_master WHERE name = 'written_after_the_copy'")" = 1
  check "nothing is left of the refused copy" test -z "$(find /var/lib/private -maxdepth 1 \( -name '.playdqmj1-restore.*' -o -name 'playdqmj1-replaced-*' \))"
  rm "$truncated"
  check "the commands of the guide restore the newest copy" paste_commands Backups
  check "the server runs on the restored copy" server_answers
  check "the restored copy replaces the database" test "$(sqlite3 -readonly "$database" "SELECT COUNT(*) FROM sqlite_master WHERE name = 'written_after_the_copy'")" = 0
  check "the replaced database is kept" test "$(find /var/lib/private -path '*playdqmj1-replaced-*/playdqmj1.sqlite' | wc -l)" = 1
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
check_notes
follow Files
create_host_values
create_network
check_firewall_step
check_missing_name
check_first_installation
check_listeners
check_watchdog
check_public_access
check_rotation
check_update
check_order
check_refused_versions
check_restoration
[ "$failures" -eq 0 ]
