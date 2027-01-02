# Point 6: builds the spike the way the repo's flake builds bgr (crane, the flake's pinned
# Rust 1.100.1, inside the Nix sandbox, crates vendored from Cargo.lock), and runs its tests.
#
#   nix build --impure -L -f spikes/sync-engine/flake-check.nix --argstr system x86_64-linux
#   nix eval --impure --raw -f spikes/sync-engine/flake-check.nix --argstr system aarch64-darwin drvPath
#
# The second only evaluates: building it needs an aarch64-darwin builder (the Mac).
{
  system ? builtins.currentSystem,
  repo ? builtins.getFlake "git+file://${toString ../..}",
}:
let
  inherit (repo.inputs) nixpkgs rust-overlay crane;
  pkgs = import nixpkgs {
    inherit system;
    overlays = [ rust-overlay.overlays.default ];
  };
  inherit (pkgs) lib;
  craneLib = (crane.mkLib pkgs).overrideToolchain (p: p.rust-bin.stable."1.100.1".minimal);
  src = lib.fileset.toSource {
    root = ./.;
    fileset = lib.fileset.unions [
      ./Cargo.toml
      ./Cargo.lock
      ./src
      ./tests
      ./examples
      ./fixtures
    ];
  };
  common = {
    inherit src;
    pname = "sync-engine-spike";
    version = "0.0.1";
    strictDeps = true;
    cargoExtraArgs = "--locked";
    CARGO_PROFILE = "release";
  };
in
craneLib.buildPackage (
  common
  // {
    cargoArtifacts = craneLib.buildDepsOnly common;
    # The tests, fewer cases than by hand; the slow write-loop test stays ignored.
    doCheck = true;
    CONVERGE_CASES = "256";
    HOSTILE_CASES = "1000";
    cargoTestExtraArgs = "-- --test-threads 4";
  }
)
