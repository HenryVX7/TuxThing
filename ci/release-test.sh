#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

if ((EUID == 0)); then
  apt-get update -qq
  apt-get install -y -qq --no-install-recommends binutils git xz-utils zstd >/dev/null
  exec ci/as-builder.sh "$0" "$@"
fi

node --test ci/release.test.mjs
