#!/bin/bash
# packaging/engine.sh <darwin-arm64|linux-x64|linux-arm64> <outdir>
# Makes <outdir>/{node,switchboard-claude,engine/,licences/}. Needs `npm ci` done in the repo, curl, and rustup's
# cargo. Any host builds both Linux targets; the Mac one needs a Mac.
set -euo pipefail
export LC_ALL=C
umask 022

here=$(cd "$(dirname "$0")" && pwd -P)
repo=$(dirname "$here")
usage="usage: engine.sh <darwin-arm64|linux-x64|linux-arm64> <outdir>"
[ $# -eq 2 ] || { echo "$usage" >&2; exit 64; }
target=$1
# shellcheck source=node.env
. "$here/node.env"
case $target in
  darwin-arm64) want=$NODE_SHA256_darwin_arm64 triple=aarch64-apple-darwin ;;
  linux-x64) want=$NODE_SHA256_linux_x64 triple=x86_64-unknown-linux-musl ;;
  linux-arm64) want=$NODE_SHA256_linux_arm64 triple=aarch64-unknown-linux-musl ;;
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
# No peer-only packages: what is needed to run is a direct dependency.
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

# The same bytes wherever the checkout and the cargo registry are.
cargo_home=${CARGO_HOME:-$HOME/.cargo}
target_dir=${CARGO_TARGET_DIR:-$repo/target}
(
  cd "$repo"
  CARGO_ENCODED_RUSTFLAGS=$(printf '%s\037%s\037%s' "--remap-path-prefix=$repo=/switchboard" \
    "--remap-path-prefix=$target_dir=/target" "--remap-path-prefix=$cargo_home=/cargo")
  case $target in
    darwin-*)
      export MACOSX_DEPLOYMENT_TARGET=14.0
      # The linker's UUID otherwise covers the paths of the object files.
      CARGO_ENCODED_RUSTFLAGS+=$(printf '\037%s' "-Clink-arg=-Wl,-oso_prefix,$target_dir/")
      ;;
    linux-x64) export CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld ;;
    linux-arm64) export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld ;;
  esac
  export CARGO_ENCODED_RUSTFLAGS
  cargo build --release --locked --target "$triple" -p claude-driver >&2
  cargo metadata --format-version 1 --locked --filter-platform "$triple" > "$tmp/cargo.json"
)
cp "$target_dir/$triple/release/switchboard-claude" "$out/switchboard-claude"

# Linked into the binary besides the crates: Rust's standard library, and musl on Linux.
mkdir -p "$out/licences/rust"
cp "$(cd "$repo" && rustc --print sysroot)/share/doc/rust/COPYRIGHT-library.html" "$out/licences/rust/"
case $target in
  linux-*) cp "$here/musl-COPYRIGHT" "$out/licences/rust/" ;;
esac

mkdir -p "$out/licences/node"
cp "$tmp/$name/LICENSE" "$out/licences/node/"
cp "$repo/LICENSE" "$out/licences/switchboard.txt"
node "$here/finish.mjs" "$out" "$SOURCE_DATE_EPOCH" "$tmp/cargo.json"

anthropic=$(find "$out" -path '*@anthropic-ai*')
[ -z "$anthropic" ] || { printf "engine.sh: a release must not contain Anthropic's code:\n%s\n" "$anthropic" >&2; exit 1; }
