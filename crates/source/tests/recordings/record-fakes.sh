#!/usr/bin/env bash
# Re-make the recordings of the fake (fleet, desk, deploys): each fake plays
# on a local port and `bg-fake-source --record` records it, as it would a
# real source (docs/testing.md, "Source recordings"). Needs no herdr-core and
# reads no real config: BG_CONFIG is a temp file naming only the fakes.
#
#   cargo build -p battleground-source --features fake --bin bg-fake-source
#   crates/source/tests/recordings/record-fakes.sh [path/to/bg-fake-source]
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
bin="${1:-$here/../../../../target/debug/bg-fake-source}"
[[ -x "$bin" ]] || { echo "no $bin; build it first (see the top of this script)" >&2; exit 1; }
tmp="$(mktemp -d)"
pids=()
trap 'kill "${pids[@]}" 2>/dev/null || true; rm -rf "$tmp"' EXIT
port() { echo $((40000 + RANDOM % 20000)); }
pd=$(port) pp=$((pd + 1)) pf=$((pd + 2))
cat > "$tmp/config.kdl" <<EOF
source "desk" url="ws://127.0.0.1:$pd/desk/socket/websocket" topic="queue"
source "deploy" url="ws://127.0.0.1:$pp/deploy/socket/websocket" topic="deploys"
source "portal" url="ws://127.0.0.1:$pf/fleet/socket/websocket"
EOF
unset BG_HOSTS
"$bin" --desk --play --listen "127.0.0.1:$pd" 2>"$tmp/desk.log" & pids+=($!)
"$bin" --deploys --play --listen "127.0.0.1:$pp" 2>"$tmp/deploys.log" & pids+=($!)
"$bin" --play --listen "127.0.0.1:$pf" 2>"$tmp/fleet.log" & pids+=($!)
sleep 1
# Long enough for one step of each player: desk files an item every 20 s,
# deploys moves a deployment every 10 s, the fleet demo ends its live run
# after 8 s and plays a run of about 6 s.
BG_CONFIG="$tmp/config.kdl" "$bin" --record "$here/desk-fake.rec" --source desk --for 22 --from "the fake: bg-fake-source --desk --play" &
r1=$!
BG_CONFIG="$tmp/config.kdl" "$bin" --record "$here/deploys-fake.rec" --source deploy --for 12 --from "the fake: bg-fake-source --deploys --play" &
r2=$!
BG_CONFIG="$tmp/config.kdl" "$bin" --record "$here/fleet-fake.rec" --source portal --for 17 --from "the fake: bg-fake-source --play" &
r3=$!
wait "$r1" "$r2" "$r3"
