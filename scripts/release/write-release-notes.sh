#!/usr/bin/env bash
# Write the Markdown "Downloads" section that both release bodies publish:
# a short intro, then one list per platform (macOS, Linux, Windows, FreeBSD)
# listing every product built for it (QueryMT Desktop, qmt, qmtcode, qmacp,
# qmcp) with a link and the file size, then the web build / manifest / any
# unrecognised files, and finally the Sigstore attestation verification note.
# The GitHub release pages do not render an attestation panel for this
# repository, so the note is the only reliable verification surface in the
# body.
#
#   write-release-notes.sh <owner/repo> <tag> <version-name> <artifacts-dir> <output-file>
#
# <tag> is the release tag the download URLs point at (vX.Y.Z, or nightly for
# the rolling release - never the internal nightly-staging tag). <version-name>
# is the label inside the artifact names (vX.Y.Z or nightly). Files that match
# no known pattern are listed under "Web build & other files" instead of being
# skipped. Platforms with no files are omitted.
set -euo pipefail

usage="usage: write-release-notes.sh <owner/repo> <tag> <version-name> <artifacts-dir> <output-file>"
if [ "$#" -ne 5 ]; then
  echo "$usage" >&2
  exit 1
fi

repo="$1"
tag="$2"
version_name="$3"
artifacts_dir="$4"
output="$5"

if [[ ! "$repo" == */* ]]; then
  echo "write-release-notes: repo must be owner/name, got '$repo'" >&2
  exit 1
fi
if [ ! -d "$artifacts_dir" ]; then
  echo "write-release-notes: artifacts dir not found: $artifacts_dir" >&2
  exit 1
fi

base_url="${GITHUB_SERVER_URL:-https://github.com}"

# Platform keys in display order, and their headings. Index-aligned
# (bash 3.2 compatible: no associative arrays).
platform_keys=(macos-arm macos-x64 linux-x64 linux-arm windows-x64 windows-arm freebsd-x64 other)
platform_titles=("macOS - Apple Silicon" "macOS - Intel" "Linux - x86_64" "Linux - ARM64" \
  "Windows - x64" "Windows - ARM64" "FreeBSD - x86_64" "Web build & other files")

# Rows inside a platform are ordered by slot, so the desktop app always leads
# and the CLI tools follow in a fixed order.
SLOTS=6
SLOT_DESKTOP=0
SLOT_DESKTOP_BUNDLE=1 # macOS .app tarball, listed after the DMG
SLOT_QMT=2
SLOT_QMTCODE=3
SLOT_QMACP=4
SLOT_QMCP=5
# Slots used by the "other" platform.
SLOT_WEB=0
SLOT_MANIFEST=1
SLOT_SIG=2
SLOT_UNKNOWN=3

rows=()
for _ in "${platform_keys[@]}"; do
  for _ in $(seq 1 "$SLOTS"); do rows+=(""); done
done

platform_idx() { # platform key -> index
  local i=0 k
  for k in "${platform_keys[@]}"; do
    [ "$k" = "$1" ] && { echo "$i"; return 0; }
    i=$((i + 1))
  done
  return 1
}

# Rust target triple -> platform key ("" if unknown).
triple_platform() {
  case "$1" in
    aarch64-apple-darwin) echo "macos-arm" ;;
    x86_64-apple-darwin) echo "macos-x64" ;;
    x86_64-unknown-linux-musl) echo "linux-x64" ;;
    aarch64-unknown-linux-musl) echo "linux-arm" ;;
    x86_64-pc-windows-msvc) echo "windows-x64" ;;
    aarch64-pc-windows-msvc) echo "windows-arm" ;;
    x86_64-unknown-freebsd) echo "freebsd-x64" ;;
    *) echo "" ;;
  esac
}

# Desktop installer suffix -> "<platform key>|<product label>" ("" if unknown).
desktop_target() {
  case "$1" in
    macos-aarch64.dmg) echo "macos-arm|QueryMT Desktop (DMG)" ;;
    macos-aarch64.app.tar.gz) echo "macos-arm|QueryMT Desktop (app bundle)" ;;
    macos-x86_64.dmg) echo "macos-x64|QueryMT Desktop (DMG)" ;;
    macos-x86_64.app.tar.gz) echo "macos-x64|QueryMT Desktop (app bundle)" ;;
    windows-x64-setup.exe) echo "windows-x64|QueryMT Desktop (installer)" ;;
    linux-x86_64.AppImage) echo "linux-x64|QueryMT Desktop (AppImage)" ;;
    linux-x86_64.deb) echo "linux-x64|QueryMT Desktop (deb)" ;;
    linux-aarch64.AppImage) echo "linux-arm|QueryMT Desktop (AppImage)" ;;
    linux-aarch64.deb) echo "linux-arm|QueryMT Desktop (deb)" ;;
    *) echo "" ;;
  esac
}

# Human-readable size of a file: 0 B, 812 KB, 48.2 MB, 1.3 GB.
human_size() {
  local bytes
  bytes="$(wc -c < "$1" | tr -d '[:space:]')"
  awk -v b="$bytes" 'BEGIN {
    if (b < 1024)             printf "%d B", b;
    else if (b < 1048576)     printf "%.0f KB", b / 1024;
    else if (b < 1073741824)  printf "%.1f MB", b / 1048576;
    else                      printf "%.1f GB", b / 1073741824;
  }'
}

add_row() { # platform-key slot product-label file-path
  local f url idx size
  f="$(basename "$4")"
  url="$base_url/$repo/releases/download/$tag/$f"
  idx=$(( $(platform_idx "$1") * SLOTS + $2 ))
  size="$(human_size "$4")"
  rows[idx]+="- [$3]($url) - $size"$'\n'
}

# Classify a CLI tool archive. Args: tool slot display-name path file.
add_tool() {
  local tool="$1" slot="$2" path="$3" f="$4" rest plat label
  rest="${f#"$tool-$version_name-"}"
  rest="${rest%.tar.gz}"
  rest="${rest%.zip}"
  plat="$(triple_platform "$rest")"
  if [ -z "$plat" ]; then
    add_row other "$SLOT_UNKNOWN" "$f" "$path"
    return
  fi
  label="$tool"
  case "$rest" in *-musl) label="$tool (static)" ;; esac
  add_row "$plat" "$slot" "$label" "$path"
}

shopt -s nullglob
for path in "$artifacts_dir"/*; do
  f="$(basename "$path")"
  [ -f "$path" ] || continue
  case "$f" in
    release.json)
      add_row other "$SLOT_MANIFEST" "Manifest (release.json)" "$path" ;;
    release.json.minisig)
      add_row other "$SLOT_SIG" "Manifest signature" "$path" ;;
    "querymt-desktop-web-$version_name.tar.gz")
      add_row other "$SLOT_WEB" "QueryMT Desktop (web build)" "$path" ;;
    "QueryMT-Desktop-$version_name-"*)
      rest="${f#QueryMT-Desktop-"$version_name"-}"
      target="$(desktop_target "$rest")"
      if [ -n "$target" ]; then
        slot="$SLOT_DESKTOP"
        case "$target" in *"(app bundle)") slot="$SLOT_DESKTOP_BUNDLE" ;; esac
        add_row "${target%%|*}" "$slot" "${target#*|}" "$path"
      else
        add_row other "$SLOT_UNKNOWN" "$f" "$path"
      fi ;;
    qmtcode-"$version_name-"*) add_tool qmtcode "$SLOT_QMTCODE" "$path" "$f" ;;
    qmacp-"$version_name-"*) add_tool qmacp "$SLOT_QMACP" "$path" "$f" ;;
    qmcp-"$version_name-"*) add_tool qmcp "$SLOT_QMCP" "$path" "$f" ;;
    qmt-"$version_name-"*) add_tool qmt "$SLOT_QMT" "$path" "$f" ;;
    *) add_row other "$SLOT_UNKNOWN" "$f" "$path" ;;
  esac
done

found=0
for r in "${rows[@]}"; do
  if [ -n "$r" ]; then found=1; fi
done
if [ "$found" -eq 0 ]; then
  echo "write-release-notes: no artifacts found in $artifacts_dir" >&2
  exit 1
fi

{
  printf '## Downloads\n\n'
  printf 'QueryMT ships as the **QueryMT Desktop** app, the **qmt** CLI, the **qmtcode** coding agent, and the **qmacp** / **qmcp** servers. Pick your platform below.\n'
  pi=0
  for title in "${platform_titles[@]}"; do
    block=""
    s=0
    while [ "$s" -lt "$SLOTS" ]; do
      block+="${rows[$((pi * SLOTS + s))]}"
      s=$((s + 1))
    done
    pi=$((pi + 1))
    if [ -z "$block" ]; then continue; fi
    printf '\n### %s\n\n' "$title"
    printf '%s' "$block"
  done
  # shellcheck disable=SC2016 # backticks are literal Markdown fences
  printf '\nEvery artifact above carries a Sigstore build-provenance attestation from the workflow that built it. Verify any download with:\n\n```\ngh attestation verify <file> --repo %s\n```\n' "$repo"
} > "$output"
