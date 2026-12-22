#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

target=x86_64-pc-windows-msvc
if ((EUID == 0)); then
  ci/windows-tools.sh clang lld llvm
  rustup target add "$target"
  cargo install --locked --quiet --root /usr/local --version 0.25.0 cargo-xwin
  exec ci/as-builder.sh "$0" "$@"
fi

export XWIN_ARCH=x86_64
for wait in 10 30 60 0; do
  cargo-xwin cache xwin && break
  ((wait)) || { echo "windows-build: could not download Microsoft's SDK" >&2; exit 1; }
  echo "windows-build: Microsoft's SDK did not download; trying again in $wait s" >&2
  sleep "$wait"
done

(cd desktop && npm ci --no-audit --no-fund && npm run package -- build)

rm -rf ci-out/windows
mkdir -p ci-out/windows
cp "desktop/src-tauri/target/$target/release/tuxthing-desktop.exe" \
  "desktop/src-tauri/binaries/tuxthing-$target.exe" ci-out/windows/
