#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

target=x86_64-pc-windows-gnu
if ((EUID == 0)); then
  apt-get update -qq
  apt-get install -y -qq --no-install-recommends gcc-mingw-w64-x86-64 binutils-mingw-w64-x86-64 >/dev/null
  rustup component add clippy
  rustup target add "$target"
  exec ci/as-builder.sh "$0" "$@"
fi

command -v x86_64-w64-mingw32-windres >/dev/null || { echo "windows-cross: x86_64-w64-mingw32-windres is missing" >&2; exit 1; }
[[ -f desktop/dist/index.html ]] || { echo "windows-cross: desktop/dist is missing; run npm run build in desktop first" >&2; exit 1; }
target_root=${CARGO_TARGET_DIR:-$PWD/.cache/target-windows}
(cd rust && CARGO_TARGET_DIR=$target_root/rust cargo clippy --locked --all-targets --target "$target" -- -D warnings)
(cd desktop/src-tauri && CARGO_TARGET_DIR=$target_root/desktop cargo clippy --locked --all-targets --target "$target" -- -D warnings)
