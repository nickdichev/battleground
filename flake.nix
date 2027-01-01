{
  description = "Battleground: a canvas of terminals, and bgr, its command line";

  # The same pins as devenv.lock: bump them together. nixpkgs is the upstream
  # commit under devenv.lock's devenv-nixpkgs (its nixpkgs-src), not
  # devenv-nixpkgs itself: that one patches nixpkgs while it is evaluated (only
  # Python, PHP and Deno packages, none of which we use), so evaluating bgr for
  # Linux on a Mac would need a Linux build. That broke deploying the Linux
  # machines that get bgr from the dotfiles (liveoak, the framework) from a Mac.
  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/5845f98838c97f955775009bea141c8e442b692c";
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
      # Per system, the packages and the checks, which share the vendored crates
      # and the app's build inputs.
      bySystem = eachSystem (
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
            # No tests in the packages: the checks below run them.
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
          # What building the app needs beyond `common`: Zig and the macOS SDK for
          # libghostty and gpui. The app's package and its checks use it.
          appArgs = {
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
          };
          app = build (
            common
            // appArgs
            // {
              pname = "battleground-unwrapped";
              # bgr too: the app looks for it beside itself.
              cargoExtraArgs = "--locked -p battleground -p battleground-cli";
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
          herdr-core = pkgs.callPackage ./nix/herdr-core.nix { };

          # ----- checks (`nix flake check`; Nixbot builds checks.x86_64-linux) -----

          # The same Rust with clippy and rustfmt. Its own toolchain, so the
          # packages above keep their hashes (and their cached builds).
          craneChecks = craneLib.overrideToolchain (p: p.rust-bin.stable."1.100.1".minimal.override { extensions = [ "clippy" "rustfmt" ]; });
          checkArgs = common // {
            pname = "battleground-checks";
            # Cargo's own profiles, not crane's default of release: the checks
            # compile what `cargo clippy` and `cargo test` compile in the dev
            # shell, debug assertions (and the BGR_TEST_HOLD test hook) included.
            CARGO_PROFILE = "";
          };
          # Every crate but the app: they need neither gpui nor Zig, and build on Linux.
          crates = "--locked --workspace --exclude battleground";
          cratesArgs = checkArgs // { cargoExtraArgs = crates; };
          # Their dependencies, once, for clippy, doc and test: checked (clippy
          # and rustdoc read that) and built for the tests.
          cratesDeps = craneChecks.buildDepsOnly (
            cratesArgs
            // {
              buildPhaseCargoCommand = ''
                cargo check ${crates} --all-targets
                cargo test ${crates} --no-run
              '';
            }
          );
          # The same for the app, with and without the screenshot feature (it
          # turns on gpui's test support, so other dependencies).
          appCheckArgs =
            checkArgs
            // appArgs
            // {
              pname = "battleground-app-checks";
              cargoExtraArgs = "--locked -p battleground";
              # The dev shell's setting: libghostty built optimized under the dev profile.
              env = appArgs.env // { LIBGHOSTTY_VT_SYS_OPTIMIZE = "ReleaseFast"; };
            };
          appDeps = craneChecks.buildDepsOnly (
            appCheckArgs
            // {
              buildPhaseCargoCommand = ''
                cargo check --locked -p battleground --all-targets
                cargo check --locked -p battleground --features screenshot
                cargo test --locked -p battleground --no-run
              '';
            }
          );
          # The tests, with the pinned herdr-core on PATH, and BG_REQUIRE_HC=1 so a
          # test that cannot find hc, python3 or script fails instead of skipping.
          testArgs = {
            doCheck = true;
            nativeCheckInputs = [ herdr-core pkgs.python3 ];
            BG_REQUIRE_HC = "1";
          };
          # The programs the herdr-core tests run (crates/testkit's TOOLS): ps, cat,
          # script, zsh, perl, sleep, true, bash, kill. (python3 is in testArgs.)
          testTools =
            [ pkgs.coreutils pkgs.perl pkgs.zsh pkgs.bashInteractive ]
            ++ (if pkgs.stdenv.isDarwin then [ pkgs.darwin.adv_cmds pkgs.darwin.shell_cmds ] else [ pkgs.procps pkgs.util-linux ]);
          # Tests the check leaves out, each with its reason.
          skippedTests =
            # A unit test that runs /bin/ps by absolute path (crates/transport/src/process.rs): not in the Linux sandbox, not for the build user on macOS.
            [ "process::tests::a_failed_exec_is_an_error_and_retires_the_watchdog" ]
            ++ lib.optionals pkgs.stdenv.hostPlatform.isLinux [
              # A stand-in `claude` that is a link to `sleep` or `cat`: in Nix coreutils is one multi-call binary, which does not run under another name (macOS has /bin/sleep and /bin/cat).
              "mail_nudges_a_claude_in_a_shell_only_while_hc_says_it_is_idle"
              "mail_types_nothing_into_a_claude_that_does_not_read_the_tty"
              # The sandbox has no CA certificates for the platform verifier to load.
              "the_platform_verifier_builds"
            ];
          checks = {
            clippy = craneChecks.cargoClippy (cratesArgs // { cargoArtifacts = cratesDeps; cargoClippyExtraArgs = "--all-targets -- -D warnings"; });
            fmt = craneChecks.cargoFmt {
              inherit (common) version;
              pname = "battleground";
              src = lib.fileset.toSource {
                root = ./.;
                fileset = lib.fileset.unions [ ./Cargo.toml ./Cargo.lock ./rustfmt.toml ./src ./crates ];
              };
              cargoExtraArgs = "--all";
            };
            doc = craneChecks.cargoDoc (cratesArgs // { cargoArtifacts = cratesDeps; env.RUSTDOCFLAGS = "-D warnings"; });
            # Every test but the app's (docs/testing.md, "The flake checks"): the
            # herdr-core tests too, since the test kit (crates/testkit) finds the
            # tools they run on PATH, which testTools puts there.
            test = craneChecks.cargoTest (
              cratesArgs
              // testArgs
              // {
                cargoArtifacts = cratesDeps;
                nativeCheckInputs = testArgs.nativeCheckInputs ++ testTools;
                cargoTestExtraArgs = "-- ${lib.concatMapStringsSep " " (t: "--skip ${t}") skippedTests}";
              }
            );
          }
          // lib.optionalAttrs pkgs.stdenv.isDarwin {
            clippy-app = craneChecks.cargoClippy (appCheckArgs // { cargoArtifacts = appDeps; cargoClippyExtraArgs = "--all-targets -- -D warnings"; });
            clippy-app-screenshot = craneChecks.cargoClippy (appCheckArgs // { cargoArtifacts = appDeps; cargoClippyExtraArgs = "--features screenshot -- -D warnings"; });
            test-app = craneChecks.cargoTest (appCheckArgs // testArgs // { cargoArtifacts = appDeps; });
          };
        in
        {
          packages = {
            inherit bgr herdr-core;
            default = bgr;
          }
          // lib.optionalAttrs pkgs.stdenv.isDarwin {
            inherit battleground;
            default = battleground;
          };
          inherit checks;
        }
      );
    in
    {
      packages = lib.mapAttrs (_: s: s.packages) bySystem;
      # nixbot builds checks.<system>: every package but the default alias, and
      # the lint and test checks above.
      checks = lib.mapAttrs (system: s: removeAttrs self.packages.${system} [ "default" ] // s.checks) bySystem;
    };
}
