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
    # libghostty-vt-sys 0.2.2 builds its pinned Ghostty commit with Zig 0.15.2.
    # (libghostty-rs main has moved to Zig 0.16; bump together.)
    pkgs.zig_0_15
    pkgs.python3
    # Issue tracker; `/herdr-orchestrator` reads its epics. Local embedded database in .beads/.
    pkgs.beads
  ]
  ++ lib.optionals pkgs.stdenv.isDarwin [
    # Metal, AppKit, CoreText, etc. for gpui.
    pkgs.apple-sdk_15
  ];

  enterShell = ''
    echo "battleground: $(rustc --version), zig $(zig version)"
  '';

  enterTest = ''
    cargo --version
    zig version
  '';
}
