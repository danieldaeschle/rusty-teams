#!/usr/bin/env bash
# Cargo runs every Linux binary through this, see .cargo/config.toml. Only test binaries under WSL with
# mirrored networking are treated differently: there Windows checks every bind(), about 13 ms each, on
# one thread for all of them. WebRTC binds many ports per connection, so call tests that run in parallel
# hit their time limits. They get a network of their own: localhost and one virtual adapter, no internet.
set -u

isTest=false
[[ "$(basename "$1")" =~ -[0-9a-f]{16}$ ]] && isTest=true

# Tests that are ignored by default may need the real network.
for argument in "$@"; do
  [[ "$argument" == --ignored || "$argument" == --include-ignored ]] && isTest=false
done

in_own_network() {
  unshare --map-root-user --net sh -c '
    ip link set lo up &&
      ip link add test0 type veth peer name test1 &&
      ip addr add 10.99.0.1/24 dev test0 &&
      ip link set test0 up &&
      ip link set test1 up || exit 1
    user=$1 group=$2
    shift 2
    exec unshare --user --map-user="$user" --map-group="$group" -- "$@"
  ' sh "$(id -u)" "$(id -g)" "$@"
}

if $isTest && [ -e /sys/class/net/loopback0 ] && in_own_network true 2>/dev/null; then
  in_own_network "$@"
  exit
fi
exec "$@"
