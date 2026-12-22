#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
root=$PWD

dist=${1:-dist}
out=${2:-packages/arch}
version=$(ci/release-version.sh | sed -n 's/^TUXTHING_VERSION=//p')
source_tarball="$dist/tuxthing-$version.tar.gz"
[[ -f "$source_tarball" ]] || { echo "arch-packages: $source_tarball is missing" >&2; exit 1; }

makedeps() {
  (
    source "$1"
    printf '%s\n' "${makedepends[@]}" "${depends[@]}"
  ) | grep -vx tuxthing
}

pacman -Syu --noconfirm --needed base-devel namcap
mapfile -t service_build < <(source packaging/rust/arch/PKGBUILD; printf '%s\n' "${makedepends[@]}")
mapfile -t desktop_build < <(makedeps packaging/rust/arch-desktop/PKGBUILD)
pacman -S --noconfirm --needed "${service_build[@]}" "${desktop_build[@]}"

ci/as-builder.sh true
build=/home/builder/arch-build
rm -rf "$build" "$out"
mkdir -p "$build/arch" "$build/arch-desktop" "$out"
cp packaging/rust/arch/PKGBUILD packaging/rust/arch/tuxthing.install "$source_tarball" "$build/arch/"
cp packaging/rust/arch-desktop/PKGBUILD "$source_tarball" "$build/arch-desktop/"
chown -R builder:builder "$build"
build_env=(CARGO_HOME=/home/builder/.cargo PKGDEST="$root/$out")

(cd "$build/arch" && "$root/ci/as-builder.sh" env "${build_env[@]}" makepkg --nodeps --noconfirm)
pacman -U --noconfirm "$out"/tuxthing-[0-9]*.pkg.tar.zst
(cd "$build/arch-desktop" && "$root/ci/as-builder.sh" env "${build_env[@]}" makepkg --noconfirm)
pacman -U --noconfirm "$out"/tuxthing-desktop-[0-9]*.pkg.tar.zst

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
