#!/usr/bin/env bash
set -euo pipefail

if ! unshare --net true 2> /dev/null; then
  echo "ERROR: this test creates network namespaces, run it as root with CAP_SYS_ADMIN and CAP_NET_ADMIN" >&2
  exit 1
fi

scripts=$(dirname "$(realpath "$0")")
deploy=$(realpath "$scripts/../../deploy")
work=$(mktemp -d)
host="playdqmj1-host-$$"
network="playdqmj1-network-$$"
servers=()
failures=0
trap 'kill "${servers[@]}" 2> /dev/null || true; ip netns delete "$host" || true; ip netns delete "$network" || true; rm -rf "$work"' EXIT

on_host() {
  nsenter --net="/run/netns/$host" "$@"
}

on_network() {
  nsenter --net="/run/netns/$network" "$@"
}

create_network() {
  ip netns add "$host"
  ip netns add "$network"
  on_host ip link add outside type veth peer name host netns "$network"
  on_host ip link set lo up
  on_host ip address add 192.0.2.10/24 dev outside
  on_host ip address add 2001:db8:0:1::10/64 dev outside nodad
  on_host ip link set outside up
  on_network ip link set lo up
  on_network ip link set host up
  for address in 192.0.2.1/24 192.0.2.50/24 173.245.48.5/32 198.51.100.7/32 10.1.2.3/32; do
    on_network ip address add "$address" dev host
  done
  for address in 2001:db8:0:1::1/64 2001:db8::1/128 2001:db8:0:1::50/64 2400:cb00::5/128 2a00:1450::7/128 fd00::7/128; do
    on_network ip address add "$address" dev host nodad
  done
  on_network ip route add 224.0.0.0/4 dev host
  on_host ip route add default via 192.0.2.1
  on_host ip -6 route add default via 2001:db8:0:1::1
}

serve() {
  local namespace=$1 protocol=$2 address=$3 port
  shift 3
  for port in "$@"; do
    nsenter --net="/run/netns/$namespace" perl "$scripts/traffic.pl" serve "$protocol" "$address" "$port" &
    servers+=("$!")
  done
}

wait_for_servers() {
  local attempt
  for ((attempt = 0; attempt < 100; attempt++)); do
    if [ "$( (on_host ss -Hltun && on_network ss -Hltun) | wc -l)" -eq "${#servers[@]}" ]; then
      return
    fi
    sleep 0.1
  done
  echo "ERROR: a server of the test does not listen" >&2
  return 1
}

load_firewall() {
  mkdir "$work/nftables.d"
  cp "$deploy"/nftables/cloudflare-*.nft "$work/nftables.d/"
  sed "s|/etc/nftables.d|$work/nftables.d|; s/limit .* log prefix \"playdqmj1 input drop/counter &/" "$deploy/nftables/nftables.conf" > "$work/nftables.conf"
  on_host nft --file "$work/nftables.conf"
}

expect() {
  local name=$1 expected=$2 where=$3 found status=0
  shift 3
  "$where" perl "$scripts/traffic.pl" probe "$@" || status=$?
  case "$status" in
    0) found=accepted ;;
    1) found=refused ;;
    *) found="error $status" ;;
  esac
  if [ "$found" = "$expected" ]; then
    echo "OK $name: $expected"
  else
    echo "ERROR $name: $found, expected $expected"
    failures=$((failures + 1))
  fi
}

check_input() {
  local expected port
  expected=${1:-}
  expect "443 from Cloudflare in IPv4" accepted on_network tcp 173.245.48.5 192.0.2.10 443
  expect "443 from Cloudflare in IPv6" accepted on_network tcp 2400:cb00::5 2001:db8:0:1::10 443
  expect "443 from another address in IPv4" "${expected:-refused}" on_network tcp 198.51.100.7 192.0.2.10 443
  expect "443 from another address in IPv6" "${expected:-refused}" on_network tcp 2a00:1450::7 2001:db8:0:1::10 443
  expect "443 from the local network" "${expected:-refused}" on_network tcp 192.0.2.50 192.0.2.10 443
  expect "SSH from the local network" accepted on_network tcp 192.0.2.50 192.0.2.10 22
  expect "SSH from another address" "${expected:-refused}" on_network tcp 198.51.100.7 192.0.2.10 22
  expect "SSH from Cloudflare" "${expected:-refused}" on_network tcp 173.245.48.5 192.0.2.10 22
  expect "SSH in IPv6" "${expected:-refused}" on_network tcp 2001:db8:0:1::50 2001:db8:0:1::10 22
  for port in 8080 8088 9090; do
    expect "$port from Cloudflare" "${expected:-refused}" on_network tcp 173.245.48.5 192.0.2.10 "$port"
    expect "$port from the local network" "${expected:-refused}" on_network tcp 192.0.2.50 192.0.2.10 "$port"
    expect "$port on the loopback interface" accepted on_host tcp 127.0.0.1 127.0.0.1 "$port"
  done
}

check_output() {
  local expected=${1:-} protocol
  expect "public address in IPv4" accepted on_host tcp 192.0.2.10 198.51.100.7 443
  expect "public address in IPv6" accepted on_host tcp 2001:db8:0:1::10 2a00:1450::7 443
  expect "machine of the local network" "${expected:-refused}" on_host tcp 192.0.2.10 192.0.2.50 443
  expect "machine of the local network in IPv6" "${expected:-refused}" on_host tcp 2001:db8:0:1::10 2001:db8:0:1::50 443
  expect "machine of another private network" "${expected:-refused}" on_host tcp 192.0.2.10 10.1.2.3 443
  expect "machine of another private network in IPv6" "${expected:-refused}" on_host tcp 2001:db8:0:1::10 fd00::7 443
  for protocol in udp tcp; do
    expect "name server in IPv4 over $protocol" accepted on_host "$protocol" 192.0.2.10 192.0.2.1 53
    expect "name server in IPv6 over $protocol" accepted on_host "$protocol" 2001:db8:0:1::10 2001:db8::1 53
    expect "port 53 of another machine over $protocol" "${expected:-refused}" on_host "$protocol" 192.0.2.10 192.0.2.50 53
  done
  expect "other port of the name server" "${expected:-refused}" on_host tcp 192.0.2.10 192.0.2.1 443
}

check_neighbours() {
  local attempt
  on_host ip neigh flush dev outside
  on_network ip neigh flush dev host
  expect "443 in IPv6 once the neighbours are forgotten" accepted on_network tcp 2400:cb00::5 2001:db8:0:1::10 443
  on_network perl "$scripts/traffic.pl" advertise "$(on_network ip -oneline link show host | cut -d : -f 1)"
  for ((attempt = 0; attempt < 20; attempt++)); do
    [ -z "$(on_host ip -6 route show default proto ra)" ] || break
    sleep 0.1
  done
  if [ -n "$(on_host ip -6 route show default proto ra)" ]; then
    echo "OK router advertisement: accepted"
  else
    echo "ERROR router advertisement: refused, expected accepted"
    failures=$((failures + 1))
  fi
}

logged() {
  on_host nft list chain inet playdqmj1 input | sed -n 's/.*counter packets \([0-9]*\) .*log prefix.*/\1/p'
}

expect_log() {
  local name=$1 expected=$2 before found
  before=$(logged)
  on_network perl "$scripts/traffic.pl" probe udp 192.0.2.50 "$3" 9999 || true
  found=$(($(logged) - before))
  if [ "$found" -eq "$expected" ]; then
    echo "OK $name: $expected packet"
  else
    echo "ERROR $name: $found packets, expected $expected"
    failures=$((failures + 1))
  fi
}

check_log() {
  expect_log "a packet that is refused reaches the log" 1 192.0.2.10
  expect_log "a broadcast is dropped before the log" 0 192.0.2.255
  expect_log "a multicast is dropped before the log" 0 224.0.0.1
}

check_ssh_rate() {
  local opened=0 attempt
  for ((attempt = 0; attempt < 12; attempt++)); do
    on_network perl "$scripts/traffic.pl" probe tcp 192.0.2.50 192.0.2.10 22 || break
    opened=$((opened + 1))
  done
  if [ "$opened" -ge 5 ] && [ "$opened" -lt 12 ]; then
    echo "OK SSH connections in a row: $opened, then refused"
  else
    echo "ERROR SSH connections in a row: $opened, expected from 5 to 11"
    failures=$((failures + 1))
  fi
}

create_network
serve "$host" tcp 0.0.0.0 22 443 8080 8088 9090
serve "$host" tcp :: 22 443 8080 8088 9090
serve "$network" tcp 0.0.0.0 53 443
serve "$network" tcp :: 53 443
serve "$network" udp 192.0.2.1 53
serve "$network" udp 192.0.2.50 53
serve "$network" udp 2001:db8::1 53
wait_for_servers
echo "Without firewall, every connection is accepted:"
check_input accepted
check_output accepted
load_firewall
echo "With the firewall:"
check_input
check_output
check_neighbours
check_log
check_ssh_rate
[ "$failures" -eq 0 ]
