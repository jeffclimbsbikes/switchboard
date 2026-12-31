#!/bin/bash
# packaging/engine.sh <darwin-arm64|linux-x64|linux-arm64> <outdir>
# Makes <outdir>/{node,engine/,licences/}. Needs `npm ci` done in the repo, and curl.
set -euo pipefail
export LC_ALL=C
umask 022

here=$(cd "$(dirname "$0")" && pwd -P)
repo=$(dirname "$here")
usage="usage: engine.sh <darwin-arm64|linux-x64|linux-arm64> <outdir>"
[ $# -eq 2 ] || { echo "$usage" >&2; exit 64; }
target=$1
. "$here/node.env"
case $target in
  darwin-arm64) want=$NODE_SHA256_darwin_arm64 ;;
  linux-x64) want=$NODE_SHA256_linux_x64 ;;
  linux-arm64) want=$NODE_SHA256_linux_arm64 ;;
  *) echo "$usage" >&2; exit 64 ;;
esac
mkdir -p "$2"
out=$(cd "$2" && pwd -P)
[ -z "$(ls -A "$out")" ] || { echo "engine.sh: $out is not empty" >&2; exit 1; }
: "${SOURCE_DATE_EPOCH:=$(git -C "$repo" log -1 --format=%ct 2>/dev/null || echo 0)}"

sha256() {
  if command -v sha256sum >/dev/null; then sha256sum "$1"; else shasum -a 256 "$1"; fi | cut -d' ' -f1
}

tmp=$(mktemp -d "${TMPDIR:-/tmp}/switchboard-engine.XXXXXX")
trap 'rm -rf "$tmp"' EXIT

name=node-v$NODE_VERSION-$target
cache=${PACKAGING_CACHE:-$here/.cache}
mkdir -p "$cache"
if [ ! -f "$cache/$name.tar.gz" ]; then
  curl -fsSL --retry 3 -o "$tmp/$name.tar.gz" "https://nodejs.org/dist/v$NODE_VERSION/$name.tar.gz"
  mv "$tmp/$name.tar.gz" "$cache/$name.tar.gz"
fi
got=$(sha256 "$cache/$name.tar.gz")
if [ "$got" != "$want" ]; then
  echo "engine.sh: $cache/$name.tar.gz has SHA-256 $got, expected $want" >&2
  exit 1
fi
tar -xzf "$cache/$name.tar.gz" -C "$tmp" "$name/bin/node" "$name/LICENSE"

# No optional packages: all of them are per-platform Claude Code binaries, and agents are never bundled.
# No peer-only packages: the SDK needs them for its type declarations, not to run.
# What is left is plain JavaScript, so any host can build for any target.
mkdir "$tmp/prod"
cp "$repo/package.json" "$repo/package-lock.json" "$tmp/prod/"
(cd "$tmp/prod" && npm ci --omit=dev --omit=optional --omit=peer --ignore-scripts --no-audit --no-fund >&2)
modules=$tmp/prod/node_modules
native=$(find "$modules" -type f \( -name '*.node' -o -name '*.so' -o -name '*.dylib' -o -name '*.dll' -o -name '*.exe' \))
[ -z "$native" ] || { printf 'engine.sh: native code would need a build per target:\n%s\n' "$native" >&2; exit 1; }
rm -rf "$modules/.bin" "$modules/.package-lock.json"
# Source maps and TypeScript sources and declarations; Node does not run TypeScript from node_modules.
find "$modules" -type f \( -name '*.map' -o -name '*.ts' -o -name '*.mts' -o -name '*.cts' \) -delete
find "$modules" -depth -type d -empty -delete

mkdir "$out/engine"
(cd "$repo" && node_modules/.bin/tsc -p tsconfig.build.json --outDir "$out/engine/dist" --declaration false --sourceMap false --declarationMap false)
cp "$repo/package.json" "$out/engine/"
mv "$modules" "$out/engine/node_modules"
cp "$tmp/$name/bin/node" "$out/node"

mkdir -p "$out/licences/node"
cp "$tmp/$name/LICENSE" "$out/licences/node/"
cp "$repo/LICENSE" "$out/licences/switchboard.txt"
node "$here/finish.mjs" "$out" "$SOURCE_DATE_EPOCH"
