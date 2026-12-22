#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

: "${CI_COMMIT_TAG:?only for a release tag}" "${COPR_CONFIG:?the file with the COPR API token (RELEASING.md, CI secrets)}"
project=henryvx/TuxThing

for package in tuxthing tuxthing-desktop; do
  copr-cli --config "$COPR_CONFIG" edit-package-scm "$project" --name "$package" \
    --clone-url https://github.com/HenryVX7/TuxThing.git --commit "$CI_COMMIT_TAG" \
    --spec "packaging/rust/fedora/$package.spec" --type git --method rpkg
  copr-cli --config "$COPR_CONFIG" build-package "$project" --name "$package"
done
