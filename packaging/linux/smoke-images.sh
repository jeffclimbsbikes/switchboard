#!/bin/bash
# packaging/linux/smoke-images.sh <tarball> <amd64|arm64> <image>...: unpacks the package and runs smoke.sh on each.
set -euo pipefail
[ $# -ge 3 ] || { echo "usage: smoke-images.sh <tarball> <amd64|arm64> <image>..." >&2; exit 64; }
here=$(cd "$(dirname "$0")" && pwd -P)
tarball=$1 platform=linux/$2
shift 2
tmp=$(mktemp -d "${TMPDIR:-/tmp}/switchboard-images.XXXXXX")
trap 'rm -rf "$tmp"' EXIT
tar -xzf "$tarball" -C "$tmp" --strip-components=1
cp "$here/../smoke.sh" "$tmp/"
chmod -R go+rX "$tmp"
for image in "$@"; do
  echo "== $image $platform"
  docker run --rm --init --cpus 2 --network none --platform "$platform" -v "$tmp:/package:ro" "$image" \
    sh /package/smoke.sh /package/bin/switchboard
done
