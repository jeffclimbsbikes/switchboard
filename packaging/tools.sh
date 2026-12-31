#!/bin/bash
# packaging/tools.sh <zig|cargo-zigbuild|cargo-about|actionlint>
# Downloads the pinned release into PACKAGING_CACHE (default packaging/.cache), once, and prints the program's path.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd -P)
# shellcheck source=tools.env
. "$here/tools.env"

case $(uname -s)-$(uname -m) in
  Darwin-arm64) host=darwin_arm64 apple_or_gnu=aarch64-apple-darwin musl=aarch64-apple-darwin zig_host=aarch64-macos go_host=darwin_arm64 ;;
  Linux-x86_64) host=linux_x64 apple_or_gnu=x86_64-unknown-linux-gnu musl=x86_64-unknown-linux-musl zig_host=x86_64-linux go_host=linux_amd64 ;;
  Linux-aarch64) host=linux_arm64 apple_or_gnu=aarch64-unknown-linux-gnu musl=aarch64-unknown-linux-musl zig_host=aarch64-linux go_host=linux_arm64 ;;
  *) echo "tools.sh: no tools are pinned for $(uname -s) $(uname -m)" >&2; exit 1 ;;
esac

case ${1:-} in
  zig)
    version=$ZIG_VERSION sum=ZIG_SHA256_$host program=zig
    url=https://ziglang.org/download/$version/zig-$zig_host-$version.tar.xz ;;
  cargo-zigbuild)
    version=$CARGO_ZIGBUILD_VERSION sum=CARGO_ZIGBUILD_SHA256_$host program=cargo-zigbuild
    url=https://github.com/rust-cross/cargo-zigbuild/releases/download/v$version/cargo-zigbuild-$apple_or_gnu.tar.xz ;;
  cargo-about)
    version=$CARGO_ABOUT_VERSION sum=CARGO_ABOUT_SHA256_$host program=cargo-about
    url=https://github.com/EmbarkStudios/cargo-about/releases/download/$version/cargo-about-$version-$musl.tar.gz ;;
  actionlint)
    version=$ACTIONLINT_VERSION sum=ACTIONLINT_SHA256_$host program=actionlint
    url=https://github.com/rhysd/actionlint/releases/download/v$version/actionlint_${version}_$go_host.tar.gz ;;
  *) echo "usage: tools.sh <zig|cargo-zigbuild|cargo-about|actionlint>" >&2; exit 64 ;;
esac
sum=${!sum}

cache=${PACKAGING_CACHE:-$here/.cache}
folder=$cache/$program-$version-$host
if [ ! -d "$folder" ]; then
  mkdir -p "$cache"
  tmp=$(mktemp -d "$cache/fetch.XXXXXX")
  trap 'rm -rf "$tmp"' EXIT
  curl -fsSL --retry 3 -o "$tmp/archive" "$url"
  if command -v sha256sum >/dev/null; then got=$(sha256sum "$tmp/archive"); else got=$(shasum -a 256 "$tmp/archive"); fi
  if [ "${got%% *}" != "$sum" ]; then
    echo "tools.sh: $url has SHA-256 ${got%% *}, expected $sum" >&2
    exit 1
  fi
  mkdir "$tmp/out"
  tar -xf "$tmp/archive" -C "$tmp/out"
  mv "$tmp/out" "$folder"
fi
found=$(find "$folder" -maxdepth 2 -type f -name "$program" | head -1)
[ -n "$found" ] || { echo "tools.sh: no $program in $url" >&2; exit 1; }
echo "$found"
