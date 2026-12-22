#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

fail() { echo "github-release: $*" >&2; exit 1; }

if ((EUID == 0)); then
  apt-get update -qq
  apt-get install -y -qq --no-install-recommends binutils ca-certificates curl gh git openssl osslsigncode xz-utils zstd >/dev/null
fi

: "${CI_COMMIT_TAG:?only for a release tag}" "${GITHUB_RELEASE_TOKEN:?a GitHub token that may write the public repository (RELEASING.md, CI secrets)}"
[[ -n "${RELEASE_DENYLIST:-}" ]] || fail "RELEASE_DENYLIST is not set, and nothing goes public unscanned"
tag=$CI_COMMIT_TAG
github_url=${TUXTHING_GITHUB_URL:-https://github.com/HenryVX7/TuxThing.git}
export GH_TOKEN=$GITHUB_RELEASE_TOKEN
unset GITHUB_RELEASE_TOKEN

git config --global --add safe.directory "$PWD"
git config credential.https://github.com.helper '!gh auth git-credential'
git fetch -q --force origin '+refs/heads/main:refs/remotes/origin/main' '+refs/tags/v*:refs/tags/v*'
git checkout -q -B main "$tag^{commit}"
git remote remove github 2>/dev/null || true
git remote add github "$github_url"
git fetch -q --no-tags github '+refs/heads/main:refs/remotes/github/main'

# ---- the last release on github ----

declare -A releases
while read -r name; do
  releases[$(git rev-parse "$name^{tree}")]=$name
done < <(git tag -l 'v[0-9]*')
last=""
for commit in $(git rev-list --first-parent github/main); do
  known=${releases[$(git rev-parse "$commit^{tree}")]:-}
  if [[ -n "$known" && "$(git log -1 --format=%s "$commit")" == "TuxThing $known" ]]; then
    last=$commit
    break
  fi
done
[[ -n "$last" ]] || fail "github main has no commit that is one of our releases"
echo "github main: last release $known"

if [[ "$known" != "$tag" && "$last" != "$(git rev-parse github/main)" ]]; then
  echo "commits made on github since then:"
  git log --format='   %h %s' "$last..github/main"
  edits=$(mktemp)
  index=$(mktemp -u)
  git diff --binary "$last" github/main >"$edits"
  taken=""
  [[ -s "$edits" ]] || taken=$tag
  for commit in $(git rev-list "$tag" "^$known"); do
    [[ -z "$taken" ]] || break
    GIT_INDEX_FILE=$index git read-tree "$commit^{tree}"
    ! GIT_INDEX_FILE=$index git apply --cached --check -R "$edits" 2>/dev/null || taken=$commit
  done
  if [[ -z "$taken" ]]; then
    cat "$edits"
    fail "$tag lacks the edits above, and publishing it would undo them on github; bring them into main and release again"
  fi
  echo "   main took them in $(git describe --always "$taken")"
fi

git config tuxthing.publicName "$(git log -1 --format=%an "$last")"
git config tuxthing.publicEmail "$(git log -1 --format=%ae "$last")"
git branch -q -f public github/main
if [[ -n "$(git ls-remote github "refs/tags/$tag")" ]]; then
  git fetch -q --no-tags github "+refs/tags/$tag:refs/tags/public/$tag"
  git branch -q -f public "public/$tag^{commit}"
fi

out=$PWD/ci-out/github
rm -rf "$out"
mkdir -p "$out"
cp dist/* windows/* packages/arch/*.pkg.tar.zst "$out/"
scripts/release.sh --publish --in-ci --out "$out"
