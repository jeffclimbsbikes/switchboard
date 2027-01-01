#!/bin/bash
# macos/test-update.sh <Switchboard.app>
# The engine under launchd notices that the app around it was replaced. Only in CI: it adds a background item, which
# macOS tells the person about.
set -euo pipefail
[ -n "${CI:-}" ] || { echo "test-update.sh: only in CI" >&2; exit 64; }
work=$(cd "$(mktemp -d /tmp/sb.XXXXXX)" && pwd -P)
label=test.switchboard.update
service=gui/$(id -u)/$label
trap 'launchctl bootout "$service" 2>/dev/null || true; rm -rf "$work"' EXIT
helper=$work/Switchboard.app/Contents/Helpers/switchboard
ditto "$1" "$work/Switchboard.app"
mkdir "$work/folder"
cat > "$work/config.toml" <<TOML
state_dir = "$work/state"
[http]
enabled = false
[agents.fake]
driver = "fake"
[workspaces]
folder = "$work/folder"
TOML
chmod 600 "$work/config.toml"
# As the app's own plist does it: launchd gives the program a name, not its path.
cat > "$work/$label.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>Label</key><string>$label</string>
  <key>Program</key><string>$helper</string>
  <key>ProgramArguments</key><array>
    <string>switchboard</string><string>serve</string><string>--service</string>
    <string>--config</string><string>$work/config.toml</string>
    <string>--look-every</string><string>1000</string>
  </array>
  <key>KeepAlive</key><true/>
</dict></plist>
PLIST

# The process id of an engine that answers, other than $1.
engine() {
  for _ in $(seq 40); do
    pid=$(launchctl print "$service" | sed -n 's/^[[:space:]]*pid = //p')
    if [ -n "$pid" ] && [ "$pid" != "${1:-}" ] && "$helper" status --config "$work/config.toml" >/dev/null 2>&1; then
      echo "$pid"
      return
    fi
    sleep 1
  done
  echo "test-update.sh: no engine${1:+ other than $1}" >&2
  tail -20 ~/Library/Logs/Switchboard/engine.log >&2 || true
  exit 1
}

launchctl bootstrap "gui/$(id -u)" "$work/$label.plist"
first=$(engine)
sleep 4
[ "$(engine)" = "$first" ] || { echo "test-update.sh: restarted without an update" >&2; exit 1; }
echo "ok: runs under launchd"

# As Homebrew does it: the old app is moved away and deleted, and the new one comes a little later.
mv "$work/Switchboard.app" "$work/old.app"
rm -rf "$work/old.app"
sleep 3
ditto "$1" "$work/Switchboard.app"
second=$(engine "$first")
echo "ok: the new one runs after the app was replaced"
sleep 15
[ "$(engine)" = "$second" ] || { echo "test-update.sh: keeps restarting" >&2; exit 1; }
echo "ok: and stays"
