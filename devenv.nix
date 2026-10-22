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
    # libghostty-vt-sys builds Ghostty's VT library with Zig 0.16.
    pkgs.zig_0_16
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
