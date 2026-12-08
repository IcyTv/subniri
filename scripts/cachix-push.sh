#!/usr/bin/env bash
# Build the flake and push the results to the icytv Cachix cache.
#
# The crane dependency build (checks.<system>.workspaceDeps) is only a
# build-time input, so it is not part of any package closure and must be
# pushed explicitly. Its derivation only changes with Cargo.toml/Cargo.lock,
# so pushing it once lets every later build substitute the dependencies.
#
# Requires a write token: `cachix authtoken <token>` or CACHIX_AUTH_TOKEN.
set -euo pipefail

cache=${CACHIX_CACHE:-icytv}
system=$(nix eval --raw --impure --expr builtins.currentSystem)

attrs=(
  ".#checks.${system}.workspaceDeps"
  ".#checks.${system}.netmonBpf"
  ".#default"
)

if [[ ${1:-} == --deps-only ]]; then
  attrs=(".#checks.${system}.workspaceDeps")
fi

mapfile -t paths < <(nix build --no-link --print-out-paths "${attrs[@]}")
# cachix skips paths already available from cache.nixos.org.
printf '%s\n' "${paths[@]}" | cachix push "$cache"
