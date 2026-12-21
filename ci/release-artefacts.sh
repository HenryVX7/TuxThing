#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

out=${1:-dist}
ci/release-version.sh >release.env
cat release.env

scan=()
if [[ -n "${RELEASE_DENYLIST:-}" && -s "$RELEASE_DENYLIST" ]]; then
  echo "TUXTHING_SCANNED=true" >>release.env
else
  unset RELEASE_DENYLIST
  echo "release-artefacts: RELEASE_DENYLIST is not set, so nothing is scanned for personal data; scripts/release.sh --publish --from-ci scans again locally" >&2
  echo "TUXTHING_SCANNED=false" >>release.env
  scan=(--unscanned)
fi

git config --global --add safe.directory "$PWD"
scripts/release.sh --artefacts "${scan[@]}" --out "$out"
(cd "$out" && sha256sum --check --strict SHA256SUMS)
