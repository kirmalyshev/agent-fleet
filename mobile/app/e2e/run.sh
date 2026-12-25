#!/usr/bin/env bash
# `run.sh <ios|android> <app file> <work dir>`: two scratch hubs, Appium and the driver, on a
# booted device.
set -euo pipefail
system=$1 app=$2 work=$3
here=$(cd "$(dirname "$0")" && pwd)
"$here/hubs.sh" up a "$work"
"$here/hubs.sh" up b "$work"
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
node "$here/drive.mjs" "$system" "$app" "$work" || status=$?
# Not Appium's log: it holds the pairing links the driver typed, codes and all.
cp "$work"/hub-*.log "$work/out/" || true
[ "$system" = ios ] || adb logcat -d -t 3000 >"$work/out/logcat.txt"
if [ "$system" = ios ]; then
  # What ended the app, when it ended: a simulator app's crash report is the host's.
  cp "$HOME"/Library/Logs/DiagnosticReports/agent-fleet*.ips "$work/out/" 2>/dev/null || true
  xcrun simctl spawn "$UDID" log show --last 30m --style compact --predicate 'process == "agent-fleet"' 2>/dev/null | tail -3000 >"$work/out/app-log.txt" || true
fi
[ "$system" != ios ] || cp "$(xcrun simctl get_app_container "$UDID" io.github.kirmalyshev.agentfleet.phone data)/tmp/panic.txt" "$work/out/" || true
exit $status
