#!/usr/bin/env bash
# Release TuxThing X.Y.Z to both remotes.
#
#   scripts/release.sh X.Y.Z [--yes] [--dry-run]     (or: make release RELEASE=X.Y.Z)
#
# 1. Checks: on main, clean tree, in sync with origin, X.Y.Z new and higher than the last tag.
# 2. Runs the tests.
# 3. Bumps the version (pyproject.toml, tuxthing/__init__.py, PKGBUILD), commits
#    "Release vX.Y.Z", tags vX.Y.Z and pushes main + tag to origin (private GitLab).
# 4. Mirrors main's tree onto the `public` branch as one commit with the public identity,
#    scans it against .release-denylist (local, untracked), tags it public/vX.Y.Z and
#    pushes it to `github` as main + vX.Y.Z after a confirmation prompt.
#
# One-time setup (local git config, not committed):
#   git config tuxthing.publicName  "Your Name"
#   git config tuxthing.publicEmail "you@example.com"
#   printf '%s\n' 'pattern1' 'pattern2' > .release-denylist   # extended regexes, case-insensitive
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

die() { echo "release: $*" >&2; exit 1; }
say() { printf '\n==> %s\n' "$*"; }

VERSION=""; YES=0; DRY=0
for a in "$@"; do
  case "$a" in
    --yes) YES=1 ;;
    --dry-run) DRY=1 ;;
    -*) die "unknown option $a" ;;
    *) VERSION="$a" ;;
  esac
done
[[ "$VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "usage: scripts/release.sh X.Y.Z [--yes] [--dry-run]"
TAG="v$VERSION"

PUB_NAME=$(git config --get tuxthing.publicName || true)
PUB_EMAIL=$(git config --get tuxthing.publicEmail || true)
[[ -n "$PUB_NAME" && -n "$PUB_EMAIL" ]] || die "set git config tuxthing.publicName / tuxthing.publicEmail first"
[[ -f .release-denylist ]] || die "missing .release-denylist (local list of personal patterns to keep out of the public repo)"
git remote get-url origin >/dev/null && git remote get-url github >/dev/null || die "need remotes 'origin' and 'github'"
git rev-parse --verify -q public >/dev/null || die "missing local branch 'public'"

say "Checks"
[[ "$(git symbolic-ref --short HEAD)" == main ]] || die "switch to main first"
[[ -z "$(git status --porcelain)" ]] || die "working tree not clean"
git fetch -q origin
[[ "$(git rev-parse main)" == "$(git rev-parse origin/main)" ]] || die "main differs from origin/main (push or pull first)"
git rev-parse -q --verify "refs/tags/$TAG" >/dev/null && die "tag $TAG already exists"
LAST=$(git describe --tags --abbrev=0 --match 'v[0-9]*' 2>/dev/null || echo v0.0.0)
[[ "$(printf '%s\n%s\n' "${LAST#v}" "$VERSION" | sort -V | tail -n1)" == "$VERSION" && "${LAST#v}" != "$VERSION" ]] \
  || die "$VERSION is not newer than $LAST"
echo "   $LAST -> $TAG"

scan() {  # scan <tree-ish>: fail if any denylisted pattern appears in its files
  local hits
  hits=$(git grep -nIiE -f <(grep -vE '^\s*(#|$)' .release-denylist) "$1" -- . || true)
  if [[ -n "$hits" ]]; then
    echo "$hits" | sed 's/^/   /' | head -20
    die "personal data found in $1 (see .release-denylist); fix it on main first"
  fi
  echo "   no denylisted patterns in $1"
}
say "Personal-data scan of main"
scan HEAD

if (( DRY )); then
  say "Dry run: would bump to $VERSION, tag $TAG, push origin, mirror to public, push github"
  git diff --stat public HEAD -- . | tail -n1 | sed 's/^/   changes since last public release:/'
  exit 0
fi

say "Tests"
make -s test

say "Bump version to $VERSION"
sed -i "s/^version = \".*\"/version = \"$VERSION\"/" pyproject.toml
sed -i "s/^__version__ = \".*\"/__version__ = \"$VERSION\"/" tuxthing/__init__.py
sed -i "s/^pkgver=.*/pkgver=$VERSION/; s/^pkgrel=.*/pkgrel=1/" packaging/arch/PKGBUILD
# The Fedora spec builds Source0 from this tag (COPR SCM builds read it from GitHub), so its
# Version must match before tagging. Adds a changelog entry unless one for X.Y.Z-1 exists.
SPEC=packaging/fedora/tuxthing.spec
if [[ -f "$SPEC" ]]; then
  sed -i "s/^Version:\( *\).*/Version:\1$VERSION/; s/^Release:\( *\).*/Release:\11%{?dist}/" "$SPEC"
  if ! grep -q -- "> - $VERSION-1\$" "$SPEC"; then
    entry="* $(LC_ALL=C date +'%a %b %d %Y') $PUB_NAME <$PUB_EMAIL> - $VERSION-1"
    sed -i "/^%changelog\$/a $entry\n- Release $VERSION\n" "$SPEC"
  fi
fi
git add pyproject.toml tuxthing/__init__.py packaging/arch/PKGBUILD ${SPEC:+"$SPEC"}
git commit -q -m "Release $TAG"
git tag -a "$TAG" -m "TuxThing $TAG"

say "Push to origin (private)"
git push -q origin main "$TAG"
echo "   origin: main + $TAG"

say "Mirror to the public branch"
restore() { git switch -q -f main 2>/dev/null || true; }
trap restore EXIT
git switch -q public
git read-tree -u --reset main          # index + worktree = main's tree (incl. deletions)
if git diff --cached --quiet; then die "public tree already matches main; nothing to release"; fi
GIT_AUTHOR_NAME="$PUB_NAME" GIT_AUTHOR_EMAIL="$PUB_EMAIL" \
GIT_COMMITTER_NAME="$PUB_NAME" GIT_COMMITTER_EMAIL="$PUB_EMAIL" \
  git commit -q -m "TuxThing $TAG"
GIT_COMMITTER_NAME="$PUB_NAME" GIT_COMMITTER_EMAIL="$PUB_EMAIL" \
  git tag -a "public/$TAG" -m "TuxThing $TAG"
scan public
git log --format='   %h %an <%ae> | %s' -1 public
git diff --stat HEAD~1 HEAD | tail -n1 | sed 's/^/  /'

if (( ! YES )); then
  read -r -p "Push public release $TAG to github (public)? [y/N] " ans
  [[ "$ans" == [yY] ]] || { echo "   not pushed. Later: git push github public:main refs/tags/public/$TAG:refs/tags/$TAG"; exit 0; }
fi
git push -q github public:main "refs/tags/public/$TAG:refs/tags/$TAG"
echo "   github: main + $TAG"
say "Released $TAG"
