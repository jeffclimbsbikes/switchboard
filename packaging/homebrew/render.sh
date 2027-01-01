#!/bin/bash
# packaging/homebrew/render.sh <cask|formula> <version> <sha256>... > switchboard.rb
# formula takes the arm64 and then the x86_64 sum.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd -P)
case ${1:-}:$# in
  cask:3) sed -e "s/@VERSION@/$2/" -e "s/@SHA256@/$3/" "$here/cask.rb.in" ;;
  formula:4) sed -e "s/@VERSION@/$2/g" -e "s/@SHA256_LINUX_ARM64@/$3/" -e "s/@SHA256_LINUX_X86_64@/$4/" "$here/formula.rb.in" ;;
  *) echo "usage: render.sh cask <version> <sha256> | formula <version> <arm64 sha256> <x86_64 sha256>" >&2; exit 64 ;;
esac
