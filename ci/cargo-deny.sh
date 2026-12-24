#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

version=0.22.3
name=cargo-deny-$version-x86_64-unknown-linux-musl
sha256=f035cdae94653ba549241b4ef9e442b35649e9f7f5c1ee462381571763a9ff8c

download() {
  local work
  work=$(mktemp -d)
  curl -fsSL --retry 3 -o "$work/$name.tar.gz" "https://github.com/EmbarkStudios/cargo-deny/releases/download/$version/$name.tar.gz"
  sha256sum --check --strict --quiet <<<"$sha256  $work/$name.tar.gz"
  tar -xzf "$work/$name.tar.gz" -C "$work" --no-same-owner
  mkdir -p "$1"
  install -m755 "$work/$name/cargo-deny" "$1/cargo-deny"
  rm -rf "$work"
}

if ((EUID == 0)); then
  download /usr/local/bin
  exec ci/as-builder.sh "$0" "$@"
fi

if [[ "$(cargo-deny --version 2>/dev/null)" != "cargo-deny $version" ]]; then
  tools=${XDG_CACHE_HOME:-$HOME/.cache}/tuxthing/cargo-deny-$version
  [[ -x "$tools/cargo-deny" ]] || download "$tools"
  PATH=$tools:$PATH
fi

cargo-deny --version
status=0
for manifest in rust/Cargo.toml desktop/src-tauri/Cargo.toml; do
  echo "$manifest"
  cargo-deny --manifest-path "$manifest" --locked --config deny.toml check advisories licenses || status=1
done
exit "$status"
