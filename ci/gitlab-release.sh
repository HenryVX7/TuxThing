#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

fail() { echo "gitlab-release: $*" >&2; exit 1; }

: "${TUXTHING_VERSION:?from release.env}" "${TUXTHING_RELEASE_KIND:?from release.env}"
: "${CI_API_V4_URL:?}" "${CI_PROJECT_ID:?}" "${CI_JOB_TOKEN:?}"
version=$TUXTHING_VERSION
tag=v$version
dry=${DRY_RUN:-0}
[[ -n "${CI_COMMIT_TAG:-}" || "$dry" == 1 ]] || fail "not a tag pipeline; set DRY_RUN=1 to only print what would be released"
[[ "${CI_COMMIT_TAG:-$tag}" == "$tag" ]] || fail "tag ${CI_COMMIT_TAG} is not $tag"

files=()
for f in dist/tuxthing-"$version".tar.gz dist/tuxthing-"$version"-vendor.tar.xz dist/tuxthing-"$version"-*-linux.tar.gz dist/SHA256SUMS \
         windows/*.exe packages/arch/*.pkg.tar.zst packages/fedora/*.rpm; do
  [[ -f "$f" ]] || fail "missing $f"
  files+=("$f")
done
sha256sum packages/arch/*.pkg.tar.zst packages/fedora/*.rpm windows/*.exe | sed -E 's|  .*/|  |' >packages/PACKAGES.SHA256SUMS
files+=(packages/PACKAGES.SHA256SUMS)

package_url="$CI_API_V4_URL/projects/$CI_PROJECT_ID/packages/generic/tuxthing/$version"
links='[]'
for f in "${files[@]}"; do
  name=${f##*/}
  case "$name" in
    *.pkg.tar.zst|*.rpm|*.exe) type=package ;;
    *) type=other ;;
  esac
  if [[ "$dry" == 1 ]]; then
    echo "would upload $f to $package_url/$name"
  else
    curl -fsS --retry 3 --header @<(printf 'JOB-TOKEN: %s\n' "$CI_JOB_TOKEN") --upload-file "$f" "$package_url/$name" >/dev/null
    echo "uploaded $name"
  fi
  path="/${name//[^A-Za-z0-9._-]/-}"
  [[ "$path" =~ ^/[^/][-._A-Za-z0-9/]+[0-9A-Za-z]$ && "$path" != *//* ]] || fail "no valid GitLab link path for $name"
  links=$(jq -c --arg name "$name" --arg url "$package_url/$name" --arg type "$type" --arg path "$path" \
    '. + [{name: $name, url: $url, direct_asset_path: $path, link_type: $type}]' <<<"$links")
done

title="TuxThing $tag"
intro="TuxThing $tag."
if [[ "$TUXTHING_RELEASE_KIND" == pre-release ]]; then
  title="$title (pre-release)"
  intro="Pre-release of TuxThing $tag. GitLab has no pre-release flag, so the name says it."
fi
if [[ "${TUXTHING_SCANNED:-false}" == true ]]; then
  scanned="The source and binary tarballs were scanned against RELEASE_DENYLIST."
else
  scanned="RELEASE_DENYLIST was not set: nothing was scanned for personal data here. \`scripts/release.sh --publish --from-ci\` scans again before anything goes public."
fi
notes=$(cat <<NOTES
$intro

Built and tested by pipeline ${CI_PIPELINE_URL:-(local)} from ${CI_COMMIT_SHA:-HEAD}. $scanned

- \`tuxthing-$version-*-linux.tar.gz\`: the service binary with its systemd user unit and udev rules
- \`tuxthing-$version.tar.gz\`: source, the tag's git archive
- \`tuxthing-$version-vendor.tar.xz\`: vendored crates for offline builds
- \`SHA256SUMS\`: checksums of the three files above, the set \`scripts/release.sh --publish --from-ci\` downloads
- \`*.pkg.tar.zst\`: Arch packages, built with makepkg and installed in archlinux:latest
- \`*.rpm\`: Fedora packages and source RPMs, built with rpmbuild and installed in fedora:latest
- \`TuxThing_*_x64-setup.exe\`: the Windows installer
- \`PACKAGES.SHA256SUMS\`: checksums of the packages and the installer

NOTES
)

payload=$(jq -n --arg tag "$tag" --arg name "$title" --arg description "$notes" --argjson links "$links" \
  '{tag_name: $tag, name: $name, description: $description, assets: {links: $links}}')
if [[ "$dry" == 1 ]]; then
  echo "would POST $CI_API_V4_URL/projects/$CI_PROJECT_ID/releases:"
  jq . <<<"$payload"
  exit 0
fi
status=$(curl -sS -o response.json -w '%{http_code}' --request POST --header @<(printf 'JOB-TOKEN: %s\n' "$CI_JOB_TOKEN") \
  --header 'Content-Type: application/json' --data "$payload" "$CI_API_V4_URL/projects/$CI_PROJECT_ID/releases")
case "$status" in
  201) jq -r '"released \(.name): \(._links.self)"' response.json ;;
  409) fail "a GitLab release for $tag already exists; delete it on the Releases page to run this job again" ;;
  *) cat response.json; fail "the releases API answered $status" ;;
esac
