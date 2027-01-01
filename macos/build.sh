#!/bin/bash
# Makes dist/Switchboard.app (next to this script).
#
#   build.sh [--engine <file>] [--licences <dir>] [--version <x.y.z>] [--debug] [--no-sign]
#
# --engine    the switchboard program to bundle. Default: built from this repository with cargo.
# --licences  third-party licences to include.
# --no-sign   leave the app unsigned, for a caller that signs it itself. Otherwise it is signed ad hoc.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
repo=$(dirname "$here")
engine=""
licences=""
version=""
configuration=release
sign=yes

while [ $# -gt 0 ]; do
    case $1 in
        --engine) engine=$2; shift 2 ;;
        --licences) licences=$2; shift 2 ;;
        --version) version=$2; shift 2 ;;
        --debug) configuration=debug; shift ;;
        --no-sign) sign=no; shift ;;
        *) echo "unknown argument: $1" >&2; exit 2 ;;
    esac
done

if [ -z "$version" ]; then
    version=$("$repo/packaging/version.sh")
fi

if [ -z "$engine" ]; then
    command -v cargo >/dev/null || { echo "cargo is not installed; install rustup, or pass --engine" >&2; exit 1; }
    (cd "$repo" && MACOSX_DEPLOYMENT_TARGET=14.0 cargo build --release --locked -p switchboard)
    engine=${CARGO_TARGET_DIR:-$repo/target}/release/switchboard
fi

swift build --package-path "$here" -c "$configuration" --arch arm64
products=$(swift build --package-path "$here" -c "$configuration" --arch arm64 --show-bin-path)

app=$here/dist/Switchboard.app
contents=$app/Contents
rm -rf "$app"
mkdir -p "$contents/MacOS" "$contents/Helpers" "$contents/Resources" "$contents/Library/LaunchAgents"
cp "$products/Switchboard" "$contents/MacOS/"
cp "$here/Resources/Info.plist" "$contents/Info.plist"
cp "$here/Resources/io.github.jeffclimbsbikes.switchboard.engine.plist" "$contents/Library/LaunchAgents/"
plutil -replace CFBundleShortVersionString -string "$version" "$contents/Info.plist"
plutil -replace CFBundleVersion -string "$version" "$contents/Info.plist"
cp "$engine" "$contents/Helpers/switchboard"
chmod 755 "$contents/Helpers/switchboard"
if [ -n "$licences" ]; then cp -R "$licences" "$contents/Resources/licences"; fi
if [ -f "$here/Resources/AppIcon.icns" ]; then
    cp "$here/Resources/AppIcon.icns" "$contents/Resources/"
fi

if [ "$sign" = yes ]; then
    codesign --force --sign - -i io.github.jeffclimbsbikes.switchboard.engine "$contents/Helpers/switchboard"
    codesign --force --sign - "$app"
    codesign --verify --strict "$app"
fi
echo "$app ($version)"
