#!/bin/bash
# packaging/linux/make-tarball.sh <arm64|x86_64> [outdir]
# Makes switchboard-<version>-linux-<arch>.tar.gz. Extracted with --strip-components=1 into ~/.local it is a
# complete install, systemd user unit included.
set -euo pipefail
export LC_ALL=C
umask 022

here=$(cd "$(dirname "$0")" && pwd -P)
repo=$(cd "$here/../.." && pwd -P)
case ${1:-} in
  arm64) target=linux-arm64 ;;
  x86_64) target=linux-x64 ;;
  *) echo "usage: make-tarball.sh <arm64|x86_64> [outdir]" >&2; exit 64 ;;
esac
arch=$1
mkdir -p "${2:-$repo/packaging/out}"
out=$(cd "${2:-$repo/packaging/out}" && pwd -P)
version=$(node -p 'require(process.argv[1]).version' "$repo/package.json")
export SOURCE_DATE_EPOCH=${SOURCE_DATE_EPOCH:-$(git -C "$repo" log -1 --format=%ct 2>/dev/null || echo 0)}
name=switchboard-$version-linux-$arch

tmp=$(mktemp -d "${TMPDIR:-/tmp}/switchboard-tarball.XXXXXX")
trap 'rm -rf "$tmp"' EXIT
root=$tmp/$name
mkdir -p "$root/bin" "$root/lib/switchboard" "$root/share/systemd/user"
"$here/../engine.sh" "$target" "$root/lib/switchboard"
cp "$here/switchboard" "$root/bin/switchboard"
cp "$here/switchboard.service" "$root/share/systemd/user/"

python3 -I - "$tmp" "$name" "$out/$name.tar.gz" "$SOURCE_DATE_EPOCH" <<'PY'
import gzip, os, sys, tarfile

top, name, dest, epoch = sys.argv[1:]
paths = [name]
for folder, dirs, files in os.walk(os.path.join(top, name)):
    paths += [os.path.relpath(os.path.join(folder, x), top) for x in dirs + files]

def normal(info):
    info.uid = info.gid = 0
    info.uname = info.gname = ""
    info.mtime = int(epoch)
    programs = ("/bin/switchboard", "/lib/switchboard/node", "/lib/switchboard/switchboard-claude")
    info.mode = 0o755 if info.isdir() or info.name.endswith(programs) else 0o644
    return info

with open(dest, "wb") as raw, gzip.GzipFile(filename="", mode="wb", fileobj=raw, mtime=0) as packed:
    with tarfile.open(fileobj=packed, mode="w", format=tarfile.GNU_FORMAT) as tar:
        for path in sorted(paths):
            tar.add(os.path.join(top, path), arcname=path, recursive=False, filter=normal)
PY
echo "$out/$name.tar.gz"
