#!/bin/sh
# Builds hanabotti and runs it as a launch agent. Running it again updates both.
set -eu
cd "$(dirname "$0")/.."

label=com.reedom.hanabotti
plist="$HOME/Library/LaunchAgents/$label.plist"
domain="gui/$(id -u)"

pnpm --dir web install --frozen-lockfile
pnpm --dir web build
cargo build --release --locked
mkdir -p "$HOME/.local/bin" "$HOME/Library/LaunchAgents" "$HOME/Library/Logs/hanabotti"
install -m 755 target/release/hanabotti "$HOME/.local/bin/hanabotti"
sed "s|__HOME__|$HOME|g" "packaging/$label.plist" > "$plist"

if launchctl print "$domain/$label" > /dev/null 2>&1; then
  launchctl bootout "$domain/$label"
  # bootout returns before the service is gone, and bootstrap fails until then.
  while launchctl print "$domain/$label" > /dev/null 2>&1; do sleep 0.2; done
fi
launchctl bootstrap "$domain" "$plist"
echo "hanabotti is running at http://127.0.0.1:47822"
