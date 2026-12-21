#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
ROOT=$PWD

usage() {
  cat <<'USAGE'
scripts/release.sh X.Y.Z[-pre] [--publish [--yes] [--notes FILE]] [--dry-run] [--out DIR]
scripts/release.sh --publish [--yes] [--notes FILE] [--dry-run] [--out DIR]
scripts/release.sh --publish --from-ci [--yes] [--notes FILE] [--dry-run] [--out DIR]
scripts/release.sh --artefacts [--unscanned] [--out DIR]

Release: checks, personal-data scan, tests, version bump in rust/Cargo.toml,
desktop/ and packaging/rust/, a local commit and tag vX.Y.Z, Linux artefacts
from that tag and their scan. Without --publish nothing is pushed.

--publish, from the release commit on main (or right after a
release with X.Y.Z --publish): rebuilds and scans the artefacts, pushes the
branch and vX.Y.Z to origin, commits the tree onto the local public branch
as one child commit by the public identity, tags it public/vX.Y.Z, scans it
and the release notes, and after a y/N prompt (--yes skips it) pushes it to
github main (fast-forward only) and tag vX.Y.Z and creates a GitHub release
with the artefacts, marked pre-release when the version has a -suffix.
--notes replaces the generated release notes. --dry-run prints the commands
without pushing or calling gh.

The Windows installer is built and signed on Windows (packaging/rust/README.md).
Copied into the output directory with its .cer, it goes into SHA256SUMS, and
its signature is checked with osslsigncode when that is installed.

--artefacts builds and scans the artefacts for the version already in
rust/Cargo.toml from HEAD, without tests, bump, commit or tag. --unscanned
lets it run without a denylist and says so; CI uses it when the
RELEASE_DENYLIST variable is not set.

--publish --from-ci, from the tagged release commit, downloads the
artefacts the tag pipeline uploaded to the GitLab package registry instead of
rebuilding them, checks them against their SHA256SUMS, checks that the source
tarball is exactly the tag's git archive, scans them and runs smoke.sh on
the binary. It needs GITLAB_TOKEN (read_api) for origin's GitLab.

Needs git config tuxthing.publicName and tuxthing.publicEmail (not for
--artefacts), an untracked .release-denylist or the file named by
RELEASE_DENYLIST (one extended regex per line, case-insensitive) and, for
--publish, remotes origin and github, a local branch public matching github
main, and gh logged in. NODE names a Node 24 for rust/tests/pilot.mjs and
rust/tests/mpris.mjs (which also needs dbus-daemon).
Builds go to release-rust/ under CARGO_TARGET_DIR, so other builds sharing
that directory cannot swap the binaries under test. CARGO_BUILD_JOBS is honoured.
USAGE
}

die() { echo "release: $*" >&2; exit 1; }
say() { printf '\n==> %s\n' "$*"; }

VERSION=""; DRY=0; ARTEFACTS_ONLY=0; PUBLISH=0; PUBLISH_ONLY=0; YES=0; OUT=""; NOTES=""; UNSCANNED=0; FROM_CI=0
while (($#)); do
  case "$1" in
    --dry-run) DRY=1 ;;
    --artefacts) ARTEFACTS_ONLY=1 ;;
    --unscanned) UNSCANNED=1 ;;
    --from-ci) FROM_CI=1 ;;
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
((!FROM_CI)) || [[ -n "${GITLAB_TOKEN:-}" ]] || die "--from-ci needs GITLAB_TOKEN, a token with read_api for origin's GitLab"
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
DENYLIST=${RELEASE_DENYLIST:-.release-denylist}
SCANNING=1
if [[ ! -f "$DENYLIST" ]]; then
  ((UNSCANNED)) || die "missing $DENYLIST (local list of personal patterns to keep out of the public repo)"
  SCANNING=0
fi
PATTERNS=$(mktemp)
WORK=$(mktemp -d)
trap 'rm -rf "$PATTERNS" "$WORK"' EXIT
if ((SCANNING)); then
  grep -vE '^\s*(#|$)' "$DENYLIST" >"$PATTERNS" || true
  [[ -s "$PATTERNS" ]] || die "$DENYLIST has no patterns"
fi

scan() {
  local hits
  ((SCANNING)) || { echo "   NOT SCANNED: no denylist, $1 is unchecked"; return; }
  hits=$(git grep -nIiE -f "$PATTERNS" "$1" -- . || true)
  if [[ -n "$hits" ]]; then
    echo "$hits" | sed 's/^/   /' | head -20
    die "personal data found in $1 (see .release-denylist); fix it first"
  fi
  echo "   no denylisted patterns in $1"
}

scan_files() {
  local hits
  ((SCANNING)) || { echo "   NOT SCANNED: no denylist, $2 is unchecked"; return; }
  hits=$(grep -rnaiE -f "$PATTERNS" "$1" | cut -c1-200 || true)
  if [[ -n "$hits" ]]; then
    echo "$hits" | sed 's/^/   /' | head -20
    die "personal data found in $2 (see .release-denylist)"
  fi
  echo "   no denylisted patterns in $2"
}

scan_text() {
  local hits
  ((SCANNING)) || { echo "   NOT SCANNED: no denylist, $2 is unchecked"; return; }
  hits=$(grep -niE -f "$PATTERNS" "$1" | cut -c1-200 || true)
  if [[ -n "$hits" ]]; then
    echo "$hits" | sed 's/^/   /' | head -20
    die "personal data found in $2 (see .release-denylist)"
  fi
  echo "   no denylisted patterns in $2"
}

newer_than() {
  local a=${1//-/\~} b=${2//-/\~}
  [[ "$a" != "$b" && "$(printf '%s\n%s\n' "$b" "$a" | sort -V | tail -n1)" == "$a" ]]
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
  [[ -n "$GITLAB_HOST" && "$GITLAB_PATH" == */* ]] || die "cannot read a GitLab project from origin's URL $url"
}

fetch_ci_artefacts() {
  local name="tuxthing-$VERSION" base f
  [[ -n "${GITLAB_TOKEN:-}" ]] || die "--from-ci needs GITLAB_TOKEN, a token with read_api for origin's GitLab"
  gitlab_origin
  base="${GITLAB_API:-https://$GITLAB_HOST/api/v4}/projects/${GITLAB_PATH//\//%2F}/packages/generic/tuxthing/$VERSION"
  mkdir -p "$OUT"
  rm -f "$OUT"/tuxthing-* "$OUT"/SHA256SUMS

  say "Artefacts from the $TAG pipeline"
  for f in SHA256SUMS "$name.tar.gz" "$name-vendor.tar.xz" "$name-$ARCH-linux.tar.gz"; do
    curl -fsSL --proto '=https' -H @<(printf 'PRIVATE-TOKEN: %s\n' "$GITLAB_TOKEN") -o "$OUT/$f" "$base/$f" \
      || die "could not download $f from $base; did the $TAG pipeline finish?"
  done
  (cd "$OUT" && sha256sum --check --strict --quiet SHA256SUMS) || die "the downloaded files do not match their SHA256SUMS"
  echo "   SHA256SUMS ok"
  [[ "$(gzip -dc "$OUT/$name.tar.gz" | sha256sum)" == "$(git archive --format=tar --prefix="$name/" "$TAG" | sha256sum)" ]] \
    || die "$name.tar.gz from CI is not git archive of $TAG"
  echo "   $name.tar.gz is git archive of $TAG"
  tar -xzf "$OUT/$name.tar.gz" -C "$WORK"
  scan_files "$WORK/$name" "$name.tar.gz"
  mkdir -p "$WORK/stage"
  tar -xzf "$OUT/$name-$ARCH-linux.tar.gz" -C "$WORK/stage"
  scan_files "$WORK/stage/$name-$ARCH-linux" "$name-$ARCH-linux.tar.gz"
  SMOKE_PORT=${SMOKE_PORT:-8799} "$WORK/$name/packaging/rust/smoke.sh" "$WORK/stage/$name-$ARCH-linux/tuxthing" "$VERSION"
  finish_artefacts
}

finish_artefacts() {
  local windows=() f
  for f in "$WIN_INSTALLER" "$WIN_CERT"; do
    [[ -f "$OUT/$f" ]] && windows+=("$f")
  done
  (cd "$OUT" && sha256sum tuxthing-* "${windows[@]}" >SHA256SUMS)
  say "Artefacts in $OUT"
  (cd "$OUT" && du -h tuxthing-* "${windows[@]}" SHA256SUMS | sed 's/^/   /')
  check_windows_installer
}

check_windows_installer() {
  say "Windows installer"
  if [[ ! -f "$OUT/$WIN_INSTALLER" ]]; then
    cat <<STEPS
   Not built here. On the Windows PC with the signing key, from a clean checkout of $TAG:
     cd desktop; npm ci; npm run package
   That signs the app, the service and the installer (packaging/rust/README.md, Windows).
   Copy desktop/src-tauri/target/release/bundle/nsis/$WIN_INSTALLER
   and $WIN_CERT into $OUT. scripts/release.sh --publish --out $OUT
   from $TAG adds them to SHA256SUMS, checks the signature and attaches them;
   --artefacts --out $OUT does the same without publishing.
STEPS
    return
  fi
  if [[ ! -f "$OUT/$WIN_CERT" ]]; then
    echo "   $WIN_CERT is not in $OUT: signature not checked"
    return
  fi
  if ! command -v osslsigncode >/dev/null || ! command -v openssl >/dev/null; then
    echo "   osslsigncode or openssl not installed: signature not checked here"
    return
  fi
  openssl x509 -inform DER -in "$OUT/$WIN_CERT" -out "$WORK/signing.pem"
  if osslsigncode verify -CAfile "$WORK/signing.pem" -in "$OUT/$WIN_INSTALLER" >"$WORK/verify.log" 2>&1; then
    echo "   $WIN_INSTALLER is signed by $WIN_CERT"
  else
    sed 's/^/   /' "$WORK/verify.log" | tail -20
    die "$WIN_INSTALLER does not verify against $WIN_CERT"
  fi
}

print_publish_command() {
  say "Not pushed or uploaded. Next:"
  cat <<STEPS
   1. Optional, the Windows installer: git push origin $SOURCE_BRANCH $TAG
      so the Windows PC can check out $TAG, build and sign it there (steps
      above) and copy it with $WIN_CERT into $OUT.
   2. From $TAG on $SOURCE_BRANCH:
        scripts/release.sh --publish --out $OUT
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
  [[ "$url" =~ github\.com[:/]([^/]+/[^/]+)$ ]] || die "remote 'github' is not a github.com URL: $url"
  echo "${BASH_REMATCH[1]%.git}"
}

release_files() {
  FILES=("tuxthing-$VERSION.tar.gz" "tuxthing-$VERSION-vendor.tar.xz" "tuxthing-$VERSION-$ARCH-linux.tar.gz" SHA256SUMS)
  WINDOWS=0
  if [[ -f "$OUT/$WIN_INSTALLER" ]]; then
    [[ -f "$OUT/$WIN_CERT" ]] || die "$WIN_INSTALLER is in $OUT without $WIN_CERT"
    FILES+=("$WIN_INSTALLER" "$WIN_CERT")
    WINDOWS=1
  fi
}

write_notes() {
  NOTES_FILE=$WORK/notes.md
  if [[ -n "$NOTES" ]]; then
    [[ -f "$NOTES" ]] || die "no notes file $NOTES"
    cp "$NOTES" "$NOTES_FILE"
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
      if ((WINDOWS)); then
        echo "- \`$WIN_INSTALLER\`: Windows installer, signed with a self-signed certificate; \`$WIN_CERT\` is its public certificate"
      fi
      echo "- \`SHA256SUMS\`: checksums of the files above"
    } >"$NOTES_FILE"
  fi
  scan_text "$NOTES_FILE" "the release notes"
}

publish_checks() {
  git remote get-url origin >/dev/null || die "need a remote 'origin'"
  GITHUB_REPO=$(github_repo)
  [[ "$BRANCH" == "$SOURCE_BRANCH" ]] || die "publish from $SOURCE_BRANCH, not $BRANCH"
  git fetch -q origin
  if ((PUBLISH_ONLY)); then
    git merge-base --is-ancestor "origin/$SOURCE_BRANCH" HEAD || die "origin/$SOURCE_BRANCH is not an ancestor of HEAD (pull first)"
    git rev-parse -q --verify "refs/tags/$TAG" >/dev/null || die "no tag $TAG: run scripts/release.sh $VERSION first"
    [[ "$(git rev-parse "$TAG^{commit}")" == "$(git rev-parse HEAD)" ]] || die "HEAD is not $TAG: check out the release commit"
    local origin_tag
    origin_tag=$(remote_ref origin "refs/tags/$TAG")
    [[ -z "$origin_tag" || "$origin_tag" == "$(git rev-parse "refs/tags/$TAG")" ]] || die "origin has a different $TAG"
  else
    [[ "$(git rev-parse HEAD)" == "$(git rev-parse "origin/$SOURCE_BRANCH")" ]] || die "$BRANCH differs from origin/$SOURCE_BRANCH (push or pull first)"
    [[ -z "$(remote_ref origin "refs/tags/$TAG")" ]] || die "origin already has $TAG"
    git rev-parse -q --verify "refs/tags/$PUBLIC_TAG" >/dev/null && die "tag $PUBLIC_TAG already exists"
  fi
  [[ -z "$(remote_ref github "refs/tags/$TAG")" ]] || die "github already has $TAG"
  git rev-parse -q --verify "refs/heads/$PUBLIC_BRANCH" >/dev/null \
    || die "missing local branch '$PUBLIC_BRANCH': git fetch github && git branch $PUBLIC_BRANCH github/$GITHUB_BRANCH"
  check_github_base
  if ((!DRY)); then
    command -v gh >/dev/null || die "gh (GitHub CLI) is not installed"
    gh auth status >/dev/null 2>&1 || die "gh is not logged in: gh auth login"
    if gh release view "$TAG" --repo "$GITHUB_REPO" >/dev/null 2>&1; then
      die "GitHub already has a release $TAG"
    fi
  fi
  release_files
  write_notes
  echo "   github: $GITHUB_REPO, branch $GITHUB_BRANCH"
}

github_base() {
  if git rev-parse -q --verify "refs/tags/$PUBLIC_TAG" >/dev/null; then
    git rev-parse "$PUBLIC_TAG^{commit}~1"
  else
    git rev-parse "refs/heads/$PUBLIC_BRANCH"
  fi
}

check_github_base() {
  local remote expected
  remote=$(remote_ref github "refs/heads/$GITHUB_BRANCH")
  expected=$(github_base)
  [[ "$remote" == "$expected" ]] \
    || die "github $GITHUB_BRANCH is at ${remote:-nothing}, local $PUBLIC_BRANCH expects $expected; fetch github and find out why (never force)"
}

mirror_public() {
  if git rev-parse -q --verify "refs/tags/$PUBLIC_TAG" >/dev/null; then
    [[ "$(git rev-parse "$PUBLIC_TAG^{tree}")" == "$(git rev-parse "$TAG^{tree}")" ]] || die "$PUBLIC_TAG exists with a different tree"
    [[ "$(git rev-parse "$PUBLIC_BRANCH")" == "$(git rev-parse "$PUBLIC_TAG^{commit}")" ]] || die "$PUBLIC_BRANCH is not at $PUBLIC_TAG"
    echo "   reusing $PUBLIC_TAG"
  else
    local parent commit
    parent=$(git rev-parse "refs/heads/$PUBLIC_BRANCH")
    [[ "$(git rev-parse "$parent^{tree}")" != "$(git rev-parse "$TAG^{tree}")" ]] || die "$PUBLIC_BRANCH already has this tree; nothing to release"
    commit=$(public_git commit-tree "$TAG^{tree}" -p "$parent" -m "TuxThing $TAG")
    git update-ref -m "release: $TAG" "refs/heads/$PUBLIC_BRANCH" "$commit" "$parent"
    public_git tag -a "$PUBLIC_TAG" -m "TuxThing $TAG" "$commit"
  fi
  scan "$PUBLIC_TAG"
}

publish() {
  local paths=() f
  for f in "${FILES[@]}"; do
    ((DRY)) || [[ -f "$OUT/$f" ]] || die "missing $OUT/$f"
    paths+=("$OUT/$f")
  done
  local github_push=(git push github "refs/heads/$PUBLIC_BRANCH:refs/heads/$GITHUB_BRANCH" "refs/tags/$PUBLIC_TAG:refs/tags/$TAG")
  local release=(gh release create "$TAG" --repo "$GITHUB_REPO" --title "TuxThing $TAG" --notes-file "$NOTES_FILE"
    "${GH_KIND[@]}" --verify-tag "${paths[@]}")

  say "Push to origin (private)"
  run git push origin "HEAD:refs/heads/$SOURCE_BRANCH" "refs/tags/$TAG"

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
  sed 's/^/     /' "$NOTES_FILE"

  if ((!DRY && !YES)); then
    local ans=""
    read -r -p "Publish $TAG to github $GITHUB_BRANCH as a $KIND? [y/N] " ans || true
    if [[ "$ans" != [yY] ]]; then
      echo "   not published. Run scripts/release.sh --publish from $TAG again when ready."
      exit 0
    fi
  fi

  say "Push to github (public)"
  ((DRY)) || check_github_base
  run "${github_push[@]}"
  say "GitHub $KIND"
  run "${release[@]}" || die "release not created; fix that, then run the gh command above"
  ((DRY)) && say "Dry run: nothing pushed, no gh call made"
  print_after_publish
}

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
  if ((DRY && FROM_CI)); then
    say "Dry run: would download, check and scan the artefacts of the $TAG pipeline into $OUT"
  elif ((DRY)); then
    say "Dry run: would rebuild and scan the artefacts of $TAG into $OUT"
  elif ((FROM_CI)); then
    fetch_ci_artefacts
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

if ((DRY)); then
  say "Dry run: would test, bump to $VERSION, commit, tag $TAG and build artefacts into $OUT"
  ((PUBLISH)) && publish
  exit 0
fi

run_tests

say "Bump version to $VERSION"
set_version
git add rust/Cargo.toml rust/Cargo.lock desktop/src-tauri/Cargo.toml desktop/src-tauri/Cargo.lock \
  desktop/package.json desktop/package-lock.json packaging/rust
git commit -q --allow-empty -m "Release $TAG"
git tag -a "$TAG" -m "TuxThing $TAG"
echo "   committed and tagged $TAG locally"

say "Personal-data scan of $TAG"
scan "$TAG"
build_artefacts "$TAG"
if ((PUBLISH)); then
  release_files
  publish
else
  print_publish_command
fi
