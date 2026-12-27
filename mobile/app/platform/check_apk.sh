#!/usr/bin/env bash
# `check_apk.sh <apk>`: reads from a built APK its id and shown name, that it speaks cleartext to 127.0.0.1 alone, stays
# out of backups and, with `--release`, is not debuggable. AAPT2 names the `aapt2` to use.
set -euo pipefail
release=false
if [ "${1:-}" = --release ]; then release=true && shift; fi
apk=$1
aapt2=${AAPT2:-$(ls "${ANDROID_HOME:?set AAPT2 or ANDROID_HOME}"/build-tools/*/aapt2 | sort -V | tail -1)}
fail() {
  echo "check_apk: $*" >&2
  exit 1
}

badging=$("$aapt2" dump badging "$apk")
# Another id is another app: a phone would keep both.
grep -q "^package: name='io.github.kirmalyshev.agentfleet.phone'" <<<"$badging" || fail 'the app id changed'
name=$("$(dirname "$0")/name.sh")
grep -qxF "application-label:'$name'" <<<"$badging" || fail "the app is not called $name"
! grep -q "label='agent-fleet'" <<<"$badging" || fail 'the launcher still says agent-fleet'

manifest=$("$aapt2" dump xmltree "$apk" --file AndroidManifest.xml)
has() { grep -qE "$1" <<<"$manifest"; }
has 'allowBackup\(0x[0-9a-f]+\)=false' || fail 'the app is in backups'
has 'dataExtractionRules\(' || fail 'no data extraction rules'
! has 'usesCleartextTraffic\(0x[0-9a-f]+\)=true' || fail 'cleartext is allowed app-wide'
if $release; then
  ! has 'debuggable\(0x[0-9a-f]+\)=true' || fail 'a release APK is debuggable'
fi

id=$(sed -nE 's/.*networkSecurityConfig\(0x[0-9a-f]+\)=@(0x[0-9a-f]+).*/\1/p' <<<"$manifest")
[ -n "$id" ] || fail 'no network security config'
# A release build may rename the file: the resource table says where it is. One file only: a
# second, for some Android versions, would not have been read here.
files=$("$aapt2" dump resources "$apk" | awk -v id="$id" '
  $1 == "resource" { mine = ($2 == id); next }
  $1 == "type" { mine = 0 }
  mine && /\(file\)/ { print $3 }')
[ -n "$files" ] && [ "$(wc -l <<<"$files")" -eq 1 ] || fail "not one network security config: $files"
got=$("$aapt2" dump xmltree "$apk" --file "$files" | sed -E 's/ \(line=[0-9]+\)$//')
want=$(
  cat <<'XML'
E: network-security-config
    E: base-config
      A: cleartextTrafficPermitted=false
    E: domain-config
      A: cleartextTrafficPermitted=true
        E: domain
          A: includeSubdomains=false
            T: '127.0.0.1'
XML
)
# Typed or as text, as the packager stored them.
got=$(sed -E 's/="(true|false)" \(Raw: "(true|false)"\)$/=\1/' <<<"$got")
[ "$got" = "$want" ] || fail "the network security config is not the expected one:
$got"
echo 'check_apk: cleartext to 127.0.0.1 only, out of backups'
