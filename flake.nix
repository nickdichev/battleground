{
  description = "Battleground: a canvas of terminals, and bgr, its command line";

  # The same pins as devenv.lock: bump them together.
  inputs = {
    nixpkgs.url = "github:cachix/devenv-nixpkgs/b85fb0e0ef73cf33bd9411b5cb0329e107265c8d";
    rust-overlay = {
      url = "github:oxalica/rust-overlay/cbb147b0c1ba528cf4cf888be59d4b236ed0c59f";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    # The commit libghostty-vt-sys's build.rs names (GHOSTTY_COMMIT). It would
    # fetch it itself, which a sandboxed build can't.
    ghostty = {
      url = "github:ghostty-org/ghostty/58deb5fb92503433c9da25047f9e7932b0ef1a2c";
      flake = false;
    };
  };

  outputs =
    { self, nixpkgs, rust-overlay, ghostty }:
    let
      inherit (nixpkgs) lib;
      eachSystem = f: lib.genAttrs [ "aarch64-darwin" "x86_64-linux" "aarch64-linux" ] (system: f (import nixpkgs { inherit system; overlays = [ rust-overlay.overlays.default ]; }));
    in
    {
      packages = eachSystem (
        pkgs:
        let
          toolchain = pkgs.rust-bin.stable."1.100.1".minimal;
          rustPlatform = pkgs.makeRustPlatform { cargo = toolchain; rustc = toolchain; };
          common = {
            version = "0.0.1-${self.shortRev or self.dirtyShortRev or "dirty"}";
            src = lib.fileset.toSource {
              root = ./.;
              fileset = lib.fileset.unions [ ./Cargo.toml ./Cargo.lock ./src ./crates ];
            };
            cargoLock = {
              lockFile = ./Cargo.lock;
              allowBuiltinFetchGit = true;
            };
            # The tests start herdr-core; run them with cargo in the dev shell.
            doCheck = false;
          };
          bgr = rustPlatform.buildRustPackage (
            common
            // {
              pname = "bgr";
              # rusqlite (the old daemon's cards, read once) links the system's.
              nativeBuildInputs = [ pkgs.pkg-config ];
              buildInputs = [ pkgs.sqlite ];
              cargoBuildFlags = [ "-p" "battleground-cli" ];
              meta.mainProgram = "bgr";
            }
          );
          battleground = rustPlatform.buildRustPackage (
            common
            // {
              pname = "battleground";
              cargoBuildFlags = [ "-p" "battleground" ];
              nativeBuildInputs = [
                pkgs.pkg-config
                pkgs.zig_0_17
                # The zig build runs `xcrun nmedit`; xcrun falls back to PATH.
                (pkgs.runCommand "nmedit-only" { } ''
                  mkdir -p $out/bin
                  ln -s ${pkgs.cctools}/bin/nmedit $out/bin/nmedit
                '')
              ];
              buildInputs = [
                pkgs.apple-sdk_15
                pkgs.sqlite
              ];
              # Zig is only a tool for libghostty-vt-sys here.
              dontUseZigConfigure = true;
              dontUseZigBuild = true;
              dontUseZigCheck = true;
              dontUseZigInstall = true;
              # Copied: zig writes next to the source.
              preBuild = ''
                cp -r ${ghostty} $TMPDIR/ghostty
                chmod -R u+w $TMPDIR/ghostty
                export GHOSTTY_SOURCE_DIR=$TMPDIR/ghostty
              '';
              env.GHOSTTY_ZIG_SYSTEM_DIR = pkgs.callPackage "${ghostty}/build.zig.zon.nix" { };
              meta = {
                mainProgram = "battleground";
                platforms = [ "aarch64-darwin" ];
              };
            }
          );
        in
        { inherit bgr; default = bgr; }
        // lib.optionalAttrs pkgs.stdenv.isDarwin {
          inherit battleground;
          default = battleground;
        }
      );
    };
}
