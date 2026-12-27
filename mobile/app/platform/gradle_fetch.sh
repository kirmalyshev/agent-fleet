#!/usr/bin/env bash
# For CI, after `tauri android init`, in mobile/app: a repository that answers a download with an
# error ("429 Too Many Requests") does not fail the build. `tauri android build` calls gradlew only
# after the Rust build, which is what names the plugins' Gradle modules, so the download goes there.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
android=$here/../gen/android
[ -f "$android/gradlew" ]
[ -e "$android/gradlew.real" ] || mv "$android/gradlew" "$android/gradlew.real"
cp "$here/fetch.gradle" "$android/"
install -m 755 "$here/gradlew_fetching.sh" "$android/gradlew"
