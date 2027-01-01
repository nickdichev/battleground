# Sync-engine spike (plan S0): Yrs against Loro

The canvas model of [the sync-engine plan](../../docs/plans/sync-engine.md) in
both libraries, and the tests behind the numbers in
[docs/design/sync.md](../../docs/design/sync.md). Its own Cargo workspace; it
needs no herdr-core (`src/store.rs` stands in for one core's document).

| Point | Where | Run |
|---|---|---|
| 1. Convergence | `tests/converge.rs` | `cargo test --release --test converge` (`CONVERGE_CASES=5000` for more) |
| 2. Size | `tests/size.rs` | `cargo test --release --test size -- --nocapture --test-threads 1`; the 25-minute write-loop run: add `--ignored` |
| 3. Bad bytes | `tests/hostile.rs`, `examples/deep.rs` | `cargo test --release --test hostile -- --nocapture` (`HOSTILE_CASES` per set, default 6000) |
| 4. Releases | `compat/run.sh`, `tests/compat.rs`, `fixtures/` | `compat/run.sh` builds each old release and exchanges bytes both ways; it leaves `fixtures/` alone unless `REFRESH_FIXTURES=1` |
| 5. Peer ids | `tests/peer.rs` | `cargo test --release --test peer -- --nocapture` |
| 6. Nix build | `flake-check.nix` | `nix build --impure -L -f spikes/sync-engine/flake-check.nix --argstr system x86_64-linux` (from the repo root) |

Everything: `cargo test --release`, then `cargo fmt --check`.
