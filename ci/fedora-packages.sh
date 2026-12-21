#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
root=$PWD

dist=${1:-dist}
out=${2:-packages/fedora}
version=$(ci/release-version.sh | sed -n 's/^TUXTHING_VERSION=//p')
for f in "tuxthing-$version.tar.gz" "tuxthing-$version-vendor.tar.xz"; do
  [[ -f "$dist/$f" ]] || { echo "fedora-packages: $dist/$f is missing" >&2; exit 1; }
done

specs=(packaging/rust/fedora/tuxthing.spec packaging/rust/fedora/tuxthing-desktop.spec)
dnf -y -q install rpm-build rpmlint dnf5-plugins util-linux shadow-utils systemd
dnf -y -q builddep "${specs[@]}"

topdir=$root/.cache/rpmbuild
rm -rf "$topdir" "$out"
mkdir -p "$topdir/SOURCES" "$out"
repack=$(mktemp -d)
tar -xzf "$dist/tuxthing-$version.tar.gz" -C "$repack"
mv "$repack/tuxthing-$version" "$repack/TuxThing-$version"
tar -C "$repack" --sort=name --owner=0 --group=0 --numeric-owner -czf "$topdir/SOURCES/tuxthing-$version.tar.gz" "TuxThing-$version"
rm -rf "$repack"
cp "$dist/tuxthing-$version-vendor.tar.xz" "$topdir/SOURCES/"

for spec in "${specs[@]}"; do
  ci/as-builder.sh rpmbuild -ba --define "_topdir $topdir" --define "_smp_ncpus_max ${CARGO_BUILD_JOBS:-2}" "$spec"
done

cp "$topdir"/RPMS/*/tuxthing-[0-9]*.rpm "$topdir"/RPMS/*/tuxthing-desktop-[0-9]*.rpm "$topdir"/SRPMS/*.src.rpm "$out/"
dnf -y install "$out"/tuxthing-[0-9]*.x86_64.rpm "$out"/tuxthing-desktop-[0-9]*.x86_64.rpm
tuxthing --version
rpm -q tuxthing tuxthing-desktop
rpmlint "$out"/*.rpm || true
ci/verify-units.sh
