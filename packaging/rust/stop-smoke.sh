#!/usr/bin/env bash
set -euo pipefail

bin=$(realpath "${1:-$(command -v tuxthing)}")
unit=${2:-$(dirname "${BASH_SOURCE[0]}")/tuxthing.service}
port=${SMOKE_PORT:-8798}

die() { echo "stop-smoke: $*" >&2; exit 1; }

root=$(mktemp -d)
name=tuxthing-stop-smoke-$$
trap '[[ ! -s "$root/macro.pid" ]] || kill -KILL "$(cat "$root/macro.pid")" 2>/dev/null || true; systemctl --user kill -s KILL "$name" 2>/dev/null || true; systemctl --user reset-failed "$name" 2>/dev/null || true; rm -rf "$root"' EXIT
mkdir -p "$root/bin" "$root/state/tuxthing"
mkdir -m 700 "$root/run"
cat >"$root/bin/adb" <<'ADB'
#!/bin/bash
echo "$$" >>"$SMOKE_ROOT/helpers"
echo "$*" >>"$SMOKE_ROOT/adb.log"
case "$1 ${3:-}" in
  "devices "*) printf 'List of devices attached\nSB1\tdevice model:Car_Thing transport_id:1\n' ;;
  "track-devices "*) exec sleep 600 ;;
  "-s push") exec sleep 30 ;;
  "-s shell")
    [[ ! -e "$SMOKE_ROOT/slow" ]] || sleep 1.5
    case "$4" in
      *"date -u -s"*) date +%s ;;
      *"/proc/mounts"*) printf 'ro,relatime\nslot=_a\n' ;;
      *loader=1*) printf 'loader=0\nsleepd=0\n' ;;
    esac
    echo "done $4" >>"$SMOKE_ROOT/adb.log"
    printf '\n__tuxthing_status=0\n' ;;
esac
ADB
cat >"$root/bin/secret-tool" <<'TOOL'
#!/bin/bash
echo "$$" >>"$SMOKE_ROOT/helpers"
touch "$SMOKE_ROOT/prompted"
exec sleep 30
TOOL
chmod +x "$root/bin/adb" "$root/bin/secret-tool"

limits=()
while read -r line; do limits+=(-p "$line"); done < <(grep -E '^(KillMode|TimeoutStopSec|UMask|NoNewPrivileges|Restrict[A-Za-z]+)=' "$unit")

start() {
  : >"$root/adb.log"
  for _ in $(seq 50); do
    [[ "$(systemctl --user show -P LoadState "$name")" == loaded ]] || break
    sleep 0.1
  done
  systemd-run --user --quiet --unit "$name" -p Type=exec "${limits[@]}" \
    --setenv=PATH="$root/bin:/usr/bin:/bin" --setenv=SMOKE_ROOT="$root" --setenv=HOME="$root" \
    --setenv=XDG_CONFIG_HOME="$root/config" --setenv=TUXTHING_CONFIG_DIR="$root/config/tuxthing" \
    --setenv=XDG_STATE_HOME="$root/state" --setenv=XDG_RUNTIME_DIR="$root/run" \
    "$bin" --port "$port" "$@"
}

logged() {
  for _ in $(seq 100); do
    grep -qF -- "$1" "$root/adb.log" && return
    sleep 0.1
  done
  die "adb was never asked for: $1"
}

stop() {
  local began=$EPOCHREALTIME
  systemctl --user stop "$name"
  took=$(awk -v a="$began" -v b="$EPOCHREALTIME" 'BEGIN { printf "%.1f", b - a }')
  sleep 0.2
  while read -r pid; do
    ! kill -0 "$pid" 2>/dev/null || die "a helper outlived the service: $(tr '\0' ' ' <"/proc/$pid/cmdline")"
  done <"$root/helpers"
}

quick() {
  awk -v t="$took" 'BEGIN { exit !(t < 3) }' || die "$1 took $took s"
  echo "$1: $took s"
}

appeared() {
  for _ in $(seq 100); do
    [[ ! -e "$1" ]] || return 0
    sleep 0.1
  done
  die "$1 never appeared"
}

admin() {
  python3 -c '
import json, socket, sys
channel = socket.socket(socket.AF_UNIX)
channel.settimeout(10)
channel.connect(sys.argv[1])
channel.sendall(sys.argv[2].encode() + b"\n")
reply = channel.makefile().readline()
sys.exit(0 if json.loads(reply)["ok"] else reply)
' "$root/run/tuxthing/admin.sock" "$1"
}

start --demo --device SB1
logged "done ({ date"
stop
quick "idle stop"

mkdir -p "$root/config/tuxthing"
cat >"$root/program" <<'PROGRAM'
#!/bin/bash
trap 'touch "$SMOKE_ROOT/macro.signalled"' TERM
echo "$$" >"$SMOKE_ROOT/macro.pid"
while :; do sleep 0.1; done
PROGRAM
chmod +x "$root/program"
printf '[macros.1]\ncommand = "%s"\n' "$root/program" >"$root/config/tuxthing/macros.toml"
start --demo
appeared "$root/run/tuxthing/admin.sock"
admin "{\"id\":1,\"op\":\"macros.test\",\"args\":{\"slot\":1,\"expected\":\"$root/program\"}}"
appeared "$root/macro.pid"
stop
quick "stop with a program a macro opened"
kill -0 "$(cat "$root/macro.pid")" 2>/dev/null || die "the program a macro opened was killed"
[[ ! -e "$root/macro.signalled" ]] || die "the program a macro opened was told to quit"
kill -KILL "$(cat "$root/macro.pid")"
rm "$root/macro.pid"

printf '[discord]\nenabled = true\nclient_id = "1234567890"\n' >"$root/config/tuxthing/config.toml"
start
appeared "$root/prompted"
stop
quick "stop with an open keyring prompt"
rm "$root/config/tuxthing/config.toml"

echo '{"version": 2, "serials": ["SB1"]}' >"$root/state/tuxthing/enrolled-devices.json"
start --demo
logged "-s SB1 push"
touch "$root/slow"
: >"$root/adb.log"
stop
grep -q "^done .*tuxthing-backup/.complete" "$root/adb.log" || die "the previous version was not restored ($took s)"
tail -n 20 "$root/adb.log" | grep -qF "done (mount -o remount,ro /" || die "/ was left writable ($took s)"
! grep -q SB1 "$root/state/tuxthing/pending-installs.json" || die "the install record was not cleared ($took s)"
echo "stop during an install: rolled back in $took s"
