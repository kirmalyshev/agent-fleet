#!/usr/bin/env bash
# Signs the release APK for one's own phones. The key never belongs in a repository or in CI.
#   sign_apk.sh new-key                       once
#   sign_apk.sh <unsigned.apk> <signed.apk>   each build (zipaligned, as CI's is)
# The key and its password are two files of mode 0600 in AGENT_FLEET_APK_KEY_DIR (default
# ~/.config/agent-fleet-phone). Needs `keytool`, and `apksigner` on PATH or named by APKSIGNER.
set -euo pipefail
umask 077
dir=${AGENT_FLEET_APK_KEY_DIR:-$HOME/.config/agent-fleet-phone}
key=$dir/release.p12
pass=$dir/release.pass
fail() {
  echo "sign_apk: $*" >&2
  exit 1
}

if [ "${1:-}" = new-key ]; then
  [ ! -e "$key" ] && [ ! -e "$pass" ] || fail "there is a key in $dir: it is not replaced"
  mkdir -p "$dir"
  if git -C "$dir" rev-parse --git-dir >/dev/null 2>&1; then
    fail "$dir is inside a git repository"
  fi
  openssl rand -hex 32 >"$pass"
  keytool -genkeypair -storetype PKCS12 -keystore "$key" -storepass:file "$pass" \
    -alias phone -keyalg RSA -keysize 4096 -validity 10000 -dname 'CN=agent-fleet phone'
  chmod 600 "$key" "$pass"
  echo "sign_apk: a new key in $dir. Back up both files: without them a phone has to reinstall."
  exit
fi

[ $# -eq 2 ] || fail 'usage: sign_apk.sh new-key | <unsigned.apk> <signed.apk>'
# Never a new key by itself: an APK of another key does not update the installed app.
[ -f "$key" ] && [ -f "$pass" ] || fail "no key in $dir (restore it, or \`new-key\` and reinstall)"
apksigner=${APKSIGNER:-apksigner}
"$apksigner" sign --ks "$key" --ks-key-alias phone --ks-pass "file:$pass" \
  --v4-signing-enabled false --out "$2" "$1"
"$apksigner" verify "$2"
echo "sign_apk: signed $2"
