#!/bin/bash
# Proves macos.sh with a certificate made here, as far as that goes: everything but Apple's part.
# For a throwaway machine (CI): it adds a keychain to the user's search list while it runs.
# usage: dry-run.sh <unsigned .dmg>
set -euo pipefail
die() { echo "$*" >&2; exit 1; }
[ $# -eq 1 ] && [ -f "$1" ] || die "usage: dry-run.sh <unsigned .dmg>"
[ -n "${CI:-}" ] || die "Meant for CI: it changes the keychain search list. Set CI=1 to run it here anyway."
here=$(cd "$(dirname "$0")" && pwd)

work=$(mktemp -d)
keychain=$work/dry-run.keychain
before=$(security list-keychains -d user | sed -E 's/^ *"(.*)"$/\1/')
cleanup() {
  # shellcheck disable=SC2086 # one path a word; keychain paths have no spaces on a CI runner
  security list-keychains -d user -s $before || true
  security delete-keychain "$keychain" 2>/dev/null || true
  rm -r "$work"
}
trap cleanup EXIT

name="agent-fleet dry run"
printf '[req]\ndistinguished_name=dn\nx509_extensions=ext\nprompt=no\n[dn]\nCN=%s\n[ext]\nkeyUsage=critical,digitalSignature\nextendedKeyUsage=critical,codeSigning\n' "$name" >"$work/cert.cnf"
# The system's openssl: `security import` reads what it writes.
/usr/bin/openssl req -x509 -newkey rsa:2048 -nodes -days 1 -config "$work/cert.cnf" -keyout "$work/key.pem" -out "$work/cert.pem" 2>/dev/null
/usr/bin/openssl pkcs12 -export -inkey "$work/key.pem" -in "$work/cert.pem" -out "$work/id.p12" -passout pass:dry
security create-keychain -p dry "$keychain"
security unlock-keychain -p dry "$keychain"
security import "$work/id.p12" -k "$keychain" -P dry -T /usr/bin/codesign >/dev/null
security set-key-partition-list -S apple-tool:,apple: -s -k dry "$keychain" >/dev/null
# shellcheck disable=SC2086
security list-keychains -d user -s "$keychain" $before

mkdir -p "$work/in/unsigned"
cp "$1" "$work/in/unsigned/"
(cd "$work/in/unsigned" && shasum -a 256 -- *.dmg >SHA256SUMS)
SIGN_IDENTITY=$name "$here/macos.sh" --dry-run "$work/in"
