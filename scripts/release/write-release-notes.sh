#!/usr/bin/env bash
# Write the Markdown "Downloads" section that both release bodies publish:
# one table per product (QueryMT, QueryMT Code, qmacp, qmcp, QueryMT Desktop,
# Desktop web, manifest) linking every artifact by a human-readable platform
# label, plus the Sigstore attestation verification note. The GitHub release
# pages do not render an attestation panel for this repository, so the note is
# the only reliable verification surface in the body.
#
#   write-release-notes.sh <owner/repo> <tag> <version-name> <artifacts-dir> <output-file>
#
# <tag> is the release tag the download URLs point at (vX.Y.Z, or nightly for
# the rolling release — never the internal nightly-staging tag). <version-name>
# is the label inside the artifact names (vX.Y.Z or nightly). Files that match
# no known pattern are listed under "Other assets" instead of being skipped.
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

# Rust target triple -> human-readable platform label.
tool_label() {
  case "$1" in
    x86_64-unknown-linux-musl) echo "Linux x86_64 (static)" ;;
    aarch64-unknown-linux-musl) echo "Linux ARM64 (static)" ;;
    x86_64-apple-darwin) echo "macOS Intel" ;;
    aarch64-apple-darwin) echo "macOS Apple Silicon" ;;
    x86_64-pc-windows-msvc) echo "Windows x64" ;;
    aarch64-pc-windows-msvc) echo "Windows ARM64" ;;
    x86_64-unknown-freebsd) echo "FreeBSD x86_64" ;;
    *) echo "" ;;
  esac
}

# Desktop installer suffix -> human-readable platform label.
desktop_label() {
  case "$1" in
    macos-aarch64.app.tar.gz) echo "macOS Apple Silicon" ;;
    macos-x86_64.app.tar.gz) echo "macOS Intel" ;;
    macos-aarch64.dmg) echo "macOS Apple Silicon (DMG)" ;;
    macos-x86_64.dmg) echo "macOS Intel (DMG)" ;;
    windows-x64-setup.exe) echo "Windows x64 (installer)" ;;
    linux-x86_64.AppImage) echo "Linux x86_64 (AppImage)" ;;
    linux-aarch64.AppImage) echo "Linux ARM64 (AppImage)" ;;
    linux-x86_64.deb) echo "Linux x86_64 (deb)" ;;
    linux-aarch64.deb) echo "Linux ARM64 (deb)" ;;
    *) echo "" ;;
  esac
}

# Fixed section order; empty sections are omitted from the output.
sections=("QueryMT (qmt)" "QueryMT Code (qmtcode)" "qmacp" "qmcp" \
  "QueryMT Desktop" "QueryMT Desktop (web)" "Manifest" "Other assets")
rows=()
for _ in "${sections[@]}"; do rows+=(""); done

section_idx() { # section name -> index (bash 3.2 compatible)
  local i=0 s
  for s in "${sections[@]}"; do
    [ "$s" = "$1" ] && { echo "$i"; return 0; }
    i=$((i + 1))
  done
  return 1
}

add_row() { # section label file
  local url="$base_url/$repo/releases/download/$tag/$3"
  local idx
  idx="$(section_idx "$1")"
  rows[$idx]+="| $2 | [$3]($url) |"$'\n'
}

shopt -s nullglob
for path in "$artifacts_dir"/*; do
  f="$(basename "$path")"
  [ -f "$path" ] || continue
  case "$f" in
    release.json)
      add_row "Manifest" "manifest" "$f" ;;
    release.json.minisig)
      add_row "Manifest" "manifest signature" "$f" ;;
    "querymt-desktop-web-$version_name.tar.gz")
      add_row "QueryMT Desktop (web)" "Web build (tar.gz)" "$f" ;;
    "QueryMT-Desktop-$version_name-"*)
      rest="${f#QueryMT-Desktop-$version_name-}"
      label="$(desktop_label "$rest")"
      add_row "QueryMT Desktop" "${label:-$rest}" "$f" ;;
    qmtcode-"$version_name-"*)
      rest="${f#qmtcode-$version_name-}"; rest="${rest%.tar.gz}"; rest="${rest%.zip}"
      label="$(tool_label "$rest")"
      add_row "QueryMT Code (qmtcode)" "${label:-$rest}" "$f" ;;
    qmacp-"$version_name-"*)
      rest="${f#qmacp-$version_name-}"; rest="${rest%.tar.gz}"; rest="${rest%.zip}"
      label="$(tool_label "$rest")"
      add_row "qmacp" "${label:-$rest}" "$f" ;;
    qmcp-"$version_name-"*)
      rest="${f#qmcp-$version_name-}"; rest="${rest%.tar.gz}"; rest="${rest%.zip}"
      label="$(tool_label "$rest")"
      add_row "qmcp" "${label:-$rest}" "$f" ;;
    qmt-"$version_name-"*)
      rest="${f#qmt-$version_name-}"; rest="${rest%.tar.gz}"; rest="${rest%.zip}"
      label="$(tool_label "$rest")"
      add_row "QueryMT (qmt)" "${label:-$rest}" "$f" ;;
    *)
      add_row "Other assets" "$f" "$f" ;;
  esac
done

found=0
for r in "${rows[@]}"; do [ -n "$r" ] && found=1; done
if [ "$found" -eq 0 ]; then
  echo "write-release-notes: no artifacts found in $artifacts_dir" >&2
  exit 1
fi

{
  printf '## Downloads\n'
  local_i=0
  for s in "${sections[@]}"; do
    [ -n "${rows[$local_i]}" ] || continue
    printf '\n### %s\n\n| Platform | File |\n|----------|------|\n' "$s"
    printf '%s' "${rows[$local_i]}"
    local_i=$((local_i + 1))
  done
  printf '\nEvery artifact above carries a Sigstore build-provenance attestation from the workflow that built it. Verify any download with:\n\n```\ngh attestation verify <file> --repo %s\n```\n' "$repo"
} > "$output"