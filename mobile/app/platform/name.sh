#!/usr/bin/env bash
# Prints the name a person reads: `CFBundleDisplayName` of Info.ios.plist.
set -euo pipefail
name=$(sed -n '/<key>CFBundleDisplayName</{n;s:.*<string>\(.*\)</string>.*:\1:p;}' "$(dirname "$0")/../Info.ios.plist")
[ -n "$name" ]
echo "$name"
