#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
root=$PWD

usage() { echo "usage: ci/fedora-packages.sh build tuxthing|tuxthing-desktop [DIST [OUT]] | check [OUT]" >&2; exit 2; }

build() {
  local name=$1 dist=$2 out=$3 spec=packaging/rust/fedora/$1.spec version topdir repack f
  version=$(ci/release-version.sh | sed -n 's/^TUXTHING_VERSION=//p')
  for f in "tuxthing-$version.tar.gz" "tuxthing-$version-vendor.tar.xz"; do
    [[ -f "$dist/$f" ]] || { echo "fedora-packages: $dist/$f is missing" >&2; exit 1; }
  done

  dnf -y -q install rpm-build dnf5-plugins util-linux shadow-utils
  dnf -y -q builddep "$spec"

  topdir=$root/.cache/rpmbuild
  rm -rf "$topdir" "$out"
  mkdir -p "$topdir/SOURCES" "$out"
  repack=$(mktemp -d)
  tar -xzf "$dist/tuxthing-$version.tar.gz" -C "$repack"
  mv "$repack/tuxthing-$version" "$repack/TuxThing-$version"
  tar -C "$repack" --sort=name --owner=0 --group=0 --numeric-owner -czf "$topdir/SOURCES/tuxthing-$version.tar.gz" "TuxThing-$version"
  rm -rf "$repack"
  cp "$dist/tuxthing-$version-vendor.tar.xz" "$topdir/SOURCES/"

  ci/as-builder.sh rpmbuild -ba --without check --define "_topdir $topdir" --define "_smp_ncpus_max ${CARGO_BUILD_JOBS:-2}" \
    --define 'debug_package %{nil}' --define 'rustflags_debuginfo 0' "$spec"
  cp "$topdir"/RPMS/*/"$name"-[0-9]*.rpm "$topdir"/SRPMS/*.src.rpm "$out/"
}

check() {
  local out=$1
  dnf -y -q install rpmlint util-linux shadow-utils systemd
  dnf -y install "$out"/tuxthing-[0-9]*.x86_64.rpm "$out"/tuxthing-desktop-[0-9]*.x86_64.rpm
  tuxthing --version
  rpm -q tuxthing tuxthing-desktop
  rpmlint "$out"/*.rpm || true
  ci/verify-units.sh
}

case "${1:-} ${2:-}" in
  "build tuxthing"|"build tuxthing-desktop") build "$2" "${3:-dist}" "${4:-packages/fedora}" ;;
  check\ *) check "${2:-packages/fedora}" ;;
  *) usage ;;
esac
