#!/usr/bin/env bash
# `build.sh <ios|android> <work dir> <gateway address>`: the hub, the tunnel with its tests, and
# the app with this job's keys in it.
set -euo pipefail
system=$1 work=$2 address=$3
here=$(cd "$(dirname "$0")" && pwd)
(cd "$here/../.." && cargo build -q --locked)
(cd "$here/tunnel" && cargo test && cargo build)
"$here/tunnel/target/debug/gateway" keys "$work/keys"
(umask 077 && printf '%s\n%s\n%s\n' "$address" "$(cat "$work/keys/hub.pub")" "$(cat "$work/keys/phone.key")" \
  >"$here/app/src-tauri/pairing.txt")
npm install -g @tauri-apps/cli@2.13.1
cd "$here/app"
tauri icon icon.png
tauri "$system" init --ci
if [ "$system" = ios ]; then
  tauri ios build --target aarch64-sim --debug --ci
else
  main=$(find src-tauri/gen/android -name MainActivity.kt)
  cp MainActivity.kt "$main"
  WRY_RUSTWEBVIEW_CLASS_EXTENSION=$(cat RustWebView.extension.kt)
  export WRY_RUSTWEBVIEW_CLASS_EXTENSION
  tauri android build --target x86_64 --debug --apk --ci
  grep -rq onCreateInputConnection src-tauri/gen/android/app/src/main/java
fi
