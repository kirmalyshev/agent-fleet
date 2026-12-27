#!/usr/bin/env bash
# `testflight.sh [tauri ios build options]`: builds the iOS app on this Mac, signs it and uploads
# it to TestFlight for internal testers only. A second upload of one version needs
# `--build-number <n>`.
#
# Needs: Xcode, xcodegen, the tauri CLI, the rust target aarch64-apple-ios, one distribution
# identity in the keychain, the App ID and the app record, and an App Store Connect API key:
# ~/.appstoreconnect/agent-fleet-phone.env (KEY_ID, ISSUER_ID) with
# ~/.appstoreconnect/private_keys/AuthKey_<KEY_ID>.p8. Signing is manual, so Xcode makes no
# certificate. Logs stay under gen/: they name the team.
set -euo pipefail
cd "$(dirname "$0")/.."
bundle=io.github.kirmalyshev.agentfleet.phone
work=$PWD/gen/testflight
rm -rf "$work"
(umask 077 && mkdir -p "$work")
# `tauri ios init` and `build` rewrite the manifest's dependency lines: it is put back.
cp Cargo.toml "$work/Cargo.toml"
trap 'cp "$work/Cargo.toml" Cargo.toml' EXIT

python3 -I platform/profile.py "$bundle" "$work/signing.plist"
value() { plutil -extract "$1" raw "$work/signing.plist"; }
team=$(value team) identity=$(value identity) profile=$(value profile)
key=$(value key) issuer=$(value issuer) keypath=$(value keyPath)
masked() { sed -e "s/$key/<key>/g" -e "s/$issuer/<issuer>/g" -e "s/$team/<team>/g" -e 's/\(Distribution\|Development\): [^"]*/\1: <name>/g'; }
quietly() {
  local log=$work/$1.log
  shift
  if ! "$@" >"$log" 2>&1; then
    grep -E 'error|warning: .*[Ss]ign|FAILED' "$log" | masked | tail -30 >&2
    echo "testflight: failed, see $log" >&2
    exit 1
  fi
}

quietly init tauri ios init --ci
tauri icon icons/icon.png --ios-color '#ffffff' -o "$work/icons" >"$work/icons.log" 2>&1
# The store takes no alpha channel: through JPEG, which has none.
for icon in "$work"/icons/ios/*.png; do
  sips -s format jpeg -s formatOptions best "$icon" --out "$work/icon.jpg" >/dev/null
  sips -s format png "$work/icon.jpg" --out "gen/apple/Assets.xcassets/AppIcon.appiconset/$(basename "$icon")" >/dev/null
done

# Manual signing, on the app's target alone.
TEAM=$team IDENTITY=$identity PROFILE=$profile python3 - <<'PY'
import os
path = 'gen/apple/project.yml'
text = open(path).read()
head = '        ENABLE_BITCODE: false\n'
assert text.count(head) == 1, 'the generated project has another shape'
if 'CODE_SIGN_STYLE' in text:
    raise SystemExit
added = ''.join(f'        {k}: "{v}"\n' for k, v in [
    ('CODE_SIGN_STYLE', 'Manual'), ('DEVELOPMENT_TEAM', os.environ['TEAM']),
    ('CODE_SIGN_IDENTITY', os.environ['IDENTITY']), ('PROVISIONING_PROFILE_SPECIFIER', os.environ['PROFILE'])])
open(path, 'w').write(text.replace(head, head + added))
PY
(cd gen/apple && quietly xcodegen xcodegen generate)

options=$work/ExportOptions.plist
plutil -create xml1 "$options"
plutil -insert method -string app-store-connect "$options"
plutil -insert destination -string upload "$options"
plutil -insert testFlightInternalTestingOnly -bool true "$options"
plutil -insert signingStyle -string manual "$options"
plutil -insert teamID -string "$team" "$options"
plutil -insert signingCertificate -string "$identity" "$options"
plutil -insert provisioningProfiles -dictionary "$options"
/usr/libexec/PlistBuddy -c "Add :provisioningProfiles:$bundle string $profile" "$options"

# Tauri archives and exports to a file; the upload is an export of the same archive.
cp "$options" gen/apple/ExportOptions.plist
plutil -replace destination -string export gen/apple/ExportOptions.plist
quietly build env APPLE_DEVELOPMENT_TEAM="$team" tauri ios build --export-method app-store-connect --ci "$@"
archive=$(find gen/apple/build -maxdepth 1 -name '*.xcarchive' | head -1)
[ -n "$archive" ]

# What is uploaded: this app, with the export compliance answer of Info.ios.plist.
info=$(find "$archive/Products/Applications" -maxdepth 2 -name Info.plist | head -1)
[ "$(plutil -extract CFBundleIdentifier raw "$info")" = "$bundle" ]
[ "$(plutil -extract CFBundleDisplayName raw "$info")" = "$(platform/name.sh)" ]
if [ "$(plutil -extract ITSAppUsesNonExemptEncryption raw "$info" 2>/dev/null)" != false ]; then
  echo 'testflight: the app does not carry the export compliance answer of Info.ios.plist' >&2
  exit 1
fi
echo "testflight: version $(plutil -extract CFBundleShortVersionString raw "$info") ($(plutil -extract CFBundleVersion raw "$info"))"

quietly upload xcodebuild -exportArchive -archivePath "$archive" -exportOptionsPlist "$options" \
  -exportPath "$work/upload" -authenticationKeyPath "$keypath" \
  -authenticationKeyID "$key" -authenticationKeyIssuerID "$issuer"
rm -f "$work/signing.plist"
echo 'testflight: uploaded, for internal testers only'
