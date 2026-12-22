#!/usr/bin/env bash
set -euo pipefail

node_version=24.24.0
node_archive=node-v$node_version-linux-x64.tar.xz

apt-get update -qq
apt-get install -y -qq --no-install-recommends "$@" >/dev/null
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cd "$work"

curl -fsSLO --retry 3 "https://nodejs.org/dist/v$node_version/$node_archive"
curl -fsSL --retry 3 "https://nodejs.org/dist/v$node_version/SHASUMS256.txt" | grep -F "  $node_archive" >node.sum
sha256sum --check --strict --quiet node.sum
tar -xJf "$node_archive" -C /usr/local --strip-components=1 --no-same-owner
