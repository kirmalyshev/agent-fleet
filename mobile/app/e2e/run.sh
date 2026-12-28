#!/usr/bin/env bash
# `run.sh <ios|android|android-release> <app file> <work dir>`: two scratch hubs, Appium and the driver, on a
# booted device.
set -euo pipefail
system=$1 app=$2 work=$3
here=$(cd "$(dirname "$0")" && pwd)
if [ "$system" = ios ]; then
  # The shown name, and the id an installed app is updated by.
  [ "$(plutil -extract CFBundleDisplayName raw "$app/Info.plist")" = "$("$here/../platform/name.sh")" ]
  [ "$(plutil -extract CFBundleIdentifier raw "$app/Info.plist")" = io.github.kirmalyshev.agentfleet.phone ]
fi
# An emulator can say it has booted before it has a network: then nothing pairs.
if [ "$system" != ios ]; then
  end=$((SECONDS + 120))
  until timeout 10 adb shell ping -c 1 -W 2 "${PHONE_HOST:-10.0.2.2}" </dev/null >/dev/null 2>&1; do
    [ "$SECONDS" -lt "$end" ] || { echo "the emulator had no network" >&2; exit 1; }
    sleep 2
  done
fi
"$here/hubs.sh" up a "$work"
# The release run pairs one hub alone.
[ "$system" = android-release ] || "$here/hubs.sh" up b "$work"
(cd "$here" && npm install --no-fund --no-audit)
npm install -g appium@4.1.0
if [ "$system" = ios ]; then
  appium driver install xcuitest@13.13.1
else
  appium driver install uiautomator2@10.12.0
fi
nohup appium --port 4723 --allow-insecure '*:chromedriver_autodownload' >"$work/appium.log" 2>&1 &
for _ in $(seq 60); do curl -sf http://127.0.0.1:4723/status >/dev/null && break; sleep 1; done
status=0
drive=drive.mjs
[ "$system" != android-release ] || drive=release.mjs
node "$here/$drive" "$system" "$app" "$work" || status=$?
# Not Appium's log: it holds the pairing links the driver typed, codes and all.
cp "$work"/hub-*.log "$work/out/" || true
[ "$system" = ios ] || adb logcat -d -t 3000 >"$work/out/logcat.txt"
# The app's own lines, from the first launch.
[ "$system" = ios ] || adb logcat -d -s RustStdoutStderr >"$work/out/app-log.txt"
# A crash early in a run is gone from the lines above by its end.
[ "$system" = ios ] || adb logcat -d -b crash >"$work/out/crash.txt"
if [ "$system" = ios ]; then
  # What ended the app, when it ended: a simulator app's crash report is the host's.
  cp "$HOME"/Library/Logs/DiagnosticReports/agent-fleet*.ips "$work/out/" 2>/dev/null || true
  xcrun simctl spawn "$UDID" log show --last 30m --style compact --predicate 'process == "agent-fleet"' 2>/dev/null >"$work/out/app-log.txt" || true
fi
exit $status
