#!/usr/bin/env bash
# Upload demo videos to the store (Cloudflare R2 behind https://store.query.mt).
#
#   demos/publish.sh [--dry-run] [--all | <clip>...]
#
# Per clip, from target/demos/web/<clip>/ (encoded again with demos/web.sh
# when missing or made from an older master) and target/demos/<clip>.webp if any
# (the animated WebP for the GitHub README, from demos/webp.sh):
#
#   demos/<clip>/<clip>.<hash>.av1.mp4
#   demos/<clip>/<clip>.<hash>.h264.mp4
#   demos/<clip>/<clip>.<hash>.jpg
#   demos/<clip>/<clip>.<hash>.webp
#
# <hash> is the start of the file's SHA-256, so a name never changes content:
# the files are cached for a year as immutable, and never overwritten or
# deleted (old links keep working). Then the clip's entry in
# demos/manifest.json (cached 5 minutes) is replaced with the new URLs, and the
# <video> and Markdown snippets are printed.
#
# --dry-run   encode and hash, print what would be uploaded; touch nothing remote
#
# Environment:
#   QMT_STORE_REMOTE  rclone remote and bucket (default: querymt:querymt)
#   QMT_STORE_URL     public URL of the bucket (default: https://store.query.mt)
#
# The rclone remote holds the R2 credentials, outside the repository; see
# "Publishing" in demos/README.md for the one-time setup.
set -euo pipefail

REMOTE="${QMT_STORE_REMOTE:-querymt:querymt}"
BASE_URL="${QMT_STORE_URL:-https://store.query.mt}"
BASE_URL="${BASE_URL%/}"
PREFIX="demos"
IMMUTABLE="public, max-age=31536000, immutable"
MANIFEST_CACHE="public, max-age=300"

cd "$(git rev-parse --show-toplevel)"
DEMOS_OUT="target/demos"

usage() {
  echo "usage: demos/publish.sh [--dry-run] [--all | <clip>...]" >&2
}

die() {
  echo "publish.sh: $*" >&2
  exit 1
}

sha256() {
  if command -v sha256sum > /dev/null 2>&1; then
    sha256sum "$1" | cut -d' ' -f1
  else
    shasum -a 256 "$1" | cut -d' ' -f1
  fi
}

bytes() {
  wc -c < "$1" | tr -d ' '
}

dry=0
all=0
clips=()
for arg in "$@"; do
  case "$arg" in
    --dry-run) dry=1 ;;
    --all) all=1 ;;
    -h | --help)
      sed -n '2,28p' "$0" | sed 's/^# \{0,1\}//'
      exit 0
      ;;
    -*)
      echo "publish.sh: unknown option $arg" >&2
      usage
      exit 2
      ;;
    *) clips+=("$arg") ;;
  esac
done

if [ "$all" = 1 ]; then
  [ "${#clips[@]}" -eq 0 ] || { usage; exit 2; }
  for dir in demos/clips/*/; do
    clip="$(basename "$dir")"
    [ -f "$DEMOS_OUT/$clip.mp4" ] && clips+=("$clip")
  done
  [ "${#clips[@]}" -gt 0 ] || die "no masters in $DEMOS_OUT: run demos/film.sh first"
fi
[ "${#clips[@]}" -gt 0 ] || { usage; exit 2; }

# --- Prerequisites and inputs, checked before anything is uploaded.
command -v jq > /dev/null 2>&1 || die "jq is required (brew install jq)"
if [ "$dry" = 0 ]; then
  command -v rclone > /dev/null 2>&1 || die "rclone is required (brew install rclone)"
  grep -qx "${REMOTE%%:*}:" <<< "$(rclone listremotes)" \
    || die "no rclone remote '${REMOTE%%:*}': see \"Publishing\" in demos/README.md"
fi
for clip in "${clips[@]}"; do
  [ -f "demos/clips/$clip/clip.json" ] || die "no demos/clips/$clip/clip.json"
  master="$DEMOS_OUT/$clip.mp4"
  [ -f "$master" ] || die "no $master: run demos/film.sh $clip first"
  webp="$DEMOS_OUT/$clip.webp"
  if [ -f "$webp" ] && [ "$webp" -ot "$master" ]; then
    die "$webp is older than its master: run demos/webp.sh $clip, or delete it to publish without one"
  fi
done

commit="$(git rev-parse --short HEAD)"
git diff --quiet HEAD -- demos crates/querymt-gpui || commit="$commit-dirty"
now="$(date -u +%Y-%m-%dT%H:%M:%SZ)"

# upload <local file> <key> <content type> <cache control>
upload() {
  if [ "$dry" = 1 ]; then
    echo "    would upload $1 -> $BASE_URL/$2"
    return
  fi
  rclone copyto "$1" "$REMOTE/$2" \
    --s3-no-check-bucket \
    --header-upload "Content-Type: $3" \
    --header-upload "Cache-Control: $4" \
    || die "uploading $1 failed"
  echo "    uploaded $BASE_URL/$2"
}

# present <dir key> <name>: is the object already in the bucket?
present() {
  [ "$dry" = 0 ] || return 1
  local listing rc=0 errors
  errors="$(mktemp)"
  listing="$(rclone lsf "$REMOTE/$1/" --s3-no-check-bucket --files-only --include "/$2" 2> "$errors")" || rc=$?
  case "$rc" in
    0) rm -f "$errors"; [ -n "$listing" ] ;;
    # rclone's "directory not found" (backends with directories; R2 has none
    # and lists an empty prefix as nothing).
    3) rm -f "$errors"; return 1 ;;
    *)
      cat "$errors" >&2
      rm -f "$errors"
      die "listing $REMOTE/$1 failed (credentials? see \"Publishing\" in demos/README.md)"
      ;;
  esac
}

# publish_file <local file> <clip> <suffix> <content type>: uploads the file
# under its hashed name unless it is there already (a hashed name is never
# rewritten, so an object that is there is this file), and sets URL.
URL=""
publish_file() {
  local name
  name="$2.$(sha256 "$1" | cut -c1-12).$3"
  if present "$PREFIX/$2" "$name"; then
    echo "    already there: $BASE_URL/$PREFIX/$2/$name"
  else
    upload "$1" "$PREFIX/$2/$name" "$4" "$IMMUTABLE"
  fi
  URL="$BASE_URL/$PREFIX/$2/$name"
}

# --- The files.
entries="{}"
for clip in "${clips[@]}"; do
  echo "==> $clip"
  master="$DEMOS_OUT/$clip.mp4"
  web="$DEMOS_OUT/web/$clip"
  meta="$web/web.json"

  # Encodes made before the footage range and captions existed are made again.
  if [ ! -f "$meta" ] || [ "$(jq -r .master_sha256 "$meta")" != "$(sha256 "$master")" ] \
    || [ "$(jq -r 'has("footage") and has("captions")' "$meta")" != true ]; then
    demos/web.sh "$clip" || die "encoding $clip failed"
  fi

  av1="$web/$(jq -r .files.av1.file "$meta")"
  h264="$web/$(jq -r .files.h264.file "$meta")"
  poster="$web/$(jq -r .files.poster.file "$meta")"
  webp="$DEMOS_OUT/$clip.webp"

  publish_file "$av1" "$clip" av1.mp4 video/mp4
  av1_url="$URL"
  publish_file "$h264" "$clip" h264.mp4 video/mp4
  h264_url="$URL"
  publish_file "$poster" "$clip" jpg image/jpeg
  poster_url="$URL"
  webp_url=""
  webp_bytes=0
  if [ -f "$webp" ]; then
    publish_file "$webp" "$clip" webp image/webp
    webp_url="$URL"
    webp_bytes="$(bytes "$webp")"
  fi

  entry="$(jq -n \
    --slurpfile meta "$meta" \
    --slurpfile vars "demos/clips/$clip/clip.json" \
    --arg av1 "$av1_url" --argjson av1_bytes "$(bytes "$av1")" \
    --arg h264 "$h264_url" --argjson h264_bytes "$(bytes "$h264")" \
    --arg poster "$poster_url" \
    --arg webp "$webp_url" --argjson webp_bytes "$webp_bytes" \
    --arg commit "$commit" --arg now "$now" \
    '$meta[0] as $m | {
      title: ($vars[0].title // ""),
      width: $m.width,
      height: $m.height,
      duration: $m.duration,
      footage: $m.footage,
      captions: $m.captions,
      poster: $poster,
      sources: [
        { src: $av1, type: $m.files.av1.type, bytes: $av1_bytes },
        { src: $h264, type: $m.files.h264.type, bytes: $h264_bytes }
      ],
      webp: (if $webp == "" then null else { src: $webp, bytes: $webp_bytes } end),
      commit: $commit,
      published: $now
    }')"
  entries="$(jq --arg clip "$clip" --argjson entry "$entry" '.[$clip] = $entry' <<< "$entries")"
done

# --- The manifest: read, replace these clips' entries, write back.
# Not locked: two publishes at once can lose one's entries (run it again).
manifest_key="$PREFIX/manifest.json"
mkdir -p "$DEMOS_OUT/web"
empty='{"version":1,"clips":{}}'
if [ "$dry" = 1 ]; then
  current="$(cat "$DEMOS_OUT/web/manifest.json" 2> /dev/null || echo "$empty")"
elif present "$PREFIX" manifest.json; then
  current="$(rclone cat "$REMOTE/$manifest_key")" || die "reading $manifest_key failed"
else
  current="$empty"
fi
manifest="$(jq --argjson entries "$entries" --arg base "$BASE_URL" --arg now "$now" \
  '.version = 1 | .base = $base | .updated = $now | .clips = ((.clips // {}) + $entries)' \
  <<< "$current")" || die "the current $manifest_key is not valid JSON"

echo "==> manifest"
if [ "$dry" = 1 ]; then
  printf '%s\n' "$manifest" > "$DEMOS_OUT/web/manifest.dry-run.json"
  echo "    would upload $DEMOS_OUT/web/manifest.dry-run.json -> $BASE_URL/$manifest_key"
else
  printf '%s\n' "$manifest" > "$DEMOS_OUT/web/manifest.json"
  upload "$DEMOS_OUT/web/manifest.json" "$manifest_key" "application/json; charset=utf-8" "$MANIFEST_CACHE"
fi

# --- Snippets to paste.
jq -r 'to_entries[] | .key as $clip | .value as $c |
  "\n==> \($clip): HTML\n" +
  "<video autoplay muted loop playsinline preload=\"metadata\" width=\"\($c.width)\" height=\"\($c.height)\" poster=\"\($c.poster)\">\n" +
  ([$c.sources[] | "  <source src=\"\(.src)\" type='\''\(.type)'\''>\n"] | join("")) +
  "</video>" +
  (if $c.webp then "\n\n==> \($clip): Markdown (animated WebP, for the GitHub README)\n![\(if $c.title == "" then $clip else $c.title end)](\($c.webp.src))" else "" end)' \
  <<< "$entries"
