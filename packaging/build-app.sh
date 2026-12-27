#!/bin/sh
# Builds Hanabotti.app, installs it in ~/Applications, and starts it.
set -eu
cd "$(dirname "$0")/.."

app="$HOME/Applications/Hanabotti.app"

swift build --package-path app --configuration release
binary="$(swift build --package-path app --configuration release --show-bin-path)/Hanabotti"

# A running app keeps the old code. pkill fails when the app is not running.
pkill -x Hanabotti || true
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
install -m 644 app/Info.plist "$app/Contents/Info.plist"
install -m 644 app/AppIcon.icns "$app/Contents/Resources/AppIcon.icns"
# The one of the notices that come first. It has to sound different from the standard one.
install -m 644 /System/Library/Sounds/Hero.aiff "$app/Contents/Resources/Urgent.aiff" ||
  echo "without the sound, notices that come first sound like the others" >&2
install -m 755 "$binary" "$app/Contents/MacOS/Hanabotti"
codesign --force --sign - "$app"
open "$app"
