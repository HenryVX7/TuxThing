#!/usr/bin/env bash
set -euo pipefail

bin=${1:-tuxthing}
expected=${2:-}
port=${SMOKE_PORT:-8799}

die() { echo "smoke: $*" >&2; exit 1; }

version=$("$bin" --version)
echo "$version"
[[ -z "$expected" || "$version" == "tuxthing $expected" ]] || die "expected version $expected"

root=$(mktemp -d)
trap 'kill "$pid" 2>/dev/null || true; rm -rf "$root"' EXIT
mkdir -m 700 "$root/run"
HOME="$root" XDG_CONFIG_HOME="$root/config" XDG_RUNTIME_DIR="$root/run" \
  "$bin" --demo --port "$port" >"$root/out.log" 2>&1 &
pid=$!

for _ in $(seq 50); do
  curl -fsS "http://127.0.0.1:$port/health" >/dev/null 2>&1 && break
  sleep 0.1
done
[[ "$(curl -fsS "http://127.0.0.1:$port/health")" == ok ]] || { cat "$root/out.log"; die "no health answer"; }
echo "health ok"

host=(-H "Host: 127.0.0.1:$port")
curl -fsS "${host[@]}" "http://127.0.0.1:$port/status" | grep '"mode":"demo"' >/dev/null || die "status is not demo"
curl -fsS "${host[@]}" "http://127.0.0.1:$port/static/app.js" | grep . >/dev/null || die "embedded web assets missing"
curl -fsS "${host[@]}" "http://127.0.0.1:$port/" | grep -i '<html' >/dev/null || die "index page missing"
echo "status, index and embedded web assets ok"

socket="$root/run/tuxthing/admin.sock"
for _ in $(seq 20); do [[ -S "$socket" ]] && break; sleep 0.1; done
[[ "$(stat -c %a "$socket")" == 600 ]] || die "admin socket is not 0600"
[[ "$(stat -c %a "$root/config/tuxthing/config.toml")" == 600 ]] || die "config.toml is not 0600"
echo "admin socket and config are private"

kill -TERM "$pid"
status=0
wait "$pid" || status=$?
[[ "$status" == 0 ]] || die "exit status $status after SIGTERM"
echo "clean exit after SIGTERM"
