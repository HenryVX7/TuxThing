#!/usr/bin/env bash
# Install / update the tuxthing systemd user service. Safe to re-run.
set -euo pipefail

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
UNIT_NAME="tuxthing.service"
UNIT_SRC="$REPO/systemd/$UNIT_NAME"
UNIT_DIR="${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user"
UNIT_DST="$UNIT_DIR/$UNIT_NAME"

[[ -f "$UNIT_SRC" ]] || { echo "missing $UNIT_SRC" >&2; exit 1; }
if [[ ! -x "$REPO/.venv/bin/python" ]]; then
    echo "warning: $REPO/.venv/bin/python not found — the service will fail to start" >&2
fi
if [[ "$REPO" != "$HOME/Applications/tuxthing" ]]; then
    echo "warning: the unit expects the repo at ~/Applications/tuxthing (found $REPO)" >&2
fi

mkdir -p "$UNIT_DIR"
# Symlink so `git pull` updates the unit; replace any stale copy/link.
if [[ -L "$UNIT_DST" && "$(readlink -f "$UNIT_DST")" == "$(readlink -f "$UNIT_SRC")" ]]; then
    echo "unit already linked: $UNIT_DST"
else
    ln -sfn "$UNIT_SRC" "$UNIT_DST"
    echo "linked $UNIT_DST -> $UNIT_SRC"
fi

systemctl --user daemon-reload
systemctl --user enable "$UNIT_NAME"
# restart (not just start) so a re-run picks up code changes
systemctl --user restart "$UNIT_NAME"

sleep 1
systemctl --user --no-pager status "$UNIT_NAME" || true
