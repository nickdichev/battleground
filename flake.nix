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
            # No commit in it: only a change to the code rebuilds the app.
            version = "0.0.1";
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
          infoPlist = pkgs.writeText "Info.plist" (
            lib.generators.toPlist { escape = true; } {
              CFBundleName = "Battleground";
              CFBundleDisplayName = "Battleground";
              CFBundleIdentifier = "dev.battleground.app";
              CFBundleExecutable = "Battleground";
              CFBundlePackageType = "APPL";
              CFBundleShortVersionString = "0.0.1";
              CFBundleVersion = "1";
              LSMinimumSystemVersion = "14.0";
              LSArchitecturePriority = [ "arm64" ];
              LSRequiresNativeExecution = true;
              NSHighResolutionCapable = true;
            }
          );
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
          app = rustPlatform.buildRustPackage (
            common
            // {
              pname = "battleground-unwrapped";
              # bgr too: the app looks for it beside itself.
              cargoBuildFlags = [ "-p" "battleground" "-p" "battleground-cli" ];
              nativeBuildInputs = [
                pkgs.pkg-config
                pkgs.zig_0_17
                # The zig build runs `libtool` and `xcrun nmedit` (xcrun falls
                # back to PATH). Just those two, not cctools' ar and ld.
                (pkgs.runCommand "ghostty-cctools" { } ''
                  mkdir -p $out/bin
                  ln -s ${pkgs.cctools}/bin/{nmedit,libtool} $out/bin/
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
                # gpui_platform_apple's build.rs looks for ../gpui before it falls
                # back to `cargo metadata`, which can't work on vendored crates.
                ln -s gpui-0.3.0 $NIX_BUILD_TOP/cargo-vendor-dir/gpui
              '';
              env.GHOSTTY_ZIG_SYSTEM_DIR = pkgs.callPackage "${ghostty}/deps/packages.nix" { };
              meta = {
                mainProgram = "battleground";
                platforms = [ "aarch64-darwin" ];
              };
            }
          );
          # The app for Finder and Spotlight, apart so it builds in seconds.
          battleground = pkgs.runCommandCC "battleground-0.0.1" { meta = app.meta; } ''
            contents=$out/Applications/Battleground.app/Contents
            mkdir -p $contents/MacOS $out/bin
            ln -s ${app}/bin/{battleground,bgr} $out/bin/
            cp ${infoPlist} $contents/Info.plist
            $CC -O2 -Wall -Werror '-DAPP="${app}/bin/battleground"' ${./nix/launcher.c} -o $contents/MacOS/Battleground
          '';
        in
        { inherit bgr; default = bgr; }
        // lib.optionalAttrs pkgs.stdenv.isDarwin {
          inherit battleground;
          default = battleground;
        }
      );
    };
}
