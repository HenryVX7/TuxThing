#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
root=$PWD

usage() { echo "usage: ci/arch-packages.sh build tuxthing|tuxthing-desktop [DIST [OUT]] | check [OUT]" >&2; exit 2; }

build() {
  local name=$1 dist=$2 out=$3 recipe=packaging/rust/arch version source_tarball work
  [[ "$name" == tuxthing ]] || recipe=packaging/rust/arch-desktop
  version=$(ci/release-version.sh | sed -n 's/^TUXTHING_VERSION=//p')
  source_tarball="$dist/tuxthing-$version.tar.gz"
  [[ -f "$source_tarball" ]] || { echo "arch-packages: $source_tarball is missing" >&2; exit 1; }

  mapfile -t needed < <(
    source "$recipe/PKGBUILD"
    if [[ "$name" == tuxthing ]]; then
      printf '%s\n' "${makedepends[@]}"
    else
      printf '%s\n' "${makedepends[@]}" "${depends[@]}" | grep -vx tuxthing
    fi
  )
  pacman -Syu --noconfirm --needed base-devel "${needed[@]}"

  ci/as-builder.sh true
  work=/home/builder/arch-build
  rm -rf "$work" "$out"
  mkdir -p "$work" "$out"
  cp "$recipe"/* "$source_tarball" "$work/"
  chown -R builder:builder "$work" "$out"
  (cd "$work" && "$root/ci/as-builder.sh" env CARGO_HOME=/home/builder/.cargo PKGDEST="$root/$out" \
    makepkg --nodeps --nocheck --noconfirm)
}

check() {
  local out=$1 pkg
  pacman -Syu --noconfirm --needed namcap
  pacman -U --noconfirm "$out"/tuxthing-[0-9]*.pkg.tar.zst "$out"/tuxthing-desktop-[0-9]*.pkg.tar.zst
  tuxthing --version
  pacman -Qi tuxthing tuxthing-desktop | grep -E '^(Name|Version|Depends On)'
  for pkg in "$out"/*.pkg.tar.zst; do
    if tar --zstd -xOf "$pkg" | grep -aF "$root" >/dev/null; then
      echo "arch-packages: ${pkg##*/} contains the CI path $root" >&2
      exit 1
    fi
    namcap "$pkg" || true
  done
  ci/verify-units.sh
}

case "${1:-} ${2:-}" in
  "build tuxthing"|"build tuxthing-desktop") build "$2" "${3:-dist}" "${4:-packages/arch}" ;;
  check\ *) check "${2:-packages/arch}" ;;
  *) usage ;;
esac
