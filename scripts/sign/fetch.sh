#!/bin/bash
# Takes the unsigned installers CI built of one tagged commit of main, and proves them: the checksums
# CI wrote, and its attestation of each file. Writes <folder>/unsigned and <folder>/commit.
# usage: fetch.sh <40-hex commit> <new folder>
set -euo pipefail
repo=kirmalyshev/agent-fleet
die() { echo "$*" >&2; exit 1; }
[ $# -eq 2 ] || die "usage: fetch.sh <40-hex commit> <new folder>"
commit=$1 out=$2
[[ $commit =~ ^[0-9a-f]{40}$ ]] || die "Give the full 40-hex commit, not \"$commit\"."
[ ! -e "$out" ] || die "$out exists already: give a new folder."
command -v gh >/dev/null || die "Install the GitHub CLI (brew install gh) and run: gh auth login"

status=$(gh api "repos/$repo/compare/main...$commit" --jq .status)
case $status in
  behind | identical) ;;
  *) die "$commit is not a commit of main ($status)." ;;
esac
run=$(gh run list --repo "$repo" --workflow desktop.yml --commit "$commit" --event workflow_dispatch \
  --status success --json databaseId,headBranch \
  --jq '[.[] | select(.headBranch | test("^v?[0-9]+[.][0-9]+[.][0-9]+$"))][0].databaseId // empty')
[ -n "$run" ] || die "No successful \"Desktop app\" run of a release tag for $commit: release it, or wait for its run."

work=$(mktemp -d)
trap 'rm -r "$work"' EXIT
gh run download "$run" --repo "$repo" --dir "$work" ||
  die "The files of run $run could not be taken. CI keeps them 7 days: gh run rerun $run --repo $repo builds them again."
sums=$(find "$work" -type f -name SHA256SUMS)
[ -n "$sums" ] || die "Run $run has no SHA256SUMS."
mkdir -p "$out/unsigned"
find "$work" -type f \( -name '*.dmg' -o -name '*.deb' -o -name '*.AppImage' -o -name '*-setup.exe' \) \
  -exec cp {} "$out/unsigned/" \;
cp "$sums" "$out/unsigned/SHA256SUMS"

(cd "$out/unsigned" && shasum -a 256 -c SHA256SUMS) || die "A file does not match its checksum. Nothing of $out is to be used."
for file in "$out"/unsigned/*; do
  [ "${file##*/}" = SHA256SUMS ] && continue
  gh attestation verify "$file" --repo "$repo" --source-digest "$commit" \
    --signer-workflow "$repo/.github/workflows/desktop.yml" --deny-self-hosted-runners >/dev/null ||
    die "${file##*/} has no attestation of this commit by CI. Nothing of $out is to be used."
  echo "attested: ${file##*/}"
done
echo "$commit" >"$out/commit"
echo "Verified installers of $commit are in $out/unsigned"
