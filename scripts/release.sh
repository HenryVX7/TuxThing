#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
ROOT=$PWD

usage() {
  cat <<'USAGE'
scripts/release.sh X.Y.Z[-pre] --tag [--dry-run]
scripts/release.sh X.Y.Z[-pre] [--publish [--yes] [--notes FILE]] [--dry-run] [--out DIR]
scripts/release.sh --publish [--yes] [--notes FILE] [--dry-run] [--out DIR]
scripts/release.sh --publish --from-ci [--yes] [--notes FILE] [--dry-run] [--out DIR]
scripts/release.sh --artefacts [--unscanned] [--out DIR]

--tag: checks, personal-data scan, dependency check, version bump, a local commit and tag
vX.Y.Z, and nothing else. Pushing that tag makes the GitLab pipeline test and
build everything, the signed Windows installer included, and offer the publish
as a manual job (RELEASING.md). The other modes do the same work on this PC.

Release: checks, personal-data scan, dependency check, tests, version bump in rust/Cargo.toml,
desktop/ and packaging/rust/, a local commit and tag vX.Y.Z, Linux artefacts
from that tag and their scan. Without --publish nothing is pushed.
X.Y.Z --publish also pushes the branch and the tag to origin, then stops
until the tag pipeline has passed.

--publish, from the release commit on main: pushes the branch and vX.Y.Z to
origin when they are not there yet, stops unless the newest GitLab pipeline
for that tag and commit has passed, rebuilds and scans the artefacts, commits
the tree onto the local public branch as one child commit by the public
identity, tags it public/vX.Y.Z, scans it and its metadata, and after a y/N
prompt (--yes skips it) pushes it to github main (fast-forward only) and tag
vX.Y.Z and creates a GitHub release with the artefacts, marked pre-release
when the version has a -suffix. Run again after a failure, it continues where
it stopped. --notes replaces the generated release notes, which are kept as
release-notes.md in the output directory. --dry-run prints the commands
without pushing, asking GitLab or calling gh.

--publish --in-ci is what ci/github-release.sh runs in the tag pipeline: the
files of the earlier jobs are in the output directory, and it checks and scans
them like --from-ci and publishes without a question.

Outside CI the Windows installer is built and signed on Windows
(packaging/rust/README.md). Copied into the output directory with its .cer, it goes into SHA256SUMS. The
.cer must have the SHA-256 that packaging/rust/README.md documents and must
have signed the installer; that check needs osslsigncode and openssl.

--artefacts builds and scans the artefacts for the version already in
rust/Cargo.toml from HEAD, without tests, bump, commit or tag. --unscanned
lets it run without a denylist and says so; CI uses it when the
RELEASE_DENYLIST variable is not set.

--publish --from-ci, from the tagged release commit, downloads the
artefacts the tag pipeline uploaded to the GitLab package registry instead of
rebuilding them, checks them against their SHA256SUMS, checks that the source
tarball is exactly the tag's git archive, scans them and runs smoke.sh on
the binary.

The dependency check runs ci/cargo-deny.sh and npm audit, which the tag
pipeline must pass too, so that a new advisory does not cost a version. A
dry run includes it. It needs cargo, npm and the network.

Every --publish except a dry run needs GITLAB_TOKEN (read_api) for origin's
GitLab, exported in the environment and not typed on a command line. The API
is https://<origin's host>/api/v4; set GITLAB_API when the web host differs
from the SSH host in origin's URL.

Needs git config tuxthing.publicName and tuxthing.publicEmail (not for
--artefacts), an untracked .release-denylist or the file named by
RELEASE_DENYLIST (one extended regex per line, case-insensitive, UTF-8; a
line that is not valid stops the script), strings (binutils) and, for
--publish, remotes origin and github, a local branch public matching github
main, and gh logged in. NODE names a Node 24 for rust/tests/pilot.mjs and
rust/tests/mpris.mjs (which also needs dbus-daemon).
Builds go to release-rust/ under CARGO_TARGET_DIR, so other builds sharing
that directory cannot swap the binaries under test. CARGO_BUILD_JOBS is honoured.
USAGE
}

die() { echo "release: $*" >&2; exit 1; }
publish_command() {
  local options=(--publish)
  ((!FROM_CI)) || options+=(--from-ci)
  [[ -z "$NOTES" ]] || options+=(--notes "$NOTES")
  printf 'scripts/release.sh'
  printf ' %q' "${options[@]}" --out "$OUT"
}
say() { printf '\n==> %s\n' "$*"; }

VERSION=""; DRY=0; ARTEFACTS_ONLY=0; PUBLISH=0; PUBLISH_ONLY=0; YES=0; OUT=""; NOTES=""; UNSCANNED=0; FROM_CI=0; IN_CI=0; TAG_ONLY=0
while (($#)); do
  case "$1" in
    --dry-run) DRY=1 ;;
    --artefacts) ARTEFACTS_ONLY=1 ;;
    --unscanned) UNSCANNED=1 ;;
    --from-ci) FROM_CI=1 ;;
    --in-ci) IN_CI=1; YES=1 ;;
    --tag) TAG_ONLY=1 ;;
    --publish) PUBLISH=1 ;;
    --yes) YES=1 ;;
    --notes) shift; NOTES=$(realpath -m "${1:?--notes needs a file}") ;;
    --out) shift; OUT=${1:?--out needs a directory} ;;
    -h|--help) usage; exit 0 ;;
    -*) die "unknown option $1" ;;
    *) VERSION=$1 ;;
  esac
  shift
done

cargo_version() { sed -n '/^\[package\]/,/^\[/s/^version = "\(.*\)"/\1/p' rust/Cargo.toml | head -n1; }
SEMVER='^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.]+)?$'
((ARTEFACTS_ONLY && PUBLISH)) && die "--artefacts and --publish do not mix"
((PUBLISH)) || [[ $YES == 0 && -z "$NOTES" ]] || die "--yes and --notes need --publish"
((ARTEFACTS_ONLY)) || ((!UNSCANNED)) || die "--unscanned needs --artefacts"
if ((ARTEFACTS_ONLY)); then
  [[ -z "$VERSION" ]] || die "--artefacts uses the version in rust/Cargo.toml"
  VERSION=$(cargo_version)
elif ((PUBLISH)) && [[ -z "$VERSION" ]]; then
  PUBLISH_ONLY=1
  VERSION=$(cargo_version)
fi
((!FROM_CI || PUBLISH_ONLY)) || die "--from-ci needs --publish without a version, from the release tag that CI built"
((!IN_CI || (PUBLISH_ONLY && !FROM_CI))) || die "--in-ci needs --publish without a version or --from-ci"
((!IN_CI || DRY)) || [[ "${CI_COMMIT_TAG:-}" == "v$VERSION" ]] || die "--in-ci is for the pipeline of v$VERSION"
((!TAG_ONLY || !(ARTEFACTS_ONLY || PUBLISH || FROM_CI))) || die "--tag only goes with a version and --dry-run"
ORIGIN_TOKEN=${GITLAB_TOKEN:-}
export -n ORIGIN_TOKEN
unset GITLAB_TOKEN
((!PUBLISH || DRY || IN_CI)) || [[ -n "$ORIGIN_TOKEN" ]] || die "--publish needs GITLAB_TOKEN, a token with read_api for origin's GitLab"
[[ "$VERSION" =~ $SEMVER ]] || { usage >&2; exit 2; }
TAG="v$VERSION"
PACMAN_VERSION=${VERSION//-/}
WIN_INSTALLER="TuxThing_${VERSION}_x64-setup.exe"
WIN_CERT="TuxThing-code-signing.cer"
RPM_VERSION=${VERSION//-/\~}
SHARED_TARGET_DIR=${CARGO_TARGET_DIR:-$ROOT/rust/target}
TARGET_DIR=$SHARED_TARGET_DIR/release-rust
export CARGO_TARGET_DIR=$TARGET_DIR
OUT=$(realpath -m "${OUT:-$SHARED_TARGET_DIR/dist/$VERSION}")
NODE=${NODE:-node}
SOURCE_BRANCH=main
PUBLIC_BRANCH=public
GITHUB_BRANCH=main
PUBLIC_TAG="public/$TAG"
ARCH=$(uname -m)
KIND=release; GH_KIND=()
if [[ "$VERSION" == *-* ]]; then
  KIND=pre-release; GH_KIND=(--prerelease --latest=false)
fi

PUB_NAME=$(git config --get tuxthing.publicName || true)
PUB_EMAIL=$(git config --get tuxthing.publicEmail || true)
((ARTEFACTS_ONLY)) || [[ -n "$PUB_NAME" && -n "$PUB_EMAIL" ]] || die "set git config tuxthing.publicName / tuxthing.publicEmail first"
if [[ -n "${RELEASE_DENYLIST+set}" ]]; then
  DENYLIST=$RELEASE_DENYLIST; DENYLIST_NAME="the file named by RELEASE_DENYLIST"
else
  DENYLIST=.release-denylist; DENYLIST_NAME=.release-denylist
fi
SCANNING=1
if [[ -z "${RELEASE_DENYLIST+set}" && ! -e "$DENYLIST" && ! -L "$DENYLIST" ]]; then
  ((UNSCANNED)) || die "missing $DENYLIST (local list of personal patterns to keep out of the public repo)"
  SCANNING=0
fi
WORK=$(mktemp -d)
PATTERNS=$WORK/patterns
trap 'rm -rf "$WORK"' EXIT
ARCH_PACKAGES=()

bad_pattern() { die "line $1 of $DENYLIST_NAME $2; nothing was scanned"; }

load_patterns() {
  local line number=0 status
  [[ -f "$DENYLIST" && -r "$DENYLIST" ]] || die "$DENYLIST_NAME is not a readable file"
  LC_ALL=C tr -d '\000' <"$DENYLIST" | cmp -s - "$DENYLIST" || die "$DENYLIST_NAME has NUL bytes; save it as UTF-8"
  iconv -f UTF-8 -t UTF-8 <"$DENYLIST" >/dev/null 2>&1 || die "$DENYLIST_NAME is not UTF-8"
  : >"$PATTERNS"
  while IFS= read -r line || [[ -n "$line" ]]; do
    number=$((number + 1))
    line=${line%$'\r'}
    ((number > 1)) || line=${line#$'\xef\xbb\xbf'}
    [[ ! "$line" =~ ^[[:space:]]*(#|$) ]] || continue
    [[ ! "$line" =~ (^[[:space:]]|[[:space:]]$) ]] || bad_pattern "$number" "starts or ends with a space (write [ ] if it is meant)"
    [[ ! "${line//\\\\/}" =~ \\[ACDEFGHIJKLMNOPQRTUVXYZacdefghijklmnopqrtuvxyz0] ]] || bad_pattern "$number" "has an escape that extended regular expressions do not know, such as \\d (write [0-9])"
    printf '%s\n' "$line" >"$WORK/pattern"
    status=0
    echo | LC_ALL=C.UTF-8 grep -iE -f "$WORK/pattern" >/dev/null 2>"$WORK/pattern-errors" || status=$?
    ((status < 2)) && [[ ! -s "$WORK/pattern-errors" ]] || bad_pattern "$number" "is not a valid extended regular expression"
    ((status == 1)) || bad_pattern "$number" "matches every line"
    printf '%s\n' "$line" >>"$PATTERNS"
  done <"$DENYLIST"
  [[ -s "$PATTERNS" ]] || die "$DENYLIST_NAME has no patterns"
}

search() {
  local label=$1 status=0
  shift
  LC_ALL=C.UTF-8 grep -aiE -f "$PATTERNS" "$@" >"$WORK/hits" || status=$?
  case $status in
    1) ;;
    0)
      cut -c1-200 "$WORK/hits" | sed -n '1,20s/^/   /p'
      die "personal data found in $label (see .release-denylist); fix it first"
      ;;
    *) die "the personal-data scan of $label failed (grep exit status $status)" ;;
  esac
}

unscanned() {
  echo "   NOT SCANNED: no denylist, $1 is unchecked"
}

wide_text() {
  strings -a -n 4 -e l "$1" && strings -a -n 4 -e b "$1"
}

scan_files() {
  local file status=0 wide=$WORK/wide
  ((SCANNING)) || { unscanned "$2"; return; }
  find "$1" -mindepth 1 \( -type l -printf '%P\n%l\n' -o -printf '%P\n' \) >"$WORK/names"
  search "the file names in $2" -n "$WORK/names"
  pushd "$1" >/dev/null
  search "$2" -rn .
  LC_ALL=C grep -rlZaP '\x00' . >"$WORK/files" || status=$?
  popd >/dev/null
  ((status < 2)) || die "cannot look for UTF-16 text in $2 (grep exit status $status)"
  rm -rf "$wide"
  mkdir "$wide"
  while IFS= read -r -d '' file; do
    mkdir -p "$wide/${file%/*}"
    wide_text "$1/$file" >"$wide/$file" || die "cannot read UTF-16 text from $file in $2"
  done <"$WORK/files"
  pushd "$wide" >/dev/null
  search "UTF-16 text in $2" -rn .
  popd >/dev/null
  echo "   no denylisted patterns in $2 (names, contents, UTF-16 text)"
}

scan() {
  local tree=$WORK/tree
  ((SCANNING)) || { unscanned "$1"; return; }
  rm -rf "$tree" "$WORK/index"
  mkdir "$tree"
  GIT_INDEX_FILE=$WORK/index git read-tree "$1^{tree}"
  GIT_INDEX_FILE=$WORK/index git checkout-index -a --prefix="$tree/"
  scan_files "$tree" "$1"
}

scan_text() {
  ((SCANNING)) || { unscanned "$2"; return; }
  search "$2" -n "$1"
  echo "   no denylisted patterns in $2"
}

scan_metadata() {
  { git cat-file commit "$1^{commit}"; echo; git cat-file tag "$1"; } >"$WORK/metadata"
  scan_text "$WORK/metadata" "the commit and tag metadata of $1"
}

scan_installer() {
  ((SCANNING)) || { unscanned "$WIN_INSTALLER"; return; }
  { strings -a -n 12 "$OUT/$WIN_INSTALLER" && wide_text "$OUT/$WIN_INSTALLER"; } >"$WORK/installer-text" \
    || die "cannot read text from $WIN_INSTALLER"
  scan_text "$WORK/installer-text" "the readable text of $WIN_INSTALLER"
  scan_text "$OUT/$WIN_CERT" "$WIN_CERT"
}

((!SCANNING)) || load_patterns
command -v strings >/dev/null || die "strings (binutils) is needed to scan binaries"

newer_than() {
  local a=${1//-/\~} b=${2//-/\~}
  [[ "$a" != "$b" && "$(printf '%s\n%s\n' "$b" "$a" | sort -V | tail -n1)" == "$a" ]]
}

check_dependencies() {
  local failed=""
  say "Advisories and licences of the dependencies"
  ci/cargo-deny.sh || failed="ci/cargo-deny.sh"
  (cd desktop && npm audit --omit=dev) || failed="${failed:+$failed and }npm audit"
  [[ -z "$failed" ]] || die "$failed failed, and would fail the pipeline of $TAG too; nothing was tagged. RELEASING.md, CI, says what to do about a finding"
}

run_tests() {
  say "Tests"
  (
    cd rust
    cargo fmt --check
    cargo clippy --locked --all-targets -- -D warnings
    cargo test --locked
    cargo build --locked
  )
  npm ci --prefix scripts --no-audit --no-fund
  "$NODE" --test web/test/*.test.js
  "$NODE" scripts/check-es2018.js
  TUXTHING_BINARY="$TARGET_DIR/debug/tuxthing" "$NODE" --test rust/tests/pilot.mjs
  command -v dbus-daemon >/dev/null || die "dbus-daemon is needed by rust/tests/mpris.mjs"
  TUXTHING_BINARY="$TARGET_DIR/debug/tuxthing" "$NODE" --test rust/tests/mpris.mjs
  (cd desktop && npm ci --no-audit --no-fund && npm run check && npm run build)
}

set_version() {
  sed -i '/^\[package\]/,/^\[/s/^version = ".*"/version = "'"$VERSION"'"/' rust/Cargo.toml desktop/src-tauri/Cargo.toml
  sed -i '/^name = "tuxthing"$/{n;s/^version = ".*"/version = "'"$VERSION"'"/}' rust/Cargo.lock
  sed -i '/^name = "tuxthing-desktop"$/{n;s/^version = ".*"/version = "'"$VERSION"'"/}' desktop/src-tauri/Cargo.lock
  (cd desktop && npm version "$VERSION" --no-git-tag-version --allow-same-version >/dev/null)
  sed -i "s/^_tag=.*/_tag=$VERSION/; s/^pkgrel=.*/pkgrel=1/" \
    packaging/rust/arch/PKGBUILD packaging/rust/arch-desktop/PKGBUILD \
    packaging/rust/aur/PKGBUILD packaging/rust/aur-desktop/PKGBUILD
  local spec entry
  entry="* $(LC_ALL=C date +'%a %b %d %Y') $PUB_NAME <$PUB_EMAIL> - $RPM_VERSION-1"
  for spec in packaging/rust/fedora/tuxthing.spec packaging/rust/fedora/tuxthing-desktop.spec; do
    sed -i "s/^%global tag .*/%global tag $VERSION/; s/^Release:\( *\).*/Release:\11%{?dist}/" "$spec"
    if ! grep -q -- "> - $RPM_VERSION-1\$" "$spec"; then
      sed -i "/^%changelog\$/a $entry\n- Release $VERSION\n" "$spec"
    fi
  done
  [[ "$(cargo_version)" == "$VERSION" ]] || die "version bump in rust/Cargo.toml failed"
  grep -q "^version = \"$VERSION\"" desktop/src-tauri/Cargo.toml || die "version bump in desktop/src-tauri/Cargo.toml failed"
}

build_artefacts() {
  local rev=$1 name="tuxthing-$VERSION" arch=$ARCH
  mkdir -p "$OUT"
  rm -f "$OUT"/tuxthing-* "$OUT"/SHA256SUMS

  say "Source tarball from $rev"
  git archive --format=tar --prefix="$name/" "$rev" | gzip -n >"$OUT/$name.tar.gz"
  tar -xzf "$OUT/$name.tar.gz" -C "$WORK"
  scan_files "$WORK/$name" "$name.tar.gz"

  say "Vendored crates"
  (cd "$WORK/$name/rust" && cargo vendor --locked --quiet vendor >/dev/null)
  tar -C "$WORK/$name" --sort=name --owner=0 --group=0 --numeric-owner --mtime=@0 -cf - rust/vendor \
    | xz -T0 -9 >"$OUT/$name-vendor.tar.xz"

  say "Release binary"
  local cargo_home=${CARGO_HOME:-$HOME/.cargo}
  RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=$cargo_home=/cargo --remap-path-prefix=$WORK/$name=/build" \
    cargo build --release --locked --manifest-path "$WORK/$name/rust/Cargo.toml" --target-dir "$TARGET_DIR"
  local stage="$WORK/stage/$name-$arch-linux"
  mkdir -p "$stage/udev/optional"
  install -m755 "$TARGET_DIR/release/tuxthing" "$stage/tuxthing"
  install -m644 "$WORK/$name/packaging/rust/tuxthing.service" "$WORK/$name/packaging/rust/README.md" "$WORK/$name/LICENSE" "$stage/"
  install -m644 "$WORK/$name/packaging/rust/udev/60-tuxthing.rules" "$stage/udev/"
  install -m644 "$WORK/$name/packaging/rust/udev/optional/"*.rules "$stage/udev/optional/"
  scan_files "$stage" "$name-$arch-linux.tar.gz"
  SMOKE_PORT=${SMOKE_PORT:-8799} "$WORK/$name/packaging/rust/smoke.sh" "$stage/tuxthing" "$VERSION"
  tar -C "$WORK/stage" --sort=name --owner=0 --group=0 --numeric-owner -czf "$OUT/$name-$arch-linux.tar.gz" "$name-$arch-linux"
  finish_artefacts
}

gitlab_origin() {
  local url rest
  url=$(git remote get-url origin) || die "need a remote 'origin'"
  rest=${url#*://}
  rest=${rest#*@}
  if [[ "$url" == *://* ]]; then
    GITLAB_HOST=${rest%%/*}
    GITLAB_PATH=${rest#*/}
  else
    GITLAB_HOST=${rest%%:*}
    GITLAB_PATH=${rest#*:}
  fi
  GITLAB_HOST=${GITLAB_HOST%%:*}
  GITLAB_PATH=${GITLAB_PATH%.git}
  [[ -n "$GITLAB_HOST" && "$GITLAB_PATH" == */* ]] || die "cannot read a GitLab project from origin's URL"
  GITLAB_PROJECT="${GITLAB_API:-https://$GITLAB_HOST/api/v4}/projects/${GITLAB_PATH//\//%2F}"
}

gitlab_get() {
  curl -fsS --proto '=https' -H @<(printf 'PRIVATE-TOKEN: %s\n' "$ORIGIN_TOKEN") "$@"
}

pipeline_status() {
  "$NODE" -e '
    const [file, tag, sha] = process.argv.slice(1);
    const list = JSON.parse(require("fs").readFileSync(file, "utf8"));
    if (!Array.isArray(list)) throw new Error("not a list of pipelines");
    const own = list.filter((p) => p.ref === tag && p.sha === sha).sort((a, b) => b.id - a.id);
    console.log(own.length ? own[0].status : "missing");
  ' "$WORK/pipelines.json" "$TAG" "$1"
}

push_origin() {
  say "Push to origin (private)"
  run git push --atomic origin "HEAD:refs/heads/$SOURCE_BRANCH" "refs/tags/$TAG" \
    || die "origin did not take the push; nothing is on github. Fix that, then run $(publish_command)"
}

require_pipeline() {
  local commit status
  commit=$(git rev-parse "$TAG^{commit}")
  say "Pipeline of $TAG"
  if ((DRY)); then
    echo "   would require a passed GitLab pipeline for $TAG at $commit"
    return
  fi
  gitlab_origin
  gitlab_get --max-time 60 -o "$WORK/pipelines.json" "$GITLAB_PROJECT/pipelines?ref=$TAG&sha=$commit&order_by=id&sort=desc&per_page=20" \
    || die "could not ask GitLab about the $TAG pipeline; nothing is on github"
  status=$(pipeline_status "$commit" 2>/dev/null) || die "GitLab's answer about the $TAG pipeline is not a pipeline list; nothing is on github"
  case "$status" in
    success) echo "   passed for $commit" ;;
    missing) die "GitLab has no pipeline for $TAG at $commit yet; nothing is on github. Once it has passed, run $(publish_command)" ;;
    *) die "the $TAG pipeline is '$status', not passed; nothing is on github. Once it has passed, run $(publish_command)" ;;
  esac
}

fetch_ci_artefacts() {
  local name="tuxthing-$VERSION" base f
  gitlab_origin
  base="$GITLAB_PROJECT/packages/generic/tuxthing/$VERSION"
  mkdir -p "$OUT"
  rm -f "$OUT"/tuxthing-* "$OUT"/SHA256SUMS

  say "Artefacts from the $TAG pipeline"
  for f in SHA256SUMS "$name.tar.gz" "$name-vendor.tar.xz" "$name-$ARCH-linux.tar.gz"; do
    gitlab_get -L -o "$OUT/$f" "$base/$f" \
      || die "could not download $f from $base; did the $TAG pipeline finish?"
  done
  check_ci_artefacts
}

check_ci_artefacts() {
  local name="tuxthing-$VERSION" file
  find_arch_packages
  (cd "$OUT" && sha256sum --check --strict --quiet SHA256SUMS) || die "the files from CI do not match their SHA256SUMS"
  echo "   SHA256SUMS ok"
  [[ "$(gzip -dc "$OUT/$name.tar.gz" | sha256sum)" == "$(git archive --format=tar --prefix="$name/" "$TAG" | sha256sum)" ]] \
    || die "$name.tar.gz from CI is not git archive of $TAG"
  echo "   $name.tar.gz is git archive of $TAG"
  tar -xzf "$OUT/$name.tar.gz" -C "$WORK"
  scan_files "$WORK/$name" "$name.tar.gz"
  mkdir -p "$WORK/stage"
  tar -xzf "$OUT/$name-$ARCH-linux.tar.gz" -C "$WORK/stage"
  scan_files "$WORK/stage" "$name-$ARCH-linux.tar.gz"
  SMOKE_PORT=${SMOKE_PORT:-8799} env -u GH_TOKEN "$WORK/$name/packaging/rust/smoke.sh" "$WORK/stage/$name-$ARCH-linux/tuxthing" "$VERSION"
  for file in "${ARCH_PACKAGES[@]}"; do
    rm -rf "$WORK/package"
    mkdir "$WORK/package"
    tar --zstd -xf "$OUT/$file" -C "$WORK/package" || die "cannot unpack $file"
    scan_files "$WORK/package" "$file"
  done
  finish_artefacts
}

finish_artefacts() {
  local windows=()
  check_windows_installer
  [[ ! -f "$OUT/$WIN_INSTALLER" ]] || windows=("$WIN_INSTALLER" "$WIN_CERT")
  (cd "$OUT" && sha256sum tuxthing-* "${windows[@]}" >SHA256SUMS)
  say "Artefacts in $OUT"
  (cd "$OUT" && du -h tuxthing-* "${windows[@]}" SHA256SUMS | sed 's/^/   /')
  ((SCANNING)) || return 0
  echo "   not scanned: tuxthing-$VERSION-vendor.tar.xz (third-party crates from crates.io)"
  ((!${#windows[@]})) || echo "   not scanned: the packed files inside $WIN_INSTALLER, and its plain text shorter than 12 characters"
  echo "   not scanned: UTF-16 text outside ASCII, and compressed data inside other files"
}

documented_fingerprint() {
  git show HEAD:packaging/rust/README.md \
    | sed -nE "s/^- SHA-256 of \`$WIN_CERT\`: \`([0-9A-Fa-f]{64})\`\$/\1/p" | tr 'A-F' 'a-f'
}

check_windows_installer() {
  local documented actual tool
  say "Windows installer"
  if [[ ! -f "$OUT/$WIN_INSTALLER" ]]; then
    ((!IN_CI)) || die "missing $WIN_INSTALLER from the windows-installer job"
    cat <<STEPS
   Not built here. On the Windows PC with the signing key, from a clean checkout of $TAG:
     cd desktop; npm ci; npm run package
   That signs the app, the service and the installer (packaging/rust/README.md, Windows).
   Copy desktop/src-tauri/target/release/bundle/nsis/$WIN_INSTALLER
   and $WIN_CERT into $OUT. From $TAG,
     $(publish_command)
   adds them to SHA256SUMS, checks the signature and attaches them;
   --artefacts --out $OUT does the same without publishing.
STEPS
    return
  fi
  [[ -f "$OUT/$WIN_CERT" ]] || die "$WIN_INSTALLER is in $OUT without $WIN_CERT"
  for tool in osslsigncode openssl; do
    command -v "$tool" >/dev/null || die "$tool is needed to check the signature of $WIN_INSTALLER"
  done
  documented=$(documented_fingerprint)
  [[ "$documented" =~ ^[0-9a-f]{64}$ ]] || die "packaging/rust/README.md does not name one SHA-256 for $WIN_CERT"
  actual=$(sha256sum <"$OUT/$WIN_CERT")
  actual=${actual%% *}
  [[ "$actual" == "$documented" ]] || die "$WIN_CERT has SHA-256 $actual, but packaging/rust/README.md documents $documented"
  openssl x509 -inform DER -in "$OUT/$WIN_CERT" -out "$WORK/signing.pem" || die "$WIN_CERT is not a DER certificate"
  if ! osslsigncode verify -CAfile "$WORK/signing.pem" -require-leaf-hash "sha256:$documented" \
    -in "$OUT/$WIN_INSTALLER" >"$WORK/verify.log" 2>&1; then
    sed 's/^/   /' "$WORK/verify.log" | tail -20
    die "$WIN_INSTALLER does not verify against $WIN_CERT"
  fi
  echo "   $WIN_INSTALLER is signed by $WIN_CERT, the documented certificate"
  scan_installer
}

print_publish_command() {
  say "Not pushed or uploaded. Next:"
  cat <<STEPS
   1. Optional, the Windows installer: git push origin $SOURCE_BRANCH $TAG
      so the Windows PC can check out $TAG, build and sign it there (steps
      above) and copy it with $WIN_CERT into $OUT.
   2. From $TAG on $SOURCE_BRANCH:
        $(publish_command)
      Add --dry-run first to see every command it will run.
STEPS
}

print_after_publish() {
  say "After the GitHub release"
  cat <<STEPS
   AUR (account registration is closed for now, packaging/rust/README.md):
     cd packaging/rust/aur && updpkgsums && makepkg --printsrcinfo > .SRCINFO
     copy PKGBUILD, .SRCINFO and tuxthing.install into the tuxthing AUR clone,
     commit "tuxthing $PACMAN_VERSION-1" and push
     the same in packaging/rust/aur-desktop for the tuxthing-desktop clone (PKGBUILD, .SRCINFO)

   COPR (henryvx/TuxThing): point each package's Committish at $TAG and build it,
   the service first:
     copr-cli edit-package-scm henryvx/TuxThing --name tuxthing \\
       --clone-url https://github.com/$GITHUB_REPO.git --commit $TAG \\
       --spec packaging/rust/fedora/tuxthing.spec --method rpkg
     copr-cli build-package henryvx/TuxThing --name tuxthing
     copr-cli edit-package-scm henryvx/TuxThing --name tuxthing-desktop \\
       --clone-url https://github.com/$GITHUB_REPO.git --commit $TAG \\
       --spec packaging/rust/fedora/tuxthing-desktop.spec --method rpkg
     copr-cli build-package henryvx/TuxThing --name tuxthing-desktop
STEPS
}

run() {
  printf '   +'
  printf ' %q' "$@"
  echo
  ((DRY)) || "$@"
}

public_git() {
  GIT_AUTHOR_NAME="$PUB_NAME" GIT_AUTHOR_EMAIL="$PUB_EMAIL" \
  GIT_COMMITTER_NAME="$PUB_NAME" GIT_COMMITTER_EMAIL="$PUB_EMAIL" git "$@"
}

remote_ref() {
  git ls-remote "$1" "$2" | cut -f1
}

github_repo() {
  local url
  url=$(git config --get remote.github.url) || die "need a remote 'github'"
  [[ "$url" =~ github\.com[:/]([^/]+/[^/]+)$ ]] || die "remote 'github' is not a github.com URL"
  echo "${BASH_REMATCH[1]%.git}"
}

find_arch_packages() {
  local file
  ARCH_PACKAGES=()
  for file in "$OUT"/tuxthing-*.pkg.tar.zst; do
    [[ ! -f "$file" ]] || ARCH_PACKAGES+=("${file##*/}")
  done
  ((!IN_CI || ${#ARCH_PACKAGES[@]} == 2)) || die "expected the two packages of the arch-packages job, found ${#ARCH_PACKAGES[@]}"
}

release_files() {
  find_arch_packages
  FILES=("tuxthing-$VERSION.tar.gz" "tuxthing-$VERSION-vendor.tar.xz" "tuxthing-$VERSION-$ARCH-linux.tar.gz" "${ARCH_PACKAGES[@]}" SHA256SUMS)
  WINDOWS=0
  if [[ -f "$OUT/$WIN_INSTALLER" ]]; then
    [[ -f "$OUT/$WIN_CERT" ]] || die "$WIN_INSTALLER is in $OUT without $WIN_CERT"
    FILES+=("$WIN_INSTALLER" "$WIN_CERT")
    WINDOWS=1
  fi
}

write_notes() {
  NOTES_FILE=$OUT/release-notes.md
  NOTES_DRAFT=$WORK/notes.md
  if [[ -n "$NOTES" ]]; then
    [[ -f "$NOTES" ]] || die "no notes file $NOTES"
    cp "$NOTES" "$NOTES_DRAFT"
  else
    {
      if [[ "$KIND" == pre-release ]]; then
        echo "Pre-release of TuxThing $TAG."
      else
        echo "TuxThing $TAG."
      fi
      echo
      echo "- \`tuxthing-$VERSION-$ARCH-linux.tar.gz\`: the service binary for $ARCH Linux with its systemd user unit and udev rules"
      echo "- \`tuxthing-$VERSION.tar.gz\`: source"
      echo "- \`tuxthing-$VERSION-vendor.tar.xz\`: vendored crates for offline builds (Fedora)"
      if ((${#ARCH_PACKAGES[@]})); then
        echo "- \`tuxthing-$PACMAN_VERSION-*.pkg.tar.zst\` and \`tuxthing-desktop-$PACMAN_VERSION-*.pkg.tar.zst\`: Arch packages of the service and the tray app"
      fi
      if ((WINDOWS)); then
        echo "- \`$WIN_INSTALLER\`: Windows installer, signed with a self-signed certificate; \`$WIN_CERT\` is its public certificate"
      fi
      echo "- \`SHA256SUMS\`: checksums of the files above"
    } >"$NOTES_DRAFT"
  fi
  scan_text "$NOTES_DRAFT" "the release notes"
  ((DRY)) || { mkdir -p "$OUT" && cp "$NOTES_DRAFT" "$NOTES_FILE"; }
}

publish_checks() {
  git remote get-url origin >/dev/null || die "need a remote 'origin'"
  GITHUB_REPO=$(github_repo)
  [[ "$BRANCH" == "$SOURCE_BRANCH" ]] || die "publish from $SOURCE_BRANCH, not $BRANCH"
  gitlab_origin
  command -v "$NODE" >/dev/null || die "$NODE is needed; set NODE to a Node 24"
  ORIGIN_READY=0
  git fetch -q origin
  if ((IN_CI)); then
    git merge-base --is-ancestor HEAD "origin/$SOURCE_BRANCH" || die "$TAG is not on origin/$SOURCE_BRANCH"
    [[ "$(git rev-parse "$TAG^{commit}")" == "$(git rev-parse HEAD)" ]] || die "HEAD is not $TAG"
    ORIGIN_READY=1
  elif ((PUBLISH_ONLY)); then
    git merge-base --is-ancestor "origin/$SOURCE_BRANCH" HEAD || die "origin/$SOURCE_BRANCH is not an ancestor of HEAD (pull first)"
    git rev-parse -q --verify "refs/tags/$TAG" >/dev/null || die "no tag $TAG: run scripts/release.sh $VERSION --out $(printf %q "$OUT") first"
    [[ "$(git rev-parse "$TAG^{commit}")" == "$(git rev-parse HEAD)" ]] || die "HEAD is not $TAG: check out the release commit"
    local origin_tag
    origin_tag=$(remote_ref origin "refs/tags/$TAG")
    [[ -z "$origin_tag" || "$origin_tag" == "$(git rev-parse "refs/tags/$TAG")" ]] || die "origin has a different $TAG"
    [[ -z "$origin_tag" || "$(git rev-parse "origin/$SOURCE_BRANCH")" != "$(git rev-parse HEAD)" ]] || ORIGIN_READY=1
  else
    [[ "$(git rev-parse HEAD)" == "$(git rev-parse "origin/$SOURCE_BRANCH")" ]] || die "$BRANCH differs from origin/$SOURCE_BRANCH (push or pull first)"
    [[ -z "$(remote_ref origin "refs/tags/$TAG")" ]] || die "origin already has $TAG"
    git rev-parse -q --verify "refs/tags/$PUBLIC_TAG" >/dev/null && die "tag $PUBLIC_TAG already exists"
  fi
  git rev-parse -q --verify "refs/heads/$PUBLIC_BRANCH" >/dev/null \
    || die "missing local branch '$PUBLIC_BRANCH': git fetch github && git branch $PUBLIC_BRANCH github/$GITHUB_BRANCH"
  check_github
  if ((!DRY)); then
    command -v gh >/dev/null || die "gh (GitHub CLI) is not installed"
    gh auth status >/dev/null 2>&1 || die "gh is not logged in: gh auth login"
    check_github_release
  fi
  release_files
  write_notes
  echo "   github: $GITHUB_REPO, branch $GITHUB_BRANCH"
}

check_github() {
  local main tag expected public=""
  main=$(remote_ref github "refs/heads/$GITHUB_BRANCH") || die "cannot read github"
  tag=$(remote_ref github "refs/tags/$TAG") || die "cannot read github"
  GITHUB_PUSHED=0
  expected=$(git rev-parse "refs/heads/$PUBLIC_BRANCH")
  if git rev-parse -q --verify "refs/tags/$PUBLIC_TAG" >/dev/null; then
    public=$(git rev-parse "$PUBLIC_TAG^{commit}")
    expected=$(git rev-parse "$public~1")
  fi
  if [[ -n "$tag" ]]; then
    [[ -n "$public" ]] || die "github already has $TAG, but this clone has no $PUBLIC_TAG; publish from the clone that pushed it"
    [[ "$tag" == "$(git rev-parse "refs/tags/$PUBLIC_TAG")" ]] || die "github has a different $TAG than the local $PUBLIC_TAG"
    expected=$public
  fi
  [[ "$main" == "$expected" || ( -n "$public" && "$main" == "$public" ) ]] \
    || die "github $GITHUB_BRANCH is at ${main:-nothing}, local $PUBLIC_BRANCH expects $expected; fetch github and find out why (never force)"
  [[ -z "$tag" ]] || GITHUB_PUSHED=1
}

check_github_release() {
  local draft
  if draft=$(gh release view "$TAG" --repo "$GITHUB_REPO" --json isDraft --jq .isDraft 2>"$WORK/gh-errors"); then
    [[ "$draft" == false ]] || die "GitHub has an unfinished draft release $TAG; delete it (gh release delete $TAG --repo $GITHUB_REPO, which keeps the tag), then run $(publish_command)"
    die "GitHub already has a release $TAG; compare its files with $OUT/SHA256SUMS"
  fi
  grep -q 'release not found' "$WORK/gh-errors" || die "cannot tell whether GitHub has a release $TAG; check gh and the network"
}

mirror_public() {
  if git rev-parse -q --verify "refs/tags/$PUBLIC_TAG" >/dev/null; then
    [[ "$(git rev-parse "$PUBLIC_TAG^{tree}")" == "$(git rev-parse "$TAG^{tree}")" ]] || die "$PUBLIC_TAG exists with a different tree"
    if [[ "$(git rev-parse "refs/heads/$PUBLIC_BRANCH")" == "$(git rev-parse "$PUBLIC_TAG^{commit}~1")" ]]; then
      git update-ref -m "release: $TAG" "refs/heads/$PUBLIC_BRANCH" "$PUBLIC_TAG^{commit}" "$PUBLIC_TAG^{commit}~1"
    fi
    [[ "$(git rev-parse "refs/heads/$PUBLIC_BRANCH")" == "$(git rev-parse "$PUBLIC_TAG^{commit}")" ]] || die "$PUBLIC_BRANCH is not at $PUBLIC_TAG"
    echo "   reusing $PUBLIC_TAG"
  else
    local parent commit
    parent=$(git rev-parse "refs/heads/$PUBLIC_BRANCH")
    [[ "$(git rev-parse "$parent^{tree}")" != "$(git rev-parse "$TAG^{tree}")" ]] || die "$PUBLIC_BRANCH already has this tree; nothing to release"
    commit=$(public_git commit-tree "$TAG^{tree}" -p "$parent" -m "TuxThing $TAG")
    public_git tag -a --no-sign "$PUBLIC_TAG" -m "TuxThing $TAG" "$commit"
    git update-ref -m "release: $TAG" "refs/heads/$PUBLIC_BRANCH" "$commit" "$parent"
  fi
  scan "$PUBLIC_TAG"
  scan_metadata "$PUBLIC_TAG"
}

publish() {
  local paths=() f
  for f in "${FILES[@]}"; do
    ((DRY)) || [[ -f "$OUT/$f" ]] || die "missing $OUT/$f"
    paths+=("$OUT/$f")
  done
  local github_push=(git push --atomic github "refs/heads/$PUBLIC_BRANCH:refs/heads/$GITHUB_BRANCH" "refs/tags/$PUBLIC_TAG:refs/tags/$TAG")
  local release=(gh release create "$TAG" --repo "$GITHUB_REPO" --title "TuxThing $TAG" --notes-file "$NOTES_FILE"
    "${GH_KIND[@]}" --verify-tag "${paths[@]}")

  say "Mirror to $PUBLIC_BRANCH"
  if ((DRY)); then
    echo "   would commit $TAG's tree onto $PUBLIC_BRANCH as $PUB_NAME <$PUB_EMAIL>, tag $PUBLIC_TAG and scan it"
  else
    mirror_public
    git log --format='   %h %an <%ae> | %s' -1 "$PUBLIC_BRANCH"
    git diff --stat "$PUBLIC_BRANCH~1" "$PUBLIC_BRANCH" | tail -n1 | sed 's/^/  /'
  fi

  say "Summary"
  echo "   origin: $SOURCE_BRANCH + $TAG"
  echo "   github: $PUBLIC_BRANCH -> $GITHUB_BRANCH, $PUBLIC_TAG -> $TAG"
  echo "   $KIND $TAG on $GITHUB_REPO with:"
  if ((DRY)); then
    printf '     %s\n' "${FILES[@]}"
  else
    (cd "$OUT" && du -h "${FILES[@]}" | sed 's/^/     /')
  fi
  ((WINDOWS)) || echo "   no Windows installer in $OUT: this release is Linux only"
  echo "   notes:"
  sed 's/^/     /' "$NOTES_DRAFT"

  if ((!DRY && !YES)); then
    local ans=""
    read -r -p "Publish $TAG to github $GITHUB_BRANCH as a $KIND? [y/N] " ans || true
    if [[ "$ans" != [yY] ]]; then
      echo "   not published. When ready, run from $TAG: $(publish_command)"
      exit 0
    fi
  fi

  say "Push to github (public)"
  ((DRY)) || check_github
  if ((GITHUB_PUSHED)); then
    echo "   already there from an earlier run"
  else
    run "${github_push[@]}" \
      || die "github did not take the push; the branch and the tag move together, so run $(publish_command)"
  fi
  say "GitHub $KIND"
  run "${release[@]}" || die "github has $GITHUB_BRANCH and $TAG, but the release was not created. Fix that, then run the gh command above (its files are in $OUT) or $(publish_command)"
  ((DRY)) && say "Dry run: nothing pushed, no gh call made"
  ((IN_CI)) || print_after_publish
}

if ((!ARTEFACTS_ONLY)); then
  printf '%s <%s>\n' "$PUB_NAME" "$PUB_EMAIL" >"$WORK/identity"
  scan_text "$WORK/identity" "the public identity"
fi

if ((ARTEFACTS_ONLY)); then
  say "Personal-data scan of HEAD"
  scan HEAD
  [[ -z "$(git status --porcelain)" ]] || echo "   note: uncommitted changes are not in the artefacts"
  build_artefacts HEAD
  exit 0
fi

if ((PUBLISH_ONLY)); then
  say "Checks"
  [[ -z "$(git status --porcelain)" ]] || die "working tree not clean"
  BRANCH=$(git symbolic-ref --short HEAD)
  publish_checks
  say "Personal-data scan of $TAG"
  scan "$TAG"
  ((ORIGIN_READY)) || push_origin
  ((IN_CI)) || require_pipeline
  if ((DRY && FROM_CI)); then
    say "Dry run: would download, check and scan the artefacts of the $TAG pipeline into $OUT"
  elif ((DRY)); then
    say "Dry run: would rebuild and scan the artefacts of $TAG into $OUT"
  elif ((FROM_CI)); then
    fetch_ci_artefacts
  elif ((IN_CI)); then
    say "Artefacts of the $TAG pipeline"
    check_ci_artefacts
  else
    build_artefacts "$TAG"
  fi
  release_files
  publish
  exit 0
fi

say "Checks"
[[ -z "$(git status --porcelain)" ]] || die "working tree not clean"
BRANCH=$(git symbolic-ref --short HEAD)
if UPSTREAM=$(git rev-parse --abbrev-ref --symbolic-full-name '@{u}' 2>/dev/null); then
  git fetch -q "${UPSTREAM%%/*}"
  [[ "$(git rev-parse HEAD)" == "$(git rev-parse "$UPSTREAM")" ]] || die "$BRANCH differs from $UPSTREAM (push or pull first)"
fi
git rev-parse -q --verify "refs/tags/$TAG" >/dev/null && die "tag $TAG already exists"
CURRENT=$(cargo_version)
newer_than "$VERSION" "$CURRENT" || [[ "$VERSION" == "$CURRENT" ]] || die "$VERSION is older than rust/Cargo.toml's $CURRENT"
LAST=$(git describe --tags --abbrev=0 --match 'v[0-9]*' 2>/dev/null || echo v0.0.0)
newer_than "$VERSION" "${LAST#v}" || die "$VERSION is not newer than $LAST"
echo "   $BRANCH: $LAST -> $TAG (pacman $PACMAN_VERSION, rpm $RPM_VERSION)"
((PUBLISH)) && publish_checks

say "Personal-data scan of HEAD"
scan HEAD
check_dependencies

if ((DRY && TAG_ONLY)); then
  say "Dry run: would bump to $VERSION, commit and tag $TAG"
  exit 0
fi

if ((DRY)); then
  say "Dry run: would test, bump to $VERSION, commit, tag $TAG and build artefacts into $OUT"
  if ((PUBLISH)); then
    push_origin
    require_pipeline
    publish
  fi
  exit 0
fi

((TAG_ONLY)) || run_tests

say "Bump version to $VERSION"
set_version
git add rust/Cargo.toml rust/Cargo.lock desktop/src-tauri/Cargo.toml desktop/src-tauri/Cargo.lock \
  desktop/package.json desktop/package-lock.json packaging/rust
git commit -q --allow-empty -m "Release $TAG"
git tag -a "$TAG" -m "TuxThing $TAG"
echo "   committed and tagged $TAG locally"

say "Personal-data scan of $TAG"
scan "$TAG"
if ((TAG_ONLY)); then
  say "Nothing is pushed yet. To build the release in GitLab:"
  echo "     git push --atomic origin $SOURCE_BRANCH $TAG"
  echo "   Then start the github-release job in the tag's pipeline."
  exit 0
fi
build_artefacts "$TAG"
if ((PUBLISH)); then
  push_origin
  require_pipeline
  release_files
  publish
else
  print_publish_command
fi
