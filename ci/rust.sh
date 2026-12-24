#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

if ((EUID == 0)); then
  rustup component add rustfmt clippy
  apt-get update -qq
  apt-get install -y -qq --no-install-recommends busybox >/dev/null
  exec ci/as-builder.sh "$0" "$@"
fi

target=${CARGO_TARGET_DIR:-$PWD/rust/target}
cd rust
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --locked
cd ..
mkdir -p ci-out
install -m755 "$target/debug/tuxthing" ci-out/tuxthing
