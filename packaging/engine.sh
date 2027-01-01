#!/bin/bash
# packaging/engine.sh <darwin-arm64|linux-x64|linux-arm64> <outdir>
# Makes <outdir>/{switchboard,licences/}. Needs curl and rustup's cargo. Any host builds both Linux targets, with
# zig as the linker; the Mac one needs a Mac.
set -euo pipefail
export LC_ALL=C
umask 022

here=$(cd "$(dirname "$0")" && pwd -P)
repo=$(dirname "$here")
usage="usage: engine.sh <darwin-arm64|linux-x64|linux-arm64> <outdir>"
[ $# -eq 2 ] || { echo "$usage" >&2; exit 64; }
target=$1
# The oldest glibc the Linux programs run on. Dynamic, so accounts and names from LDAP, systemd and mDNS resolve.
glibc=2.28
case $target in
  darwin-arm64) triple=aarch64-apple-darwin ;;
  linux-x64) triple=x86_64-unknown-linux-gnu ;;
  linux-arm64) triple=aarch64-unknown-linux-gnu ;;
  *) echo "$usage" >&2; exit 64 ;;
esac
mkdir -p "$2"
out=$(cd "$2" && pwd -P)
[ -z "$(ls -A "$out")" ] || { echo "engine.sh: $out is not empty" >&2; exit 1; }
: "${SOURCE_DATE_EPOCH:=$(git -C "$repo" log -1 --format=%ct 2>/dev/null || echo 0)}"
export SOURCE_DATE_EPOCH

about=$("$here/tools.sh" cargo-about)
case $target in
  linux-*)
    zigbuild=$("$here/tools.sh" cargo-zigbuild)
    CARGO_ZIGBUILD_ZIG_PATH=$("$here/tools.sh" zig)
    export CARGO_ZIGBUILD_ZIG_PATH
    ;;
esac

# The same bytes wherever the checkout and the cargo registry are.
cargo_home=${CARGO_HOME:-$HOME/.cargo}
target_dir=${CARGO_TARGET_DIR:-$repo/target}
(
  cd "$repo"
  CARGO_ENCODED_RUSTFLAGS=$(printf '%s\037%s\037%s' "--remap-path-prefix=$repo=/switchboard" \
    "--remap-path-prefix=$target_dir=/target" "--remap-path-prefix=$cargo_home=/cargo")
  export CFLAGS="-ffile-prefix-map=$repo=/switchboard -ffile-prefix-map=$target_dir=/target -ffile-prefix-map=$cargo_home=/cargo"
  export ZERO_AR_DATE=1
  if [ "$target" = darwin-arm64 ]; then
    export MACOSX_DEPLOYMENT_TARGET=14.0
    # The linker's UUID otherwise covers the paths of the object files.
    CARGO_ENCODED_RUSTFLAGS+=$(printf '\037%s' "-Clink-arg=-Wl,-oso_prefix,$target_dir/")
  fi
  export CARGO_ENCODED_RUSTFLAGS
  cargo fetch --locked >&2
  if [ "$target" = darwin-arm64 ]; then
    cargo build --release --locked --target "$triple" -p switchboard >&2
  else
    "$zigbuild" zigbuild --release --locked --target "$triple.$glibc" -p switchboard >&2
  fi
)
cp "$target_dir/$triple/release/switchboard" "$out/switchboard"

case $target in
  linux-*)
    newest=$(grep -ao 'GLIBC_2\.[0-9]*' "$out/switchboard" | cut -d. -f2 | sort -n | tail -1)
    if [ -z "$newest" ] || [ "$newest" -gt "${glibc#2.}" ]; then
      echo "engine.sh: the program asks for glibc 2.${newest:-?}, not $glibc" >&2
      exit 1
    fi
    ;;
esac

# What is linked in: the crates, Rust's standard library and SQLite. The C library is the system's own.
mkdir -p "$out/licences/rust"
cp "$repo/LICENSE" "$out/licences/switchboard.txt"
cp "$here/sqlite-notice.txt" "$out/licences/sqlite.txt"
cp "$(cd "$repo" && rustc --print sysroot)/share/doc/rust/COPYRIGHT-library.html" "$out/licences/rust/"
(cd "$repo" && "$about" generate --frozen --fail -c "$here/about.toml" -m crates/engine/Cargo.toml \
  --target "$triple" -o "$out/licences/rust/crates.txt" "$here/about.hbs" >&2)

# The same modes and times whoever built it, and when.
chmod -R u=rwX,go=rX "$out"
chmod 755 "$out/switchboard"
stamp=$(date -u -d "@$SOURCE_DATE_EPOCH" +%Y%m%d%H%M.%S 2>/dev/null || date -u -r "$SOURCE_DATE_EPOCH" +%Y%m%d%H%M.%S)
TZ=UTC find "$out" -exec touch -t "$stamp" {} +
