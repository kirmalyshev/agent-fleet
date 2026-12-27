#!/usr/bin/env bash
# What `tauri android init` does not write: run after it, in mobile/app.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
main=$here/../gen/android/app/src/main
activity=$(find "$main" -name MainActivity.kt)
[ -n "$activity" ]
cp "$here/MainActivity.kt" "$activity"
mkdir -p "$main/res/xml"
cp "$here/data_extraction_rules.xml" "$main/res/xml/"
manifest=$main/AndroidManifest.xml
grep -q '<application' "$manifest"
if ! grep -q 'android:allowBackup' "$manifest"; then
  sed -i 's|<application|<application android:allowBackup="false" android:dataExtractionRules="@xml/data_extraction_rules"|' "$manifest"
fi
grep -q 'android:allowBackup="false"' "$manifest"
grep -q 'android:dataExtractionRules=' "$manifest"
"$here/icons.sh" android
