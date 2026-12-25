#!/usr/bin/env bash
# `build.sh <ios|android> <work dir> <gateway address>`: the hub, the tunnel with its tests, and
# the app with this job's keys in it.
set -euo pipefail
system=$1 work=$2 address=$3
here=$(cd "$(dirname "$0")" && pwd)
# The page with this branch's field in it, then the hub that embeds it.
(cd "$here/../../web" && npm ci --no-audit --no-fund && npm run build)
grep -q 'Pane input' "$here/../../src/board-next.html"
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
  # AF_KEYBOARD=no-suggestions adds the input type that stops Gboard composing and correcting.
  if [ "${AF_KEYBOARD:-stock}" = no-suggestions ]; then
    # Through cargo's config: the CLI does not hand the variable on to the cargo that gradle starts.
    mkdir -p src-tauri/.cargo
    { printf "[env]\nWRY_RUSTWEBVIEW_CLASS_EXTENSION = '''\n"; cat RustWebView.extension.kt; printf "'''\n"; } \
      >src-tauri/.cargo/config.toml
  fi
  tauri android build --target x86_64 --debug --apk --ci
  if [ "${AF_KEYBOARD:-stock}" = no-suggestions ]; then
    grep -rq onCreateInputConnection src-tauri/gen/android/app/src/main/java
  fi
fi
