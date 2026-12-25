#!/bin/sh
# Prints the Homebrew formula of one release (#1834):
#   scripts/homebrew-formula.sh <version> <SHA256SUMS> [<url of the folder with the programs>]
# The URL defaults to the version's GitHub release; a `file://` one tries the formula before any
# release exists. MAC_TARGET is for such a try on an Intel Mac, which no release is built for.
set -eu
[ $# -ge 2 ] || { sed -n '2,5s/^# \{0,1\}//p' "$0" >&2; exit 2; }
version=$1
sums=$2
base=${3:-https://github.com/kirmalyshev/agent-fleet/releases/download/v$version}
mac=${MAC_TARGET:-aarch64-apple-darwin}
case $mac in
  aarch64-*) mac_on=arm ;;
  *) mac_on=intel ;;
esac
sum_of() {
  s=$(awk -v f="agent-fleet-$1" '$2 == f || $2 == "*" f { print $1 }' "$sums")
  [ ${#s} -eq 64 ] || { echo "$sums has no SHA-256 of agent-fleet-$1" >&2; return 1; }
  printf %s "$s"
}
# Homebrew reads the version out of a release's URL, and `brew audit` refuses it said twice.
case $base in
  */v"$version") version_line='/^  version "@VERSION@"$/d' ;;
  *) version_line= ;;
esac
mac_sha=$(sum_of "$mac")
linux_sha=$(sum_of x86_64-unknown-linux-gnu)
sed -e "$version_line" \
  -e "s|@VERSION@|$version|g" \
  -e "s|@BASE@|$base|g" \
  -e "s|@MAC_TARGET@|$mac|g" \
  -e "s|@MAC_ON@|$mac_on|g" \
  -e "s|@MAC_SHA@|$mac_sha|g" \
  -e "s|@LINUX_SHA@|$linux_sha|g" \
  "$(dirname "$0")/../packaging/homebrew/agent-fleet.rb"
