#!/usr/bin/env bash
# Turn a demo into an animated WebP (for the GitHub README, which cannot play
# a video from another host; pages use <video>).
#
#   demos/webp.sh [--width 960] [--fps 15] [--var name=value]... [--from-master] <clip>
#
# Reads  target/demos/<clip>/ (the assembled project: demos/film.sh <clip>)
# Writes target/demos/<clip>.webp
#
# The frames come straight from HyperFrames as PNGs at the WebP's own frame
# rate, so the footage is not squeezed through the master's H.264 first.
# --from-master takes them from target/demos/<clip>.mp4 instead (quicker, a
# little softer; cannot be combined with --var).
#
# --var renders the clip with that composition variable changed on top of
# demos/clips/<clip>/clip.json (the master is left alone): `--var drift=false`
# holds the camera where a slow drift would move it, which makes the file
# smaller.
#
# Only the footage is kept: the title and end cards (or the frames held in
# their place) are cut, using the card length from demos/build.mjs and the
# footage length from the timing file.
#
# The frames are scaled down in RGB with a box filter (no ringing), then
# encoded as near-lossless WebP by default. Lossy WebP (VP8) rings around small
# text, and because every frame is blended over the last one, pixels that are
# "close enough" are kept from the frame before and pile up as ghosts in the
# dark UI. Near-lossless keeps the lossless coder, with no VP8, no blending
# and no ghosts, and still costs about 1.9 MB for readme-ask at 960 px.
#
# Environment:
#   WEBP_MODE    near (default), lossless, lossy or mixed
#   WEBP_NEAR    near-lossless level, 0 (most smoothing) to 100 (none); default 40
#   WEBP_Q       quality of lossy and mixed, 0 to 100 (default 90)
#   WEBP_KMAX    at most this many frames between key frames (default 30)
#   WEBP_METHOD  compression effort, 0 (fast) to 6 (slowest, smallest) (default 6)
set -euo pipefail

WEBP_MODE="${WEBP_MODE:-near}"
WEBP_NEAR="${WEBP_NEAR:-40}"
WEBP_Q="${WEBP_Q:-90}"
WEBP_KMAX="${WEBP_KMAX:-30}"
WEBP_METHOD="${WEBP_METHOD:-6}"

cd "$(git rev-parse --show-toplevel)"

usage() {
  echo "usage: demos/webp.sh [--width 960] [--fps 15] [--var name=value]... [--from-master] <clip>" >&2
}

die() {
  echo "webp.sh: $*" >&2
  exit 1
}

width=960
fps=15
clip=""
from_master=0
vars=()
while [ "$#" -gt 0 ]; do
  case "$1" in
    --width) width="${2:?--width needs a value}"; shift 2 ;;
    --fps) fps="${2:?--fps needs a value}"; shift 2 ;;
    --var) vars+=("${2:?--var needs name=value}"); shift 2 ;;
    --from-master) from_master=1; shift ;;
    -h | --help)
      sed -n '2,36p' "$0" | sed 's/^# \{0,1\}//'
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
[ "$from_master" = 0 ] || [ "${#vars[@]}" -eq 0 ] || die "--var needs a fresh render; it cannot be used with --from-master"
case "$WEBP_MODE" in near | lossless | lossy | mixed) ;; *) die "WEBP_MODE is near, lossless, lossy or mixed (not $WEBP_MODE)" ;; esac

command -v ffmpeg > /dev/null 2>&1 || die "ffmpeg is required (brew install ffmpeg)"
command -v img2webp > /dev/null 2>&1 || die "img2webp is required (brew install webp)"
command -v node > /dev/null 2>&1 || die "node is required"
command -v jq > /dev/null 2>&1 || die "jq is required (brew install jq)"

film="${QMT_FILM_OUT:-target/film}/$clip/$clip.film.json"
project="target/demos/$clip"
video="target/demos/$clip.mp4"
out="target/demos/$clip.webp"
[ -f "$film" ] || die "no $film: run demos/film.sh $clip first"
if [ "$from_master" = 1 ]; then
  [ -f "$video" ] || die "no $video: run demos/film.sh $clip first"
else
  [ -d "$project" ] || die "no $project: run demos/film.sh $clip first"
fi

work="$(mktemp -d -t "$clip-webp.XXXXXX")"
trap 'rm -rf "$work"' EXIT

start="$(node --input-type=module -e 'import { TITLE_S } from "./demos/build.mjs"; console.log(TITLE_S)')"
length="$(jq -r '(.frames / .fps)' "$film")"
end="$(awk -v s="$start" -v l="$length" 'BEGIN { printf "%.4f", s + l }')"
frame_ms="$(awk -v fps="$fps" 'BEGIN { printf "%d", 1000 / fps + 0.5 }')"

# Box filter: every source pixel counts equally, so no halos around text.
# Converting to RGB first keeps the colour matrix of the source.
scale="scale=$width:-2:flags=area+accurate_rnd,format=rgb24"

mkdir "$work/frames"
if [ "$from_master" = 1 ]; then
  ffmpeg -v error -y -ss "$start" -t "$length" -i "$video" \
    -vf "fps=$fps,format=rgb24,$scale" "$work/frames/f%06d.png" \
    || die "extracting frames of $clip failed"
else
  # The single-quoted $ below are literal: sed patterns and JavaScript.
  # shellcheck disable=SC2016
  hyperframes="${HYPERFRAMES:-$(sed -n 's/^HYPERFRAMES="\${HYPERFRAMES:-\(.*\)}"$/\1/p' demos/film.sh)}"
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
  ' "demos/clips/$clip/clip.json" "$work/vars.json" ${vars[@]+"${vars[@]}"}

  # PNG frames at the WebP's rate, from the footage only; source video frames
  # are extracted as PNG (the default can be JPEG).
  npx --yes "hyperframes@$hyperframes" render "$project" --variables-file "$work/vars.json" \
    --format png-sequence --fps "$fps" --start "$start" --end "$end" \
    --video-frame-format png --output "$work/png" --quiet > "$work/render.log" 2>&1 \
    || { cat "$work/render.log" >&2; die "rendering $clip for the WebP failed"; }

  ffmpeg -v error -y -framerate "$fps" -i "$work/png/frame_%06d.png" \
    -vf "$scale" "$work/frames/f%06d.png" \
    || die "scaling the frames of $clip failed"
  rm -rf "$work/png"
fi

# File options first, then per-frame options, then the frames in order.
case "$WEBP_MODE" in
  near)
    file_opts=(-near_lossless "$WEBP_NEAR" -kmax "$WEBP_KMAX")
    frame_opts=(-d "$frame_ms" -lossless -m "$WEBP_METHOD")
    ;;
  lossless)
    file_opts=(-kmax "$WEBP_KMAX")
    frame_opts=(-d "$frame_ms" -lossless -m "$WEBP_METHOD")
    ;;
  lossy)
    # -exact: do not alter the colour of pixels VP8 would drop anyway.
    file_opts=(-sharp_yuv -kmax "$WEBP_KMAX")
    frame_opts=(-d "$frame_ms" -lossy -q "$WEBP_Q" -m "$WEBP_METHOD" -exact)
    ;;
  mixed)
    file_opts=(-mixed -sharp_yuv -kmax "$WEBP_KMAX")
    frame_opts=(-d "$frame_ms" -q "$WEBP_Q" -m "$WEBP_METHOD" -exact)
    ;;
esac

img2webp -loop 0 "${file_opts[@]}" "${frame_opts[@]}" \
  "$work"/frames/f*.png -o "$out" > /dev/null 2>&1 \
  || die "encoding $out failed"

bytes="$(wc -c < "$out" | tr -d ' ')"
echo "==> $out ($((bytes / 1024)) KiB, ${length}s, ${width}px at ${fps} fps, $WEBP_MODE)"
