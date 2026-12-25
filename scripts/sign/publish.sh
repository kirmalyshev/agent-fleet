#!/bin/bash
# Adds the installers to the GitHub release of their version tag (the release itself is made by
# CI when the tag is pushed, #1834). Run after macos.sh.
# usage: publish.sh <folder of fetch.sh> <tag>
set -euo pipefail
repo=kirmalyshev/agent-fleet
die() { echo "$*" >&2; exit 1; }
[ $# -eq 2 ] || die "usage: publish.sh <folder of fetch.sh> <tag>"
dir=$1 tag=$2
commit=$(cat "$dir/commit") || die "$dir was not made by fetch.sh."
set -- "$dir"/signed/*.dmg
[ -f "$1" ] || die "No signed .dmg in $dir/signed: run macos.sh (a dry run does not count)."
dmg=$1
(cd "$dir/signed" && shasum -a 256 -c SHA256SUMS) || die "The signed .dmg does not match its checksum."
xcrun stapler validate "$dmg" >/dev/null 2>&1 || die "The .dmg has no notarization ticket."

tagged=$(gh api "repos/$repo/commits/$tag" --jq .sha) || die "No tag $tag."
[ "$tagged" = "$commit" ] || die "$tag is $tagged; the installers are of $commit."
assets=$(gh release view "$tag" --repo "$repo" --json assets --jq '.assets[].name') ||
  die "$tag has no release yet: CI makes it, a while after the tag is pushed."

work=$(mktemp -d)
trap 'rm -r "$work"' EXIT
cp "$dmg" "$work/"
for file in "$dir"/unsigned/*.deb "$dir"/unsigned/*.AppImage "$dir"/unsigned/*-setup.exe; do
  [ -f "$file" ] || die "An installer is missing in $dir/unsigned."
  cp "$file" "$work/"
done
(cd "$work" && shasum -a 256 -- * >SHA256SUMS-desktop)
for file in "$work"/*; do
  if grep -qxF -- "${file##*/}" <<<"$assets"; then
    die "The release has ${file##*/} already; nothing was added. To replace it: gh release delete-asset $tag ${file##*/} --repo $repo"
  fi
done
gh release upload "$tag" "$work"/* --repo "$repo"
command cat "$work/SHA256SUMS-desktop"
echo "Added to the release of $tag. $dir can be deleted."
