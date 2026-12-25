#!/usr/bin/env bash
# `run.sh <ios|android> <work dir>`: the scratch hub, Appium and the driver, on a booted device.
set -euo pipefail
system=$1 work=$2
here=$(cd "$(dirname "$0")" && pwd)
"$here/scratch.sh" up "$work"
(cd "$here/e2e" && npm install --no-fund --no-audit)
npm install -g appium@4.1.0
if [ "$system" = ios ]; then
  appium driver install xcuitest@13.13.1
  app=$(find "$here/app/src-tauri/gen/apple/build" -name '*.app' -type d | head -1)
else
  appium driver install uiautomator2@10.12.0
  # A second system language gives the keyboard a second layout.
  adb root && adb wait-for-device
  adb shell 'setprop persist.sys.locale en-US; settings put system system_locales en-US,ru-RU; stop; start'
  sleep 10
  until [ "$(adb shell getprop sys.boot_completed | tr -d '\r')" = 1 ] && adb shell pm path android >/dev/null 2>&1; do sleep 3; done
  sleep 30
  # A slow emulator's "isn't responding" dialog would cover the app.
  adb shell settings put global hide_error_dialogs 1
  app=$(find "$here/app/src-tauri/gen/android" -name '*.apk' | head -1)
  adb shell settings put secure show_ime_with_hard_keyboard 1
  echo "keyboards:" && adb shell ime list -a -s
  adb shell settings get secure default_input_method
fi
nohup appium --port 4723 >"$work/appium.log" 2>&1 &
for _ in $(seq 60); do curl -sf http://127.0.0.1:4723/status >/dev/null && break; sleep 1; done
status=0
node "$here/e2e/drive.mjs" "$system" "$app" "$work" "$work/out" "$here/scratch.sh" "$here/../../target/debug/agent-fleet" || status=$?
cp "$work"/{hub,gateway,appium}.log "$work"/*.typed "$work/out/" || true
[ "$system" = ios ] || adb logcat -d -t 3000 >"$work/out/logcat.txt"
exit $status
