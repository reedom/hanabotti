#!/bin/sh
# Builds the app for filming ("stage") or the one for trying things out ("trial"), and puts it in ~/Applications.
# "hanabotti stage start" and "hanabotti trial start" open them.
# Each is an app of its own, so the usual one keeps running, with its windows, notices and settings.
set -eu
cd "$(dirname "$0")/.."

folder="${2:-$HOME/Applications}"
case "${1:-}" in
stage)
  # The Mac shows the name of the file in the Dock and with each notice. A video has to show the usual one, so only the
  # folder tells the two apart.
  app="$folder/Hanabotti Stage/Hanabotti.app"
  name=HanabottiStage
  ;;
trial)
  app="$folder/Hanabotti お試し用.app"
  name=HanabottiTrial
  ;;
*)
  echo "usage: packaging/build-other-app.sh stage|trial [FOLDER]" >&2
  exit 1
  ;;
esac

swift build --package-path app --configuration release
binary="$(swift build --package-path app --configuration release --show-bin-path)/Hanabotti"

# A running app keeps the old code. pkill fails when the app is not running.
pkill -x "$name" || true
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
install -m 644 app/Info.plist "$app/Contents/Info.plist"
plutil -replace CFBundleIdentifier -string "com.reedom.hanabotti.$1" "$app/Contents/Info.plist"
plutil -replace CFBundleExecutable -string "$name" "$app/Contents/Info.plist"
plutil -insert HanabottiBeside -string "$1" "$app/Contents/Info.plist"
install -m 644 app/AppIcon.icns "$app/Contents/Resources/AppIcon.icns"
if [ "$1" = trial ]; then
  plutil -replace CFBundleName -string "Hanabotti お試し用" "$app/Contents/Info.plist"
  icons="$(mktemp -d)"
  iconutil -c iconset app/AppIcon.icns -o "$icons/icon.iconset"
  swift packaging/tint-icon.swift "$icons/icon.iconset" 165
  iconutil -c icns "$icons/icon.iconset" -o "$app/Contents/Resources/AppIcon.icns"
  rm -r "$icons"
fi
install -m 644 /System/Library/Sounds/Hero.aiff "$app/Contents/Resources/Urgent.aiff" ||
  echo "without the sound, notices that come first sound like the others" >&2
install -m 755 "$binary" "$app/Contents/MacOS/$name"
codesign --force --sign - "$app"
