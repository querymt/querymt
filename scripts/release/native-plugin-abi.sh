#!/usr/bin/env bash
# Print the native plugin ABI version of the source being built: the N of
# `pub const NATIVE_PLUGIN_ABI: u32 = N;` in crates/querymt/src/plugin/mod.rs.
# It feeds the `mt.query.plugin.api` annotation. Fails when the constant is
# absent, so a publish never guesses.
#
#   native-plugin-abi.sh [path/to/plugin/mod.rs]
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
file="${1:-$here/../../crates/querymt/src/plugin/mod.rs}"

abi="$(
  sed -n -E 's/^[[:space:]]*pub const NATIVE_PLUGIN_ABI: u32 = ([0-9]+);.*$/\1/p' "$file" | head -n 1
)"

if [ -z "$abi" ]; then
  echo "native-plugin-abi: no 'pub const NATIVE_PLUGIN_ABI: u32 = N;' in $file" >&2
  exit 1
fi
echo "$abi"
