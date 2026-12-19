#!/usr/bin/env bash
# Encode a rendered demo master for streaming on the web.
#
#   demos/web.sh [--all | <clip>...]
#
# Reads  target/demos/<clip>.mp4 (the master: demos/film.sh <clip>)
# Writes target/demos/web/<clip>/
#          <clip>.av1.mp4    AV1, for browsers that decode it (listed first)
#          <clip>.h264.mp4   H.264 High, plays everywhere (the fallback)
#          <clip>.jpg        poster: the first frame of the footage (after the title card)
#          web.json          sizes, duration, codec strings, the footage range, the
#                            captions and the master's hash
#
# Both videos are faststart MP4s (the index first, so playback starts before
# the download ends) with a keyframe every 2 s (quick seeking), no audio.
#
# Environment:
#   H264_CRF    libx264 CRF (default 23)
#   AV1_CRF     libsvtav1 CRF (default 35)
#   AV1_PRESET  libsvtav1 preset, lower is slower and smaller (default 4)
set -euo pipefail

H264_CRF="${H264_CRF:-23}"
AV1_CRF="${AV1_CRF:-35}"
AV1_PRESET="${AV1_PRESET:-4}"

cd "$(git rev-parse --show-toplevel)"
DEMOS_OUT="target/demos"

usage() {
  echo "usage: demos/web.sh [--all | <clip>...]" >&2
}

die() {
  echo "web.sh: $*" >&2
  exit 1
}

sha256() {
  if command -v sha256sum > /dev/null 2>&1; then
    sha256sum "$1" | cut -d' ' -f1
  else
    shasum -a 256 "$1" | cut -d' ' -f1
  fi
}

all=0
clips=()
for arg in "$@"; do
  case "$arg" in
    --all) all=1 ;;
    -h | --help)
      sed -n '2,19p' "$0" | sed 's/^# \{0,1\}//'
      exit 0
      ;;
    -*)
      echo "web.sh: unknown option $arg" >&2
      usage
      exit 2
      ;;
    *) clips+=("$arg") ;;
  esac
done

if [ "$all" = 1 ]; then
  [ "${#clips[@]}" -eq 0 ] || { usage; exit 2; }
  # Every clip that has a master.
  for dir in demos/clips/*/; do
    clip="$(basename "$dir")"
    [ -f "$DEMOS_OUT/$clip.mp4" ] && clips+=("$clip")
  done
  [ "${#clips[@]}" -gt 0 ] || die "no masters in $DEMOS_OUT: run demos/film.sh first"
fi
[ "${#clips[@]}" -gt 0 ] || { usage; exit 2; }

command -v ffmpeg > /dev/null 2>&1 || die "ffmpeg is required (brew install ffmpeg)"
command -v ffprobe > /dev/null 2>&1 || die "ffprobe is required (it comes with ffmpeg)"
command -v jq > /dev/null 2>&1 || die "jq is required (brew install jq)"
encoders="$(ffmpeg -hide_banner -encoders 2> /dev/null)"
grep -q libx264 <<< "$encoders" || die "ffmpeg has no libx264 (brew install ffmpeg)"
grep -q libsvtav1 <<< "$encoders" || die "ffmpeg has no libsvtav1 (brew install ffmpeg)"

for clip in "${clips[@]}"; do
  [ -f "$DEMOS_OUT/$clip.mp4" ] || die "no $DEMOS_OUT/$clip.mp4: run demos/film.sh $clip first"
done

# The RFC 6381 codec string of the first video stream, for <source type="...">.
codec_string() {
  local info codec profile level
  info="$(ffprobe -v error -select_streams v:0 -show_entries stream=codec_name,profile,level -of json "$1")"
  codec="$(jq -r '.streams[0].codec_name' <<< "$info")"
  profile="$(jq -r '.streams[0].profile' <<< "$info")"
  level="$(jq -r '.streams[0].level' <<< "$info")"
  case "$codec" in
    h264)
      case "$profile" in
        High) printf 'avc1.6400%02X' "$level" ;;
        Main) printf 'avc1.4D00%02X' "$level" ;;
        *) die "$1: unexpected H.264 profile $profile" ;;
      esac
      ;;
    av1)
      # Main profile, Main tier, 8-bit (yuv420p).
      [ "$profile" = Main ] || die "$1: unexpected AV1 profile $profile"
      printf 'av01.0.%02dM.08' "$level"
      ;;
    *) die "$1: unexpected codec $codec" ;;
  esac
}

# The cards that frame every master (held frames when a card is switched off),
# from demos/build.mjs: the footage is what lies between them.
const_of() {
  sed -n "s/^export const $1 = \([0-9.]*\);.*/\1/p" demos/build.mjs
}
TITLE_S="$(const_of TITLE_S)"
END_S="$(const_of END_S)"
[ -n "$TITLE_S" ] && [ -n "$END_S" ] || die "could not read TITLE_S and END_S from demos/build.mjs"
FILM_BASE="${QMT_FILM_OUT:-target/film}"

for clip in "${clips[@]}"; do
  master="$DEMOS_OUT/$clip.mp4"
  out="$DEMOS_OUT/web/$clip"
  mkdir -p "$out"
  echo "==> $clip"

  rate="$(ffprobe -v error -select_streams v:0 -show_entries stream=r_frame_rate -of csv=p=0 "$master")"
  gop="$(awk -F/ '{ d = ($2 == "" ? 1 : $2); printf "%d", 2 * $1 / d + 0.5 }' <<< "$rate")"

  ffmpeg -v error -y -i "$master" -an \
    -c:v libx264 -preset slow -crf "$H264_CRF" -profile:v high -level:v 4.1 -pix_fmt yuv420p \
    -g "$gop" -movflags +faststart \
    "$out/$clip.h264.mp4" || die "H.264 encode of $clip failed"

  # SVT_LOG=2: warnings and errors, without SVT-AV1's configuration banner.
  SVT_LOG=2 ffmpeg -v error -y -i "$master" -an \
    -c:v libsvtav1 -preset "$AV1_PRESET" -crf "$AV1_CRF" -pix_fmt yuv420p -svtav1-params tune=0 \
    -g "$gop" -movflags +faststart \
    "$out/$clip.av1.mp4" || die "AV1 encode of $clip failed"

  # The poster is the first frame of the footage, not the title card: pages
  # play the footage alone, and the poster is what they show before it.
  ffmpeg -v error -y -ss "$TITLE_S" -i "$master" -frames:v 1 -q:v 3 "$out/$clip.jpg" \
    || die "poster of $clip failed"

  # Captions of the scene, on the master's timeline (the footage starts after
  # the title card). A clip filmed without them has none.
  captions='[]'
  if [ -f "$FILM_BASE/$clip/$clip.film.json" ]; then
    captions="$(jq -c --argjson t "$TITLE_S" \
      '[(.captions // [])[] | { text, from: ((.from + $t) * 100 | round / 100), to: ((.to + $t) * 100 | round / 100) }]' \
      "$FILM_BASE/$clip/$clip.film.json")" || die "reading the captions of $clip failed"
  fi

  probe="$(ffprobe -v error -select_streams v:0 -show_entries stream=width,height -show_entries format=duration -of json "$out/$clip.h264.mp4")"
  jq -n \
    --arg clip "$clip" \
    --argjson probe "$probe" \
    --arg master_sha256 "$(sha256 "$master")" \
    --argjson title_s "$TITLE_S" --argjson end_s "$END_S" \
    --argjson captions "$captions" \
    --arg h264_type "video/mp4; codecs=\"$(codec_string "$out/$clip.h264.mp4")\"" \
    --arg av1_type "video/mp4; codecs=\"$(codec_string "$out/$clip.av1.mp4")\"" \
    '{
      clip: $clip,
      master_sha256: $master_sha256,
      width: $probe.streams[0].width,
      height: $probe.streams[0].height,
      duration: ($probe.format.duration | tonumber),
      footage: { start: $title_s, end: ((($probe.format.duration | tonumber) - $end_s) * 1000 | round / 1000) },
      captions: $captions,
      files: {
        av1: { file: "\($clip).av1.mp4", type: $av1_type },
        h264: { file: "\($clip).h264.mp4", type: $h264_type },
        poster: { file: "\($clip).jpg", type: "image/jpeg" }
      }
    }' > "$out/web.json"

  for kind in av1 h264 poster; do
    file="$(jq -r ".files.$kind.file" "$out/web.json")"
    bytes="$(wc -c < "$out/$file" | tr -d ' ')"
    echo "    $file ($((bytes / 1024)) KiB)"
  done
done
