#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

fail() { echo "release-version: $*" >&2; exit 1; }

version=$(sed -n '/^\[package\]/,/^\[/s/^version = "\(.*\)"/\1/p' rust/Cargo.toml | head -n1)
[[ -n "$version" ]] || fail "no version in rust/Cargo.toml"
if [[ -n "${CI_COMMIT_TAG:-}" && "$CI_COMMIT_TAG" != "v$version" ]]; then
  fail "tag $CI_COMMIT_TAG does not match rust/Cargo.toml's $version; tag releases with scripts/release.sh"
fi

check() { [[ "$2" == "$version" ]] || fail "$1 says ${2:-nothing}, rust/Cargo.toml says $version"; }
check desktop/src-tauri/Cargo.toml "$(sed -n '/^\[package\]/,/^\[/s/^version = "\(.*\)"/\1/p' desktop/src-tauri/Cargo.toml | head -n1)"
check desktop/package.json "$(sed -n 's/^  "version": "\(.*\)",$/\1/p' desktop/package.json | head -n1)"
for f in packaging/rust/arch/PKGBUILD packaging/rust/arch-desktop/PKGBUILD \
  packaging/rust/aur/PKGBUILD packaging/rust/aur-desktop/PKGBUILD; do
  check "$f" "$(sed -n 's/^_tag=//p' "$f")"
done
for f in packaging/rust/fedora/tuxthing.spec packaging/rust/fedora/tuxthing-desktop.spec; do
  check "$f" "$(sed -n 's/^%global tag //p' "$f")"
done

kind=release
[[ "$version" != *-* ]] || kind=pre-release
printf 'TUXTHING_VERSION=%s\nTUXTHING_RELEASE_KIND=%s\n' "$version" "$kind"
