#!/usr/bin/env bash
# Point 4: bytes from the previous library releases load in the current one, and the reverse.
# Builds src/bin/compat.rs against the current release and each release under compat/, then
# exchanges snapshots and deltas both ways and compares each side's canonical JSON.
# Leaves the tracked fixtures/ alone (their bytes differ on every run); set REFRESH_FIXTURES=1 to
# rewrite them (the old releases' bytes, which tests/compat.rs loads offline).
set -euo pipefail
cd "$(dirname "$0")/.."
export CARGO_TARGET_DIR=$PWD/compat/target
cargo build -q --release --bin compat
cur=$CARGO_TARGET_DIR/release/compat
W=$(mktemp -d)
trap 'rm -rf "$W"' EXIT
fail=0
check() { # name expected.json actual-command...
  local name=$1 want=$2; shift 2
  if out=$("$@" 2>&1) && [ "$out" = "$(cat "$want")" ]; then echo "  ok    $name"; else echo "  FAIL  $name: ${out:0:200}"; fail=1; fi
}
mkdir -p fixtures
for dir in compat/*/; do
  [ -f "$dir/Cargo.toml" ] || continue
  rel=$(basename "$dir")
  (cd "$dir" && cargo build -q --release)
  old=$CARGO_TARGET_DIR/release/compat-${rel//./-}
  case $rel in yrs-*) libs="yrs-v1 yrs-v2" ;; loro-*) libs="loro" ;; esac
  for lib in $libs; do
    echo "$rel <-> current, $lib"
    "$old" write "$lib" "$W/old" && "$cur" write "$lib" "$W/new"
    if cmp -s "$W/old.bin" "$W/new.bin"; then echo "  same bytes for the same edits"; else echo "  different bytes for the same edits ($(stat -c%s "$W/old.bin") vs $(stat -c%s "$W/new.bin") B)"; fi
    check "old snapshot read by current" "$W/old.json" "$cur" read "$lib" "$W/old.bin"
    check "current snapshot read by old" "$W/new.json" "$old" read "$lib" "$W/new.bin"
    check "both wrote the same document" "$W/old.json" cat "$W/new.json"
    "$cur" more "$lib" "$W/old.bin" "$W/new2"
    check "current edits old's copy; old reads the snapshot" "$W/new2.json" "$old" read "$lib" "$W/new2.bin"
    check "current's delta merged into old's own copy by old" "$W/new2.json" "$old" merge "$lib" "$W/old.bin" "$W/new2.delta"
    "$old" more "$lib" "$W/new.bin" "$W/old2"
    check "old edits current's copy; current reads the snapshot" "$W/old2.json" "$cur" read "$lib" "$W/old2.bin"
    check "old's delta merged into current's own copy by current" "$W/old2.json" "$cur" merge "$lib" "$W/new.bin" "$W/old2.delta"
    if [ "${REFRESH_FIXTURES:-0}" = 1 ]; then
      cp "$W/old.bin" "fixtures/$rel.$lib.bin"
      cp "$W/old.json" "fixtures/$rel.$lib.json"
    fi
  done
done
exit $fail
