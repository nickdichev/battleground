{
  description = "Battleground: a canvas of terminals, and bgr, its command line";

  # The same pins as devenv.lock: bump them together.
  inputs = {
    nixpkgs.url = "github:cachix/devenv-nixpkgs/b85fb0e0ef73cf33bd9411b5cb0329e107265c8d";
    rust-overlay = {
      url = "github:oxalica/rust-overlay/cbb147b0c1ba528cf4cf888be59d4b236ed0c59f";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    # Builds the dependencies in a derivation of their own, so a change to our
    # code doesn't rebuild gpui and libghostty.
    crane.url = "github:ipetkov/crane";
    # The commit libghostty-vt-sys's build.rs names (GHOSTTY_COMMIT). It would
    # fetch it itself, which a sandboxed build can't.
    ghostty = {
      url = "github:ghostty-org/ghostty/58deb5fb92503433c9da25047f9e7932b0ef1a2c";
      flake = false;
    };
  };

  outputs =
    { self, nixpkgs, rust-overlay, crane, ghostty }:
    let
      inherit (nixpkgs) lib;
      eachSystem = f: lib.genAttrs [ "aarch64-darwin" "x86_64-linux" "aarch64-linux" ] (system: f (import nixpkgs { inherit system; overlays = [ rust-overlay.overlays.default ]; }));
    in
    {
      packages = eachSystem (
        pkgs:
        let
          craneLib = (crane.mkLib pkgs).overrideToolchain (p: p.rust-bin.stable."1.100.1".minimal);
          src = lib.fileset.toSource {
            root = ./.;
            fileset = lib.fileset.unions [ ./Cargo.toml ./Cargo.lock ./src ./crates ];
          };
          lockPackages = (lib.importTOML ./Cargo.lock).package;
          # gpui_platform_apple's build.rs reads gpui's sources from ../gpui, then
          # falls back to `cargo metadata`, which can't work on vendored crates.
          # Point it at the vendored gpui instead.
          gpuiCrate = craneLib.downloadCargoPackage (lib.findFirst (p: p.name == "gpui") null lockPackages);
          cargoVendorDir = craneLib.vendorCargoDeps {
            inherit src;
            overrideVendorCargoPackage =
              p: drv:
              if p.name == "gpui_platform_apple" then
                drv.overrideAttrs {
                  postPatch = ''
                    substituteInPlace build.rs \
                      --replace-fail 'manifest_dir.join("../gpui")' 'PathBuf::from("${gpuiCrate}")'
                  '';
                }
              else
                drv;
          };
          # Shared by each package's dependency build and its own build: the
          # same flags and environment, so cargo reuses what the first built.
          common = {
            inherit src cargoVendorDir;
            # No commit in it: only a change to the code rebuilds the app.
            version = "0.0.1";
            strictDeps = true;
            # The tests start herdr-core; run them with cargo in the dev shell.
            doCheck = false;
          };
          # The dependencies alone (crane swaps our crates for stubs), cached
          # until Cargo.lock or a Cargo.toml changes; then the package itself.
          build =
            args:
            let
              cargoArtifacts = craneLib.buildDepsOnly (
                args
                // {
                  # Only `cargo build`: its default `cargo check` first compiles everything twice.
                  cargoCheckCommand = "true";
                }
              );
            in
            craneLib.buildPackage (args // { inherit cargoArtifacts; });
          bgr = build (
            common
            // {
              pname = "bgr";
              cargoExtraArgs = "--locked -p battleground-cli";
              meta.mainProgram = "bgr";
            }
          );
          app = build (
            common
            // {
              pname = "battleground-unwrapped";
              # bgr too: the app looks for it beside itself.
              cargoExtraArgs = "--locked -p battleground -p battleground-cli";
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
              ];
              # Zig is only a tool for libghostty-vt-sys here.
              dontUseZigConfigure = true;
              dontUseZigBuild = true;
              dontUseZigCheck = true;
              dontUseZigInstall = true;
              # The same path in both builds: libghostty-vt-sys's build script
              # reruns (rebuilding libghostty) when it changes.
              env.GHOSTTY_SOURCE_DIR = "${ghostty}";
              env.GHOSTTY_ZIG_SYSTEM_DIR = pkgs.callPackage "${ghostty}/deps/packages.nix" { };
              meta = {
                mainProgram = "battleground";
                platforms = [ "aarch64-darwin" ];
              };
            }
          );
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
          # The app for Finder and Spotlight, apart so it builds in seconds.
          battleground = pkgs.runCommandCC "battleground-0.0.1" {
            meta = app.meta;
            # The app's dependencies, for `just publish` to push to the cache.
            passthru = { inherit (app) cargoArtifacts; };
          } ''
            contents=$out/Applications/Battleground.app/Contents
            mkdir -p $contents/MacOS $out/bin
            ln -s ${app}/bin/{battleground,bgr} $out/bin/
            cp ${infoPlist} $contents/Info.plist
            $CC -O2 -Wall -Werror '-DAPP="${app}/bin/battleground"' ${./nix/launcher.c} -o $contents/MacOS/Battleground
          '';
        in
        { inherit bgr; herdr-core = pkgs.callPackage ./nix/herdr-core.nix { }; default = bgr; }
        // lib.optionalAttrs pkgs.stdenv.isDarwin {
          inherit battleground;
          default = battleground;
        }
      );

      # nixbot builds checks.<system>: every package but the default alias.
      checks = lib.mapAttrs (_: ps: removeAttrs ps [ "default" ]) self.packages;
    };
}
