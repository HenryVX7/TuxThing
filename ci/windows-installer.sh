#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

target=x86_64-pc-windows-msvc
certificate=TuxThing-code-signing.cer

fail() { echo "windows-installer: $*" >&2; exit 1; }

if ((EUID == 0)); then
  ci/windows-tools.sh libayatana-appindicator3-dev nsis openssl osslsigncode
  exec ci/as-builder.sh "$0" "$@"
fi

out=$(realpath -m "${1:-windows}")
key=$(mktemp -d)
trap 'rm -rf "$key"' EXIT
pfx=${WINDOWS_SIGNING_PFX:-}
password=${WINDOWS_SIGNING_PASSWORD:-}
unset WINDOWS_SIGNING_PFX WINDOWS_SIGNING_PASSWORD
if [[ -z "${CI_COMMIT_TAG:-}" ]]; then
  pfx="" password=""
fi
[[ -n "$pfx" && -n "$password" || -z "$pfx$password" ]] || fail "set both WINDOWS_SIGNING_PFX and WINDOWS_SIGNING_PASSWORD"

options=()
if [[ -n "$pfx" ]]; then
  base64 -d <<<"$pfx" >"$key/key.pfx" || fail "WINDOWS_SIGNING_PFX is not base64"
  printf '%s' "$password" >"$key/password"
  openssl pkcs12 -in "$key/key.pfx" -passin "file:$key/password" -clcerts -nokeys -out "$key/signing.pem" 2>/dev/null \
    || fail "WINDOWS_SIGNING_PASSWORD does not open WINDOWS_SIGNING_PFX"
  openssl x509 -in "$key/signing.pem" -outform DER -out "$key/$certificate"
  documented=$(sed -nE "s/^- SHA-256 of \`$certificate\`: \`([0-9A-Fa-f]{64})\`\$/\1/p" packaging/rust/README.md | tr 'A-F' 'a-f')
  actual=$(sha256sum <"$key/$certificate")
  [[ "${actual%% *}" == "$documented" ]] || fail "the signing certificate has SHA-256 ${actual%% *}, but packaging/rust/README.md documents $documented"
  export TUXTHING_SIGN_PFX=$key/key.pfx TUXTHING_SIGN_PASSWORD_FILE=$key/password
else
  [[ -z "${CI_COMMIT_TAG:-}" ]] || fail "a release needs WINDOWS_SIGNING_PFX and WINDOWS_SIGNING_PASSWORD (RELEASING.md, CI secrets)"
  echo "windows-installer: not a tag, so this installer is unsigned and only for testing"
  options=(--no-sign)
fi

mkdir -p "desktop/src-tauri/target/$target/release" desktop/src-tauri/binaries
cp ci-out/windows/tuxthing-desktop.exe "desktop/src-tauri/target/$target/release/"
cp "ci-out/windows/tuxthing-$target.exe" desktop/src-tauri/binaries/
(cd desktop && npm ci --ignore-scripts --no-audit --no-fund && npm run package -- bundle "${options[@]}")

version=$(ci/release-version.sh | sed -n 's/^TUXTHING_VERSION=//p')
installer=TuxThing_${version}_x64-setup.exe
built=desktop/src-tauri/target/$target/release/bundle/nsis/$installer
[[ -f "$built" ]] || fail "missing $built"
rm -rf "$out"
mkdir -p "$out"
if [[ -n "$pfx" ]]; then
  osslsigncode verify -CAfile "$key/signing.pem" -require-leaf-hash "sha256:$documented" -in "$built" >"$key/verify.log" 2>&1 \
    || { cat "$key/verify.log"; fail "$installer does not verify"; }
  cp "$built" "$key/$certificate" "$out/"
  echo "windows-installer: $installer is signed by the documented certificate"
else
  cp "$built" "$out/${installer%.exe}-unsigned.exe"
fi
(cd "$out" && sha256sum -- *)
