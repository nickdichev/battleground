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

  enterShell = ''
    echo "battleground: $(rustc --version), zig $(zig version)"
  '';

  enterTest = ''
    cargo --version
    zig version
  '';
}
