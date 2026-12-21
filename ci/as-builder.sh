#!/usr/bin/env bash
set -euo pipefail

if ((EUID != 0)); then
  exec "$@"
fi

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
id -u builder >/dev/null 2>&1 || useradd --create-home --user-group builder
chown -R builder:builder "$root"
exec setpriv --reuid=builder --regid=builder --init-groups \
  env HOME=/home/builder USER=builder LOGNAME=builder "$@"
