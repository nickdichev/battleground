# Portal's niks3 binary cache (the tailnet one; machines already list it as a substituter).
cache := env_var_or_default("NIKS3_SERVER_URL", "https://nix-cache.tailb22a98.ts.net")

default:
    @just --list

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
