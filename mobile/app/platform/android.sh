#!/usr/bin/env bash
# What `tauri android init` does not write: run after it, in mobile/app.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
main=$here/../gen/android/app/src/main
activity=$(find "$main" -name MainActivity.kt)
[ -n "$activity" ]
cp "$here/MainActivity.kt" "$activity"
# A release build takes every *.pro of the app's folder.
cp "$here/proguard-mlkit.pro" "$here/proguard-strip.pro" "$main/../../"
mkdir -p "$main/res/xml"
cp "$here/data_extraction_rules.xml" "$here/network_security_config.xml" "$main/res/xml/"
manifest=$main/AndroidManifest.xml
grep -q '<application' "$manifest"
if ! grep -q 'android:allowBackup' "$manifest"; then
  sed -i 's|<application|<application android:allowBackup="false" android:dataExtractionRules="@xml/data_extraction_rules"|' "$manifest"
fi
grep -q 'android:allowBackup="false"' "$manifest"
grep -q 'android:dataExtractionRules=' "$manifest"
# Cleartext is the network security config's to say (127.0.0.1 alone), not an app-wide switch:
# the template's, which a debug build turns on, goes.
sed -i 's| *android:usesCleartextTraffic="[^"]*"||' "$manifest"
if ! grep -q 'android:networkSecurityConfig' "$manifest"; then
  sed -i 's|<application|<application android:networkSecurityConfig="@xml/network_security_config"|' "$manifest"
fi
grep -q 'android:networkSecurityConfig="@xml/network_security_config"' "$manifest"
if grep -q 'usesCleartextTraffic' "$manifest"; then exit 1; fi
# The shown name. `productName` stays `agent-fleet`: it names the app's files too.
strings=$main/res/values/strings.xml
name=$("$here/name.sh")
sed -i -E "s#(<string name=\"(app_name|main_activity_title)\">)[^<]*#\1$name#" "$strings"
grep -qF "<string name=\"app_name\">$name</string>" "$strings"
"$here/icons.sh" android
