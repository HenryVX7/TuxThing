#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

if ((EUID == 0)); then
  apt-get update -qq
  apt-get install -y -qq --no-install-recommends \
    libwebkit2gtk-4.1-dev libgtk-3-dev libgtk-layer-shell-dev libsoup-3.0-dev \
    libjavascriptcoregtk-4.1-dev librsvg2-dev libxdo-dev libssl-dev >/dev/null
  rustup component add rustfmt clippy
  exec ci/as-builder.sh "$0" "$@"
fi

[[ -f desktop/dist/index.html ]] || { echo "desktop-tauri: desktop/dist is missing; run npm run build in desktop first" >&2; exit 1; }
cd desktop/src-tauri
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
