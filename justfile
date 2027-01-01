# Portal's niks3 binary cache (the tailnet one; machines already list it as a substituter).
cache := env_var_or_default("NIKS3_SERVER_URL", "https://nix-cache.tailb22a98.ts.net")

default:
    @just --list

# The cargo commands cover the whole workspace on a Mac; elsewhere every crate but the app (macOS only).
workspace := if os() == "macos" { "--workspace" } else { "--workspace --exclude battleground" }

# Every flake check for this computer, in Nix builds (docs/development.md, "Check"): what Nixbot builds on Linux, and the app on a Mac.
check:
    nix flake check -L

# The tests, in the dev shell; arguments replace the default, e.g. `just test -p battleground-state`. A test that cannot find hc fails.
test *args=workspace:
    BG_REQUIRE_HC=1 cargo test {{args}}

# Formatting and both clippy runs, warnings as errors, in the dev shell.
lint:
    cargo fmt --all --check
    cargo clippy {{workspace}} --all-targets -- -D warnings
    {{ if os() == "macos" { "cargo clippy -p battleground --features screenshot -- -D warnings" } else { "true" } }}

# Build the flake's default package (Battleground.app on macOS, bgr elsewhere) and push it to the
# cache, with its compiled dependencies (crane's cargoArtifacts), so other machines skip those too.
publish attr="default":
    #!/usr/bin/env bash
    set -euo pipefail
    out="$(nix build '.#{{attr}}' '.#{{attr}}.cargoArtifacts' --no-link --print-out-paths)"
    just push $out

# Push store paths to the cache; with none, push the Battleground installed on PATH (as it is, no rebuild).
push *paths:
    #!/usr/bin/env bash
    set -euo pipefail
    paths=({{paths}})
    if [[ ${#paths[@]} -eq 0 ]]; then
      # Follow the profile's links (home-manager-path, …) to the package that owns `battleground`.
      link="$(command -v battleground)" || { echo "no battleground on PATH; pass store paths, or run: just publish" >&2; exit 1; }
      while root="$(echo "$link" | cut -d/ -f1-4)"; [[ "$root" != /nix/store/* || "$root" == *-home-manager-path || "$root" == *-system-path || "$root" == *-profile ]]; do
        next="$(readlink "$link")" || { echo "could not resolve $link to a package" >&2; exit 1; }
        [[ "$next" == /* ]] || next="$(dirname "$link")/$next"
        link="$next"
      done
      paths=("$root")
    fi
    echo "pushing to {{cache}}:"; printf '  %s\n' "${paths[@]}"
    # The token: NIKS3_AUTH_TOKEN_FILE, or niks3's default ~/.config/niks3/auth-token.
    token="${NIKS3_AUTH_TOKEN_FILE:-${XDG_CONFIG_HOME:-$HOME/.config}/niks3/auth-token}"
    if [[ ! -s "$token" ]]; then
      echo "no niks3 token at $token. From the cms dev shell:" >&2
      echo "  (umask 077; mkdir -p ~/.config/niks3; secretspec get NIKS3_API_TOKEN --profile niks3 --reason 'push battleground' > ~/.config/niks3/auth-token)" >&2
      exit 1
    fi
    niks3 push --server-url "{{cache}}" --auth-token-path "$token" "${paths[@]}"

# Run a screenshot scene (the arms of `scene_step` in src/canvas.rs) against a temp core of its own, never
# yours, saving to dir; the core is stopped afterwards, also when the scene fails. The isolation block in AGENTS.md.
[positional-arguments]
shot scene dir="target/shots":
    #!/usr/bin/env bash
    set -euo pipefail
    D="$(mktemp -d /tmp/bg-XXXXXX)"   # short: unix socket paths are limited to about 104 bytes
    mkdir -p "$D/config/battleground" && : > "$D/config/battleground/config.kdl"
    unset HC_TERMINAL_SOCKET HC_TERMINAL_ID HC_SCOPE HC_SOCKET XDG_RUNTIME_DIR OSC7577_TOKEN BG_HC BG_CONFIG BG_HOSTS
    export XDG_STATE_HOME="$D/state" XDG_CONFIG_HOME="$D/config" HC_SESSION="bg-$$" HC_SOCKET="$D/hc.sock"
    stop() { hc server stop >/dev/null 2>&1 || true; echo "stopped the temp core; its files are in $D"; }
    trap stop EXIT
    trap 'exit 130' INT TERM
    hc server start >/dev/null
    [[ -S "$HC_SOCKET" ]] || { echo "the temp core has no socket at $HC_SOCKET" >&2; exit 1; }
    echo "temp core: $HC_SOCKET"
    BG_SHOT_DIR="$2" BG_SHOT_SCENE="$1" cargo run --features screenshot   # quoted arguments, never pasted into the script
