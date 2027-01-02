#!/bin/bash
# packaging/homebrew/test-cask.sh <Switchboard.app or .dmg> [<published .dmg>]
# With a published one, that is installed first and the new one goes over it, as it does for everyone who has it.
# Installs, reinstalls, upgrades and removes the app with Homebrew, and looks each time whether the engine runs. Only
# in CI: it opens the app and replaces the Switchboard and the config of whoever runs it. The app given is gone
# afterwards.
set -euo pipefail
[ -n "${CI:-}" ] || { echo "test-cask.sh: only in CI" >&2; exit 64; }
here=$(cd "$(dirname "$0")" && pwd -P)
work=$(mktemp -d)
case "$1" in
  *.dmg) new=$work/new.dmg; cp "$1" "$new" ;;
  *)
    new=$work/new.zip
    ditto -c -k --keepParent "$1" "$new"
    # Else macOS opens this copy, not the installed one.
    rm -rf "$1"
    ;;
esac
first=$new
if [ -n "${2:-}" ]; then
  first=$work/published.dmg
  cp "$2" "$first"
fi
export HOMEBREW_NO_AUTO_UPDATE=1 HOMEBREW_NO_INSTALL_CLEANUP=1
brew tap-new --no-git local/test >/dev/null
casks=$(brew --repository local/test)/Casks
mkdir -p "$casks"

# The cask as it ships, but of this version and from this file, and without the question macOS asks about downloads.
cask() {
  "$here/render.sh" cask "$1" "$(shasum -a 256 "$2" | cut -d' ' -f1)" | sed -E "s|^  url .*|  url \"file://$2\"|
s|^  postflight do|&\\
    system_command \"/usr/bin/xattr\", args: [\"-dr\", \"com.apple.quarantine\", \"#{appdir}/Switchboard.app\"]|" \
    > "$casks/switchboard.rb"
  grep -q com.apple.quarantine "$casks/switchboard.rb"
}
# Homebrew opens it; nobody here does.
app() { pgrep -f '^/Applications/Switchboard.app/Contents/MacOS/Switchboard( |$)' || true; }
opened() {
  for _ in $(seq 30); do
    now=$(app)
    if [ -n "$now" ] && [ "$now" != "${before:-}" ]; then
      echo "ok: open after $1"
      before=$now
      return
    fi
    sleep 1
  done
  echo "test-cask.sh: not open after $1; running: $(pgrep -fl Switchboard.app || echo none)" >&2
  exit 1
}

# The engine is another process than before, run by launchd from the installed app, and it answers.
engine() {
  for _ in $(seq 90); do
    now=$(launchctl print "gui/$(id -u)/io.github.jeffclimbsbikes.switchboard.engine" 2>/dev/null |
      sed -n 's/^[[:space:]]*pid = //p' || true)
    if [ -n "$now" ] && [ "$now" != "${engine_before:-}" ] && /opt/homebrew/bin/switchboard status >/dev/null 2>&1; then
      echo "ok: the engine runs after $1"
      # Says whether macOS refused at first, which the app has to get over by asking again.
      log show --last 2m --style compact --predicate 'process == "smd" AND eventMessage CONTAINS "rejected by BTM"' \
        2>/dev/null | grep rejected || true
      engine_before=$now
      return
    fi
    sleep 1
  done
  echo "test-cask.sh: no engine after $1" >&2
  launchctl print "gui/$(id -u)/io.github.jeffclimbsbikes.switchboard.engine" >&2 || true
  tail -20 ~/Library/Logs/Switchboard/engine.log >&2 || true
  log show --last 3m --style compact --predicate 'process == "smd" OR process == "backgroundtaskmanagementd"' 2>/dev/null |
    grep -E 'rejected by BTM|result=|error:' | tail -30 >&2 || true
  exit 1
}

# As after setup: folders chosen, and the engine wanted in the background.
mkdir -p ~/.config/switchboard "$work/folder"
chmod 700 ~/.config/switchboard
cat > ~/.config/switchboard/config.toml <<TOML
[http]
enabled = false
[agents.fake]
driver = "fake"
[workspaces]
folder = "$work/folder"
TOML
chmod 600 ~/.config/switchboard/config.toml
defaults write io.github.jeffclimbsbikes.switchboard runInBackground -bool true

cask 9.0.0 "$first"
brew install --cask local/test/switchboard
opened install
engine install
/opt/homebrew/bin/switchboard --version
cask 9.0.0 "$new"
brew reinstall --cask local/test/switchboard
opened reinstall
engine reinstall
# As when the person quit the app: the engine goes on, and comes back all the same.
osascript -e 'quit app id "io.github.jeffclimbsbikes.switchboard"'
cask 9.0.1 "$new"
brew upgrade --cask local/test/switchboard
opened upgrade
engine upgrade
launchctl bootout "gui/$(id -u)/io.github.jeffclimbsbikes.switchboard.engine"
engine "launchd lost it while the app was open"
brew uninstall --cask local/test/switchboard
sleep 2
if launchctl print "gui/$(id -u)/io.github.jeffclimbsbikes.switchboard.engine" >/dev/null 2>&1 ||
  pgrep -fl '^switchboard serve --service'; then
  echo "test-cask.sh: the engine is still there after uninstall" >&2
  exit 1
fi
[ -z "$(app)" ] && [ ! -e /Applications/Switchboard.app ] || { echo "test-cask.sh: still there after uninstall" >&2; exit 1; }
echo "ok: gone after uninstall"
brew untap local/test >/dev/null
rm -rf "$work"
