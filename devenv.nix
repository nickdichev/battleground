{
  pkgs,
  lib,
  config,
  inputs,
  ...
}:

{
  # Rust for the app (gpui wants recent stable).
  languages.rust = {
    enable = true;
    channel = "stable";
    # Pinned: "stable" alone moves whenever the overlay lock is updated.
    version = "1.100.1";
    components = [
      "rustc"
      "cargo"
      "clippy"
      "rustfmt"
      "rust-analyzer"
    ];
  };

  packages = [
    pkgs.git
    # libghostty-vt 1.1.0 (vendored build via libghostty-rs) needs Zig 0.17.
    pkgs.zig_0_17
    pkgs.python3
    # `just test` and `just slow` (.config/nextest.toml): each test its own process, binaries side by side.
    pkgs.cargo-nextest
    # The pinned herdr-core (`hc` and `herdr-core`), the same package as the flake's.
    (pkgs.callPackage ./nix/herdr-core.nix { })
    # Issue tracker; `/herdr-orchestrator` reads its epics. Local embedded database in .beads/.
    pkgs.beads
  ]
  ++ lib.optionals pkgs.stdenv.isDarwin [
    # Metal, AppKit, CoreText, etc. for gpui.
    pkgs.apple-sdk_15
    # libghostty-vt's zig build post-processes its archive with `xcrun nmedit`; the Nix SDK
    # has no cctools, and xcrun falls back to PATH. Expose just nmedit, not cctools' ar/ld.
    (pkgs.runCommand "nmedit-only" { } ''
      mkdir -p $out/bin
      ln -s ${pkgs.cctools}/bin/nmedit $out/bin/nmedit
    '')
  ];

  env = {
    # A test that needs hc, python3 or script(1) fails when it is missing, instead of skipping.
    BG_REQUIRE_HC = "1";
    # libghostty's build picks Zig Debug under cargo's dev profile, which is slow to scroll.
    LIBGHOSTTY_VT_SYS_OPTIMIZE = "ReleaseFast";
  };

  enterShell = ''
    echo "battleground: $(rustc --version), zig $(zig version)"
  '';

  enterTest = ''
    cargo --version
    zig version
  '';
}
