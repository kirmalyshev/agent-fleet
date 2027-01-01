#!/bin/bash
# Signs the .dmg that fetch.sh took, has Apple notarize it, staples the ticket, checks it as
# Gatekeeper would, and writes its checksum. On a Mac only.
# usage: SIGN_IDENTITY=... NOTARY_PROFILE=... macos.sh <folder of fetch.sh>
#        SIGN_IDENTITY=... macos.sh --dry-run <folder>    (a self-made certificate: see dry-run.sh)
# Both values stay on this Mac; the script does not print them.
set -euo pipefail
die() { echo "$*" >&2; exit 1; }
dry=
if [ "${1:-}" = --dry-run ]; then dry=1 && shift; fi
[ $# -eq 1 ] || die "usage: macos.sh [--dry-run] <folder of fetch.sh>"
dir=$1

[ -n "${SIGN_IDENTITY:-}" ] || die "Set SIGN_IDENTITY to the name of the \"Developer ID Application\" certificate in the keychain (security find-identity -v -p codesigning)."
[ -n "$dry" ] || [ -n "${NOTARY_PROFILE:-}" ] || die "Set NOTARY_PROFILE to the name of a notarytool keychain profile (xcrun notarytool store-credentials <name>)."
[ "$(uname)" = Darwin ] || die "macOS signing needs a Mac."
if [ -z "$dry" ]; then
  # Into a variable first: `grep -q` at the end of a pipe can fail it under pipefail.
  certificates=$(security find-identity -v -p codesigning | grep -F "Developer ID Application" || true)
  grep -qF -- "$SIGN_IDENTITY" <<<"$certificates" ||
    die "The keychain has no valid \"Developer ID Application\" certificate of that name. Make one in Xcode: Settings, Accounts, Manage Certificates, +, Developer ID Application (the account holder can)."
  xcrun notarytool history --keychain-profile "$NOTARY_PROFILE" >/dev/null 2>&1 ||
    die "The notarytool profile does not sign in. Store it again: xcrun notarytool store-credentials <name>"
fi

set -- "$dir"/unsigned/*.dmg
[ $# -eq 1 ] && [ -f "$1" ] || die "$dir/unsigned has no single .dmg: run fetch.sh first."
dmg=$1
name=${dmg##*/}
(cd "$dir/unsigned" && grep -F "  $name" SHA256SUMS | shasum -a 256 -c -) || die "$name does not match its checksum."
# A dry run's file never stands where a signed one does.
out=$dir/signed
[ -z "$dry" ] || out=$dir/dry-run
[ ! -e "$out" ] || die "$out exists already: move it away."

work=$(mktemp -d)
mounted=
done_=
cleanup() {
  [ -z "$mounted" ] || hdiutil detach "$work/mnt" -quiet || true
  rm -r "$work"
  # What did not come through every check is not left to be taken for signed.
  [ -n "$done_" ] || rm -rf "${out:?}"
}
trap cleanup EXIT

# Whether an image or the disk was too small. No user's name: the log of CI is public.
rooms() {
  echo "The files for the image:"
  du -sk "$work/stage" || true
  echo "The disk:"
  df -k "$work" || true
  echo "Mounted under /Volumes:"
  mount | sed 's/ (.*//' | grep -F ' /Volumes/' || echo "nothing"
}
# Runs a tool, keeping the signer's name and team out of what it says.
quiet() {
  local said status=0
  said=$("$@" 2>&1) || status=$?
  if [ "$status" != 0 ]; then
    said=${said//"$SIGN_IDENTITY"/<identity>}
    printf '%s\n' "$said" | sed -E 's/Developer ID Application: [^"]*/<identity>/g; s/\([A-Z0-9]{10}\)/(<team>)/g' >&2
    [ "$1" != hdiutil ] || rooms >&2
    die "Failed: $1 ${2:-}"
  fi
}
stamp=--timestamp
[ -z "$dry" ] || stamp=--timestamp=none
sign() { quiet codesign --force --sign "$SIGN_IDENTITY" "$stamp" "$@"; }
# Sends a file to Apple and waits; anything but "Accepted" stops.
notarize() {
  [ -z "$dry" ] || return 0
  echo "notarizing ${1##*/}: Apple usually answers within minutes"
  xcrun notarytool submit "$1" --keychain-profile "$NOTARY_PROFILE" --wait --output-format json >"$work/notary.json" || true
  if ! grep -q '"status" *: *"Accepted"' "$work/notary.json"; then
    cat "$work/notary.json" >&2
    die "Apple did not accept ${1##*/}. Why: xcrun notarytool log <id> --keychain-profile <name>"
  fi
}
attach() {
  mkdir -p "$work/mnt"
  quiet hdiutil attach "$1" -nobrowse -readonly -mountpoint "$work/mnt"
  mounted=1
}
detach() {
  quiet hdiutil detach "$work/mnt"
  mounted=
}

mkdir "$work/stage"
attach "$dmg"
cp -R "$work"/mnt/*.app "$work/stage/"
detach
set -- "$work"/stage/*.app
app=$1
main=$(/usr/libexec/PlistBuddy -c 'Print :CFBundleExecutable' "$app/Contents/Info.plist")

# Inside out: every program in the bundle first (agent-fleet), then the bundle and its own.
for program in "$app"/Contents/MacOS/*; do
  [ "${program##*/}" = "$main" ] || sign --options runtime "$program"
done
sign --options runtime "$app"
quiet codesign --verify --deep --strict "$app"
# The app gets its own ticket: copied out of the .dmg, it opens with no network.
if [ -z "$dry" ]; then
  quiet ditto -c -k --keepParent "$app" "$work/app.zip"
  notarize "$work/app.zip"
  quiet xcrun stapler staple "$app"
fi

mkdir "$out"
ln -s /Applications "$work/stage/Applications"
# The size is given: the one hdiutil reckons for itself seems to have been too small for 0.1.17
# ("No space left on device", inside the new image). All bytes of the files, a quarter more and at
# least 50 MB. UDZO packs the free room to almost nothing.
bytes=$(find "$work/stage" -type f -exec cat {} + | wc -c)
files=$((bytes / 1048576 + 1))
free=$((files / 4))
[ "$free" -ge 50 ] || free=50
echo "the image: $files MB of files, $free MB free"
quiet hdiutil create -volname agent-fleet -srcfolder "$work/stage" -size "$((files + free))m" -format UDZO "$out/$name"
echo "the .dmg: $(($(wc -c <"$out/$name") / 1024)) KB, the unsigned one $(($(wc -c <"$dmg") / 1024)) KB"
sign "$out/$name"
notarize "$out/$name"
[ -n "$dry" ] || quiet xcrun stapler staple "$out/$name"

# As another Mac sees it: the signature, Gatekeeper's judgement and the stapled tickets.
quiet codesign --verify --strict "$out/$name"
attach "$out/$name"
set -- "$work"/mnt/*.app
quiet codesign --verify --deep --strict "$1"
if [ -z "$dry" ]; then
  quiet spctl --assess --type execute "$1"
  quiet spctl --assess --type open --context context:primary-signature "$out/$name"
  quiet xcrun stapler validate "$1"
  quiet xcrun stapler validate "$out/$name"
fi
detach

(cd "$out" && shasum -a 256 "$name" >SHA256SUMS)
done_=1
if [ -n "$dry" ]; then
  echo "DRY RUN passed: signed and verified. Not done: notarizing, stapling, Gatekeeper. $out/$name is not to be published."
else
  echo "Signed, notarized and accepted by Gatekeeper: $out/$name"
fi
