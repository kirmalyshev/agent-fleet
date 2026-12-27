#!/usr/bin/env bash
# The app's icon (icons/icon.png) in the generated project: `tauri ios init` and
# `tauri android init` leave Tauri's own. Run after init, in mobile/app: icons.sh ios|android.
set -euo pipefail
app=$(cd "$(dirname "$0")/.." && pwd)
case ${1:-} in
  ios) dest=$app/gen/apple/Assets.xcassets/AppIcon.appiconset ;;
  android) dest=$app/gen/android/app/src/main/res ;;
  *) echo "usage: icons.sh ios|android" >&2; exit 2 ;;
esac
[ -d "$dest" ] || { echo "no $dest: run 'tauri $1 init' first" >&2; exit 1; }
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
# Into a folder of its own: without -o it also rewrites icons/icon.png.
tauri icon "$app/icons/icon.png" --ios-color '#ffffff' -o "$work" >/dev/null
if [ "$1" = android ]; then
  cp -R "$work/android/." "$dest/"
  exit
fi
# The App Store takes no alpha channel: through JPEG, which has none.
for icon in "$work"/ios/*.png; do
  sips -s format jpeg -s formatOptions best "$icon" --out "$work/icon.jpg" >/dev/null
  sips -s format png "$work/icon.jpg" --out "$dest/$(basename "$icon")" >/dev/null
done
