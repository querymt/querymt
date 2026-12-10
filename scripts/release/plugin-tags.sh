#!/usr/bin/env bash
# Print the OCI tags a plugin build writes, one per line.
#
#   plugin-tags.sh <channel> <version> <sha> <kind> [<feature> [<os> <arch>]]
#   plugin-tags.sh --check-release-ref <ref-name> <version>
#
# channel  release (a `v*` tag build) or main (any other build)
# version  the plugin crate's version, X.Y.Z
# sha      the commit hash (at least 7 hex characters)
# kind     native or wasm
# feature  the feature tag of a native plugin (e.g. metal, default)
# os arch  the platform of one native per-platform artifact
#
# Native, without os/arch, lists the tags of the multi-platform index (the plain
# <version> and stable/latest tags only for the `default` feature); with os/arch
# it lists the tag of that platform's artifact. The per-platform tag
# without a version (<os>-<arch>-<feature>) is never listed: it named neither
# channel.
#
# --check-release-ref fails unless <ref-name> is `v<version>`, so a release tag
# can only publish the crate version it names.
#
# Env PLUGIN_VARIANT (optional, e.g. moecache) names an experimental build of the
# plugin, published to the same repository. Every tag it prints then starts with
# `<variant>-` (moecache-0.6.0-metal, moecache-latest-metal, ...), so the build
# never writes a tag of the regular builds, and its release tag is
# `<variant>-v<version>`.
set -euo pipefail

usage() {
  sed -n '2,/^set -euo/p' "$0" | sed '$d' | sed 's/^# \{0,1\}//' >&2
  exit 2
}

variant="${PLUGIN_VARIANT:-}"
if [ -n "$variant" ] && ! [[ "$variant" =~ ^[a-z][a-z0-9]*$ ]]; then
  echo "plugin-tags: PLUGIN_VARIANT must be lowercase letters and digits, got '$variant'" >&2
  exit 1
fi
prefix="${variant:+$variant-}"

if [ "${1:-}" = "--check-release-ref" ]; then
  [ "$#" -eq 3 ] || usage
  ref="$2"
  version="$3"
  if [ "$ref" != "${prefix}v$version" ]; then
    echo "plugin-tags: release tag '$ref' does not match the plugin crate version '$version' (expected '${prefix}v$version')" >&2
    exit 1
  fi
  exit 0
fi

[ "$#" -ge 4 ] && [ "$#" -le 7 ] || usage
channel="$1"
version="$2"
sha="$3"
kind="$4"
feature="${5:-}"
os="${6:-}"
arch="${7:-}"

[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || {
  echo "plugin-tags: version must be X.Y.Z, got '$version'" >&2
  exit 1
}
[[ "$sha" =~ ^[0-9a-f]{7,}$ ]] || {
  echo "plugin-tags: sha must be at least 7 lowercase hex characters, got '$sha'" >&2
  exit 1
}
case "$channel" in release | main) ;; *)
  echo "plugin-tags: channel must be release or main, got '$channel'" >&2
  exit 1
  ;;
esac
case "$kind" in native | wasm) ;; *)
  echo "plugin-tags: kind must be native or wasm, got '$kind'" >&2
  exit 1
  ;;
esac
if [ "$kind" = native ]; then
  [ -n "$feature" ] || {
    echo "plugin-tags: a native plugin needs a feature tag" >&2
    exit 1
  }
  if [ -n "$os" ] && [ -z "$arch" ]; then
    echo "plugin-tags: os needs an arch" >&2
    exit 1
  fi
elif [ -n "$feature$os$arch" ]; then
  echo "plugin-tags: a wasm plugin has no feature, os or arch" >&2
  exit 1
fi

if [ "$channel" = release ]; then
  base="${prefix}$version"
  alias_prefix="${prefix}stable"
else
  base="${prefix}$version-dev.${sha:0:7}"
  alias_prefix="${prefix}latest"
fi

if [ "$kind" = wasm ]; then
  printf '%s\n' "$base" "$alias_prefix"
elif [ -n "$os" ]; then
  # The artifact of one platform: only the immutable tag.
  printf '%s\n' "$base-$os-$arch-$feature"
else
  printf '%s\n' "$base-$feature" "$alias_prefix-$feature"
  # The plain tags belong to the default feature set only.
  if [ "$feature" = default ]; then
    printf '%s\n' "$base" "$alias_prefix"
  fi
fi
