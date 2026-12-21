#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

if ((EUID == 0)); then
  apt-get update -qq
  apt-get install -y -qq --no-install-recommends dbus-daemon >/dev/null
  exec ci/as-builder.sh "$0" "$@"
fi

if command -v adb >/dev/null; then
  echo "rust-e2e: a real adb is on PATH ($(command -v adb)); the tests must only meet their fake one" >&2
  exit 1
fi
export TUXTHING_BINARY=${TUXTHING_BINARY:-$PWD/ci-out/tuxthing}
"$TUXTHING_BINARY" --version
node --test rust/tests/pilot.mjs rust/tests/mpris.mjs
