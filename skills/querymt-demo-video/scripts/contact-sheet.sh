#!/usr/bin/env bash
# Grab frames of a rendered demo video at the given video times (seconds,
# title card included) and tile them into one image, two per row.
#
#   skills/querymt-demo-video/scripts/contact-sheet.sh <clip> <t> [<t>...]
#
# Writes target/demos/check/<clip>-sheet.png and prints its path. Run from the
# repository root.
set -euo pipefail

[ "$#" -ge 2 ] || {
  echo "usage: contact-sheet.sh <clip> <t> [<t>...]" >&2
  exit 2
}
clip="$1"
shift
video="target/demos/$clip.mp4"
[ -f "$video" ] || {
  echo "no $video: render it first (demos/film.sh $clip)" >&2
  exit 1
}
dir="target/demos/check/$clip"
rm -rf "$dir"
mkdir -p "$dir"

inputs=()
i=0
for t in "$@"; do
  frame="$dir/$(printf '%02d' "$i").png"
  # Label each frame with its time, so the sheet reads on its own (needs an
  # ffmpeg with drawtext; without it the frames are unlabelled, in order).
  ffmpeg -v error -y -ss "$t" -i "$video" -frames:v 1 \
    -vf "scale=640:-1,drawtext=text='${t}s':x=10:y=10:fontsize=22:fontcolor=white:box=1:boxcolor=black@0.6:boxborderw=6" \
    "$frame" 2> /dev/null \
    || ffmpeg -v error -y -ss "$t" -i "$video" -frames:v 1 -vf scale=640:-1 "$frame"
  inputs+=(-i "$frame")
  i=$((i + 1))
done
# Pad to an even count with a black frame.
if [ $((i % 2)) -eq 1 ]; then
  ffmpeg -v error -y -f lavfi -i color=black:s=640x360 -frames:v 1 "$dir/pad.png"
  inputs+=(-i "$dir/pad.png")
  i=$((i + 1))
fi

sheet="target/demos/check/$clip-sheet.png"
if [ "$i" -eq 2 ]; then
  ffmpeg -v error -y "${inputs[@]}" -filter_complex "[0][1]hstack" "$sheet"
else
  filter=""
  rows=""
  for ((r = 0; r < i / 2; r++)); do
    filter+="[$((2 * r))][$((2 * r + 1))]hstack[r$r];"
    rows+="[r$r]"
  done
  filter+="${rows}vstack=inputs=$((i / 2))"
  ffmpeg -v error -y "${inputs[@]}" -filter_complex "$filter" "$sheet"
fi
echo "$sheet"
