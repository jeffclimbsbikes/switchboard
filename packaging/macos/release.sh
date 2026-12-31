#!/bin/bash
# packaging/macos/release.sh <Switchboard.app> <out.dmg>
# Signs the app in place and makes the disk image. The signing keychain must be unlocked and searched.
#   SIGN_IDENTITY                                  a Developer ID Application identity, name or SHA-1
#   NOTARY_KEY, NOTARY_KEY_ID, NOTARY_ISSUER_ID    App Store Connect API key (a .p8 file); without it nothing is
#                                                  notarized, and other Macs refuse to open the result
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd -P)
[ $# -eq 2 ] || { echo "usage: release.sh <Switchboard.app> <out.dmg>" >&2; exit 64; }
app=$1
dmg=$2
: "${SIGN_IDENTITY:?set SIGN_IDENTITY}"
id=io.github.jeffclimbsbikes.switchboard

tmp=$(mktemp -d "${TMPDIR:-/tmp}/switchboard-release.XXXXXX")
trap 'rm -rf "$tmp"' EXIT

sign() { codesign --force --timestamp --options runtime --sign "$SIGN_IDENTITY" "$@"; }

notarize() {
  xcrun notarytool submit "$1" --key "$NOTARY_KEY" --key-id "$NOTARY_KEY_ID" --issuer "$NOTARY_ISSUER_ID" \
    --wait --timeout 30m --output-format json > "$tmp/result.json" || true
  if [ "$(plutil -extract status raw "$tmp/result.json" 2>/dev/null)" != Accepted ]; then
    cat "$tmp/result.json" >&2
    submission=$(plutil -extract id raw "$tmp/result.json" 2>/dev/null) &&
      xcrun notarytool log "$submission" --key "$NOTARY_KEY" --key-id "$NOTARY_KEY_ID" --issuer "$NOTARY_ISSUER_ID" >&2
    exit 1
  fi
}

sign --entitlements "$here/node.entitlements" -i "$id.node" "$app/Contents/Helpers/node"
sign -i "$id.claude" "$app/Contents/Helpers/switchboard-claude"
sign -i "$id.engine" "$app/Contents/MacOS/switchboard-engine"
sign "$app"
codesign --verify --deep --strict "$app"

if [ -n "${NOTARY_KEY:-}" ]; then
  ditto -c -k --keepParent "$app" "$tmp/app.zip"
  notarize "$tmp/app.zip"
  xcrun stapler staple -q "$app"
fi

mkdir "$tmp/image"
ditto "$app" "$tmp/image/Switchboard.app"
ln -s /Applications "$tmp/image/Applications"
rm -f "$dmg"
hdiutil create -quiet -volname Switchboard -srcfolder "$tmp/image" -fs HFS+ -format ULFO "$dmg"
codesign --force --timestamp --sign "$SIGN_IDENTITY" "$dmg"

if [ -n "${NOTARY_KEY:-}" ]; then
  notarize "$dmg"
  xcrun stapler staple -q "$dmg"
  spctl --assess --type execute "$app"
  spctl --assess --type open --context context:primary-signature "$dmg"
else
  echo "not notarized: NOTARY_KEY is not set" >&2
fi
echo "$dmg"
