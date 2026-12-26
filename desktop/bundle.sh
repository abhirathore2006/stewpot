#!/usr/bin/env bash
# Makes Stewpot.app from the two programs, on a Mac: desktop/bundle.sh <stewpot-desktop> <stewpot> <folder>
# It is not signed by a developer and not notarized, so it is only for the Mac it was built on.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
app="$3/Stewpot.app"
[ ! -e "$app" ] || { echo "$app is there already; move it away first" >&2; exit 1; }
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$1" "$app/Contents/MacOS/stewpot-desktop"
cp "$2" "$app/Contents/MacOS/stewpot"
cp "$here/Info.plist" "$app/Contents/Info.plist"
icons=$(mktemp -d)/icon.iconset
mkdir "$icons"
for s in 16 32 128 256; do
  sips -z $s $s "$here/icons/icon.png" --out "$icons/icon_${s}x$s.png" >/dev/null
  sips -z $((s * 2)) $((s * 2)) "$here/icons/icon.png" --out "$icons/icon_${s}x$s@2x.png" >/dev/null
done
iconutil -c icns "$icons" -o "$app/Contents/Resources/icon.icns"
rm -r "$(dirname "$icons")"
# Marks it as whole, for this Mac only. Notifications need it.
codesign --force --sign - "$app/Contents/MacOS/stewpot"
codesign --force --sign - "$app"
echo "$app"
