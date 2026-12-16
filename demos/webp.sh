#!/usr/bin/env bash
# Turn a rendered demo master into an animated WebP (for the GitHub README,
# which cannot play a video from another host; pages use <video>).
#
#   demos/webp.sh [--width 960] [--fps 15] [--var name=value]... <clip>
#
# Reads  target/demos/<clip>.mp4 (render it first: demos/film.sh <clip>)
# Writes target/demos/<clip>.webp
#
# --var renders the clip again for the WebP with that composition variable
# changed (the master is left alone): `--var drift=false` holds the camera
# where a slow drift would move it, which makes the file much smaller.
#
# Only the footage is kept: the title and end cards (or the frames held in
# their place) are cut, using the card length from demos/build.mjs and the
# footage length from the timing file.
#
# Lossy WebP at quality 75, full colour. A key frame every 5 frames: with
# fewer, faint ghosts of earlier frames stay behind in the dark UI (each
# frame is blended over the last). WebP has no motion prediction, so camera
# moves cost a lot, though about a third of what they cost in a GIF.
#
# Environment:
#   WEBP_Q     quality, 0 to 100 (default 75)
#   WEBP_KMAX  at most this many frames between key frames (default 5)
set -euo pipefail

WEBP_Q="${WEBP_Q:-75}"
WEBP_KMAX="${WEBP_KMAX:-5}"

cd "$(git rev-parse --show-toplevel)"

usage() {
  echo "usage: demos/webp.sh [--width 960] [--fps 15] [--var name=value]... <clip>" >&2
}

die() {
  echo "webp.sh: $*" >&2
  exit 1
}

width=960
fps=15
clip=""
vars=()
while [ "$#" -gt 0 ]; do
  case "$1" in
    --width) width="${2:?--width needs a value}"; shift 2 ;;
    --fps) fps="${2:?--fps needs a value}"; shift 2 ;;
    --var) vars+=("${2:?--var needs name=value}"); shift 2 ;;
    -h | --help)
      sed -n '2,25p' "$0" | sed 's/^# \{0,1\}//'
      exit 0
      ;;
    -*)
      echo "webp.sh: unknown option $1" >&2
      usage
      exit 2
      ;;
    *)
      [ -z "$clip" ] || { echo "webp.sh: one clip at a time" >&2; exit 2; }
      clip="$1"
      shift
      ;;
  esac
done
[ -n "$clip" ] || { usage; exit 2; }

command -v ffmpeg > /dev/null 2>&1 || die "ffmpeg is required (brew install ffmpeg)"
command -v img2webp > /dev/null 2>&1 || die "img2webp is required (brew install webp)"
command -v node > /dev/null 2>&1 || die "node is required"
command -v jq > /dev/null 2>&1 || die "jq is required (brew install jq)"

film="${QMT_FILM_OUT:-target/film}/$clip/$clip.film.json"
video="target/demos/$clip.mp4"
out="target/demos/$clip.webp"
[ -f "$video" ] || die "no $video: run demos/film.sh $clip first"
[ -f "$film" ] || die "no $film: run demos/film.sh $clip first"

work="$(mktemp -d -t "$clip-webp.XXXXXX")"
trap 'rm -rf "$work"' EXIT

# With --var: render the project again with the clip's variables and these on top.
if [ "${#vars[@]}" -gt 0 ]; then
  project="target/demos/$clip"
  [ -d "$project" ] || die "no $project: run demos/film.sh $clip first"
  # The single-quoted $ below are literal: sed patterns and JavaScript.
  # shellcheck disable=SC2016
  hyperframes="${HYPERFRAMES:-$(sed -n 's/^HYPERFRAMES="\${HYPERFRAMES:-\(.*\)}"$/\1/p' demos/film.sh)}"
  # shellcheck disable=SC2016
  master_crf="${MASTER_CRF:-$(sed -n 's/^MASTER_CRF="\${MASTER_CRF:-\(.*\)}"$/\1/p' demos/film.sh)}"
  # shellcheck disable=SC2016
  node -e '
    const fs = require("fs");
    const [file, out, ...pairs] = process.argv.slice(1);
    const all = JSON.parse(fs.readFileSync(file, "utf8"));
    for (const pair of pairs) {
      const at = pair.indexOf("=");
      if (at < 1) { console.error(`webp.sh: --var ${pair}: expected name=value`); process.exit(2); }
      const text = pair.slice(at + 1);
      let value = text;
      try { value = JSON.parse(text); } catch {}
      all[pair.slice(0, at)] = value;
    }
    fs.writeFileSync(out, JSON.stringify(all));
  ' "demos/clips/$clip/clip.json" "$work/vars.json" "${vars[@]}"
  video="$work/render.mp4"
  npx --yes "hyperframes@$hyperframes" render "$project" --variables-file "$work/vars.json" \
    --output "$video" --quality delivery --crf "$master_crf" > /dev/null 2>&1 \
    || die "rendering $clip for the WebP failed"
fi

start="$(node --input-type=module -e 'import { TITLE_S } from "./demos/build.mjs"; console.log(TITLE_S)')"
length="$(jq -r '(.frames / .fps)' "$film")"
frame_ms="$(awk -v fps="$fps" 'BEGIN { printf "%d", 1000 / fps + 0.5 }')"

mkdir "$work/frames"
ffmpeg -v error -y -ss "$start" -t "$length" -i "$video" \
  -vf "fps=$fps,scale=$width:-1:flags=lanczos" "$work/frames/f%06d.png" \
  || die "extracting frames of $clip failed"

# File options (-sharp_yuv: crisper coloured edges and text), then per-frame
# options, then the frames in order.
img2webp -loop 0 -sharp_yuv -kmax "$WEBP_KMAX" \
  -d "$frame_ms" -lossy -q "$WEBP_Q" -m 4 \
  "$work"/frames/f*.png -o "$out" > /dev/null 2>&1 \
  || die "encoding $out failed"

bytes="$(wc -c < "$out" | tr -d ' ')"
echo "==> $out ($((bytes / 1024)) KiB, ${length}s, ${width}px at ${fps} fps)"
