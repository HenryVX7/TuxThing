#!/usr/bin/env bash
set -euo pipefail

file=${1:?usage: sign-windows.sh FILE}
: "${TUXTHING_SIGN_PFX:?the PFX file with the signing key}" "${TUXTHING_SIGN_PASSWORD_FILE:?the file with its password}"

signed=$(mktemp -d)
trap 'rm -rf "$signed"' EXIT
for server in http://timestamp.digicert.com http://timestamp.sectigo.com http://timestamp.globalsign.com/tsa/r6advanced1; do
  rm -f "$signed/out"
  if osslsigncode sign -pkcs12 "$TUXTHING_SIGN_PFX" -readpass "$TUXTHING_SIGN_PASSWORD_FILE" \
    -h sha256 -n TuxThing -ts "$server" -in "$file" -out "$signed/out" >"$signed/log" 2>&1; then
    cat "$signed/out" >"$file"
    echo "signed ${file##*/} ($server)"
    exit 0
  fi
  sed 's/^/   /' "$signed/log" >&2
  echo "sign-windows: signing ${file##*/} with the timestamp server $server failed" >&2
done
echo "sign-windows: could not sign ${file##*/} with a timestamp" >&2
exit 1
