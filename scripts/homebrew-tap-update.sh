#!/bin/sh
# Commits one release's formula into a checkout of the tap (#1834), and pushes nothing:
#   scripts/homebrew-tap-update.sh <version> <SHA256SUMS> <tap checkout>
# Nothing is committed when the tap already has it, or has a newer version: a release job run
# again must not take the tap back.
set -eu
[ $# -eq 3 ] || { sed -n '2,5s/^# \{0,1\}//p' "$0" >&2; exit 2; }
version=$1
sums=$2
tap=$3
formula=$tap/Formula/agent-fleet.rb
have=
if [ -f "$formula" ]; then
  have=$(sed -n 's|.*/releases/download/v\{0,1\}\([0-9][^/]*\)/.*|\1|p' "$formula" | head -n 1)
fi
if [ -n "$have" ] && [ "$have" != "$version" ] &&
  [ "$(printf '%s\n' "$have" "$version" | sort -V | tail -n 1)" = "$have" ]; then
  echo "the tap has $have, newer than $version: left as it is"
  exit 0
fi
# Filled whole before the file is touched: a release without a sum leaves the tap as it was.
filled=$(sh "$(dirname "$0")/homebrew-formula.sh" "$version" "$sums")
mkdir -p "$tap/Formula"
printf '%s\n' "$filled" >"$formula"
git -C "$tap" add Formula/agent-fleet.rb
if git -C "$tap" diff --cached --quiet; then
  echo "the tap already has $version"
  exit 0
fi
git -C "$tap" commit -qm "agent-fleet $version"
