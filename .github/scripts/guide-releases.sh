#!/usr/bin/env bash
set -euo pipefail

scripts=$(dirname "$(realpath "${BASH_SOURCE[0]}")")
archive=${archive:?names the server archive}
version=${version:?names its version}
database=${database:?names the database of the server}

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
  answering_server_tree "$1"
  sed -i "1a sqlite3 $database 'INSERT INTO schema_meta VALUES (99, 0)' 2> /dev/null" playdqmj1-server
}

answering_server_tree() {
  unhealthy_server_tree "$1" "exec perl \"\$(dirname \"\$0\")/answer.pl\" $1"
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
  publish server 104.0.0 answering_server_tree 104.0.0
  publish server 103.0.0 migrating_server_tree 103.0.0
  publish server 102.0.0 crashing_server_tree 102.0.0
  publish server 101.0.0 unhealthy_server_tree 101.0.0 "sqlite3 $database 'INSERT INTO schema_meta VALUES (99, 0)'; exit 1"
  publish server 100.0.0 unhealthy_server_tree 100.0.0 'exit 1'
  publish_with_another_identity 105.0.0
  publish server "$version" server_tree "$version"
  publish web 1.1.0 site_tree
  publish web 1.0.0 site_tree
  apt-get purge gpg-agent > /dev/null
  sed 's/^elements = { //; s/ }$//; s/,/\n/g' "$scripts/../../deploy/nftables/cloudflare-ipv4.nft" > "$WORK/remote/ips-v4"
  sed 's/^elements = { //; s/ }$//; s/,/\n/g' "$scripts/../../deploy/nftables/cloudflare-ipv6.nft" > "$WORK/remote/ips-v6"
}
