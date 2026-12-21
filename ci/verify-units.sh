#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

units=(/usr/lib/systemd/user/tuxthing.service /usr/lib/systemd/user/tuxthing-desktop.service)
for unit in "${units[@]}"; do
  [[ -f "$unit" ]] || { echo "verify-units: $unit is not installed" >&2; exit 1; }
done
ci/as-builder.sh bash -euo pipefail -c '
  export XDG_RUNTIME_DIR=$(mktemp -d)
  log=$(mktemp)
  systemd-analyze --user verify "$@" 2>&1 | tee "$log"
  if [[ -s "$log" ]]; then
    echo "verify-units: systemd-analyze reported the lines above" >&2
    exit 1
  fi
  echo "systemd-analyze --user verify: $* clean"
' verify-units "${units[@]}"
