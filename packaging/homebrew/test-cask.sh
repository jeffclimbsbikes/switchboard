#!/bin/bash
# packaging/homebrew/test-cask.sh <Switchboard.app>
# Installs, reinstalls, upgrades and removes the app with Homebrew. Only in CI: it opens the app and replaces the
# Switchboard of whoever runs it. The app given is gone afterwards.
set -euo pipefail
[ -n "${CI:-}" ] || { echo "test-cask.sh: only in CI" >&2; exit 64; }
here=$(cd "$(dirname "$0")" && pwd -P)
work=$(mktemp -d)
ditto -c -k --keepParent "$1" "$work/Switchboard.zip"
# Else macOS opens this copy, not the installed one.
rm -rf "$1"
sum=$(shasum -a 256 "$work/Switchboard.zip" | cut -d' ' -f1)
export HOMEBREW_NO_AUTO_UPDATE=1 HOMEBREW_NO_INSTALL_CLEANUP=1
brew tap-new --no-git local/test >/dev/null
casks=$(brew --repository local/test)/Casks
mkdir -p "$casks"

# The cask as it ships, but with this build, from a file.
cask() {
  "$here/render.sh" cask "$1" "$sum" | sed -E "s|^  url .*|  url \"file://$work/Switchboard.zip\"|" \
    > "$casks/switchboard.rb"
}
# Not notarized, so macOS would ask first.
start() {
  xattr -dr com.apple.quarantine /Applications/Switchboard.app
  open /Applications/Switchboard.app
}
app() { pgrep -f '^/Applications/Switchboard.app/Contents/MacOS/Switchboard$' || true; }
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

cask 9.0.0
brew install --cask local/test/switchboard
start
opened install
/opt/homebrew/bin/switchboard --version
brew reinstall --cask local/test/switchboard
start
opened reinstall
# After an upgrade Homebrew opens it again itself.
cask 9.0.1
brew upgrade --cask local/test/switchboard
opened upgrade
brew uninstall --cask local/test/switchboard
sleep 2
[ -z "$(app)" ] && [ ! -e /Applications/Switchboard.app ] || { echo "test-cask.sh: still there after uninstall" >&2; exit 1; }
echo "ok: gone after uninstall"
brew untap local/test >/dev/null
rm -rf "$work"
