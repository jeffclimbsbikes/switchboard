#!/bin/bash
# packaging/version.sh: the version, from its one source, [workspace.package] in Cargo.toml.
set -euo pipefail
repo=$(cd "$(dirname "$0")/.." && pwd -P)
version=$(sed -n '/^\[workspace\.package\]/,/^\[[^w]/s/^version *= *"\([^"]*\)".*/\1/p' "$repo/Cargo.toml")
[ -n "$version" ] || { echo "version.sh: no version in Cargo.toml" >&2; exit 1; }
echo "$version"
