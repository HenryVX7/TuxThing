#!/usr/bin/env bash
# Print the package version for the current checkout (pacman-compatible, no dashes):
#   on a release tag, clean tree  -> 0.1.0
#   N commits after the last tag  -> 0.1.0.r3.g1a2b3c4
#   uncommitted changes           -> ...plus .d<UTC timestamp>, so each dirty build upgrades
# Falls back to pyproject's version when there are no v* tags (or no git).
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

base=$(sed -n 's/^version *= *"\(.*\)"/\1/p' pyproject.toml | head -n1)
desc=$(git describe --tags --long --match 'v[0-9]*' 2>/dev/null || true)
if [[ -z "$desc" ]]; then
  ver="$base"
else
  # v0.1.0-3-g1a2b3c4
  tag=${desc%-*-*}; rest=${desc#"$tag"-}; count=${rest%%-*}; hash=${rest#*-}
  ver=${tag#v}
  if [[ "$count" != "0" ]]; then ver="$ver.r$count.$hash"; fi
fi
if [[ -n "$(git status --porcelain 2>/dev/null)" ]]; then
  ver="$ver.d$(date -u +%Y%m%d%H%M%S)"
fi
echo "$ver"
