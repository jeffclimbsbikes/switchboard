#!/bin/bash
# Makes dist/Switchboard.app (next to this script).
#
#   build.sh [--engine <dir>] [--node <file>] [--claude <file>] [--licences <dir>] [--version <x.y.z>] [--debug] [--no-sign]
#
# --engine    a built engine: dist/, package.json and node_modules/. Default: this repository.
# --node      the Node binary to bundle. Default: a stand-in that runs this machine's node (development only).
# --claude    the switchboard-claude binary to bundle. Default: built from this repository with cargo.
# --licences  third-party licences to include.
# --no-sign   leave the app unsigned, for a caller that signs it itself. Otherwise it is signed ad hoc.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
repo=$(dirname "$here")
engine=$repo
node=""
claude=""
licences=""
version=""
configuration=release
sign=yes

while [ $# -gt 0 ]; do
    case $1 in
        --engine) engine=$2; shift 2 ;;
        --node) node=$2; shift 2 ;;
        --claude) claude=$2; shift 2 ;;
        --licences) licences=$2; shift 2 ;;
        --version) version=$2; shift 2 ;;
        --debug) configuration=debug; shift ;;
        --no-sign) sign=no; shift ;;
        *) echo "unknown argument: $1" >&2; exit 2 ;;
    esac
done

for needed in dist/cli.js package.json node_modules; do
    if [ ! -e "$engine/$needed" ]; then
        echo "no $needed in $engine; run 'npm ci && npm run build' there, or pass --engine" >&2
        exit 1
    fi
done
if [ -z "$version" ]; then
    version=$(sed -n 's/^ *"version": *"\([^"]*\)".*/\1/p' "$repo/package.json" | head -1)
fi

if [ -z "$claude" ]; then
    command -v cargo >/dev/null || { echo "cargo is not installed; install rustup, or pass --claude" >&2; exit 1; }
    (cd "$repo" && MACOSX_DEPLOYMENT_TARGET=14.0 cargo build --release --locked -p claude-driver)
    claude=${CARGO_TARGET_DIR:-$repo/target}/release/switchboard-claude
fi

swift build --package-path "$here" -c "$configuration" --arch arm64
products=$(swift build --package-path "$here" -c "$configuration" --arch arm64 --show-bin-path)

app=$here/dist/Switchboard.app
contents=$app/Contents
rm -rf "$app"
mkdir -p "$contents/MacOS" "$contents/Helpers" "$contents/Resources/engine" "$contents/Library/LaunchAgents"
cp "$products/Switchboard" "$products/switchboard-engine" "$contents/MacOS/"
cp "$here/Resources/Info.plist" "$contents/Info.plist"
cp "$here/Resources/io.github.jeffclimbsbikes.switchboard.engine.plist" "$contents/Library/LaunchAgents/"
plutil -replace CFBundleShortVersionString -string "$version" "$contents/Info.plist"
plutil -replace CFBundleVersion -string "$version" "$contents/Info.plist"
cp -R "$engine/dist" "$engine/package.json" "$engine/node_modules" "$contents/Resources/engine/"

if [ -n "$licences" ]; then cp -R "$licences" "$contents/Resources/licences"; fi

if [ -n "$node" ]; then
    cp "$node" "$contents/Helpers/node"
else
    local_node=$(command -v node) || { echo "node is not installed; pass --node" >&2; exit 1; }
    printf '#!/bin/sh\nexec "%s" "$@"\n' "$local_node" > "$contents/Helpers/node"
    # The engine looks beside the node that runs it, which is now this machine's, then in its own target/release.
    mkdir -p "$contents/Resources/engine/target/release"
    ln -s ../../../../Helpers/switchboard-claude "$contents/Resources/engine/target/release/"
fi
cp "$claude" "$contents/Helpers/switchboard-claude"
chmod 755 "$contents/Helpers/node" "$contents/Helpers/switchboard-claude"
if [ -f "$here/Resources/AppIcon.icns" ]; then
    cp "$here/Resources/AppIcon.icns" "$contents/Resources/"
fi

if [ "$sign" = yes ]; then
    codesign --force --sign - "$contents/Helpers/node"
    codesign --force --sign - "$contents/Helpers/switchboard-claude"
    codesign --force --sign - "$contents/MacOS/switchboard-engine"
    codesign --force --sign - "$app"
    codesign --verify --strict "$app"
fi
echo "$app ($version)"
