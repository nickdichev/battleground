#!/usr/bin/env bash
# Re-make the recordings of the fake (fleet, desk, deploys): `bg-fake-source
# --record` records each fake as a command source (`bg-fake-source … --play
# --stdio`), as it would a real one, with --keep-text so the files keep the
# fake's own words (docs/testing.md, "Source recordings"). --keep-text works
# only for a command source running bg-fake-source; a real source's text is
# always replaced. Needs no herdr-core and reads no real config: BG_CONFIG is
# a temp file naming only the fakes.
#
#   cargo build -p battleground-source --features fake --bin bg-fake-source
#   crates/source/tests/recordings/record-fakes.sh [path/to/bg-fake-source]
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
bin="${1:-$here/../../../../target/debug/bg-fake-source}"
[[ -x "$bin" ]] || { echo "no $bin; build it first (see the top of this script)" >&2; exit 1; }
bin="$(cd "$(dirname "$bin")" && pwd)/$(basename "$bin")"
[[ "$bin" != *[[:space:]]* ]] || { echo "command= is split on white space: $bin" >&2; exit 1; }
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
cat > "$tmp/config.kdl" <<EOF
source "desk" command="$bin --desk --play --stdio" topic="queue"
source "deploy" command="$bin --deploys --play --stdio" topic="deploys"
source "portal" command="$bin --play --stdio"
EOF
unset BG_HOSTS
# Long enough for one step of each player: desk files an item every 20 s,
# deploys moves a deployment every 10 s, the fleet demo ends its live run
# after 8 s, plays a run of about 6 s, and 3 s later begins the next.
BG_CONFIG="$tmp/config.kdl" "$bin" --record "$here/desk-fake.rec" --source desk --for 22 --keep-text --from "the fake: bg-fake-source --desk --play" &
r1=$!
BG_CONFIG="$tmp/config.kdl" "$bin" --record "$here/deploys-fake.rec" --source deploy --for 12 --keep-text --from "the fake: bg-fake-source --deploys --play" &
r2=$!
BG_CONFIG="$tmp/config.kdl" "$bin" --record "$here/fleet-fake.rec" --source portal --for 19 --keep-text --from "the fake: bg-fake-source --play" &
r3=$!
wait "$r1" "$r2" "$r3"
