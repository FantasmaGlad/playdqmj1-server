#!/usr/bin/env bash
set -euo pipefail

if [ "$#" -ne 2 ]; then
  echo "usage: host-test.sh <debian image> <server archive>" >&2
  exit 2
fi

repository=$(realpath "$(dirname "$0")/../..")
image=$1
archive=$2
prepare="apt-get update -qq && apt-get install -y -qq --no-install-recommends dbus iproute2 openssl systemd systemd-sysv > /dev/null"
container=$(podman run --detach --privileged --systemd=always ${NETWORK:+--network="$NETWORK"} "$image" \
  bash -c "$prepare && exec /lib/systemd/systemd")
trap 'podman rm --force --time 0 "$container" > /dev/null' EXIT

wait_for_host() {
  local attempt state
  for ((attempt = 0; attempt < 150; attempt++)); do
    state=$(podman exec "$container" systemctl is-system-running 2> /dev/null) || true
    if [[ "$state" = running || "$state" = degraded ]]; then
      return
    fi
    sleep 2
  done
  podman logs "$container" >&2
  echo "ERROR: the container did not start systemd" >&2
  return 1
}

wait_for_host
podman cp "$repository/." "$container:/source"
podman cp "$archive" "$container:/root/server.tar.gz"
podman exec "$container" /source/.github/scripts/guide-test.sh /root/server.tar.gz
podman exec "$container" /source/.github/scripts/firewall-test.sh
