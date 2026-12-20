#!/usr/bin/env bash
# Shared helpers for trip-recaps. Sourced by recap.sh and yearly.sh.
# Do not execute directly.

log()  { printf '  %s\n' "$*"; }
warn() { printf 'WARN: %s\n' "$*" >&2; }
die()  { printf 'ERROR: %s\n' "$*" >&2; exit 1; }

need_deps() {
  command -v ffmpeg  >/dev/null 2>&1 || die "ffmpeg not found. On NixOS: nix-shell -p ffmpeg_7-full"
  command -v ffprobe >/dev/null 2>&1 || die "ffprobe not found (part of ffmpeg)"
  command -v awk     >/dev/null 2>&1 || die "awk not found"
}

# find_font: print a usable bold font file path, or return 1
find_font() {
  local f
  if command -v fc-match >/dev/null 2>&1; then
    f="$(fc-match -f '%{file}' 'sans:bold' 2>/dev/null || true)"
    if [ -n "$f" ] && [ -f "$f" ]; then printf '%s' "$f"; return 0; fi
  fi
  for f in \
    /usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf \
    /usr/share/fonts/TTF/DejaVuSans-Bold.ttf \
    /run/current-system/sw/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf \
    /nix/var/nix/profiles/system/sw/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf; do
    if [ -f "$f" ]; then printf '%s' "$f"; return 0; fi
  done
  return 1
}

# probe_duration FILE -> prints seconds (may print nothing on failure)
probe_duration() {
  ffprobe -v error -show_entries format=duration -of default=nw=1:nk=1 "$1" 2>/dev/null
}

PHOTO_EXTS="jpg jpeg png tif tiff webp bmp heic heif"
CLIP_EXTS="mp4 mov mkv webm avi m4v 3gp 3g2 mpg mpeg mts m2ts mod ts"

# find_photos DIR / find_clips DIR -> natural-sorted (camera-name order) file list on stdout
find_photos() {
  local e
  for e in $PHOTO_EXTS; do
    find "$1" -maxdepth 1 -type f -iname "*.${e}" -print 2>/dev/null
  done | sort -V
}

find_clips() {
  local e
  for e in $CLIP_EXTS; do
    find "$1" -maxdepth 1 -type f -iname "*.${e}" -print 2>/dev/null
  done | sort -V
}

# sample_even MAX -> reads lines from stdin, keeps at most MAX evenly spread lines
sample_even() {
  awk -v max="$1" '
    { lines[++n] = $0 }
    END {
      if (max <= 0 || n <= max) { for (i = 1; i <= n; i++) print lines[i]; exit }
      step = n / max
      for (i = 1; i <= n; i += step) print lines[int(i)]
    }'
}

# prettify NAME -> "2026-portugal" becomes "2026 Portugal"
prettify() {
  printf '%s' "${1##*/}" | sed -e 's/[-_]/ /g' \
    | awk '{for (i=1;i<=NF;i++) $i=toupper(substr($i,1,1)) substr($i,2)}1'
}

# ---- segment builders (need style vars: W H FPS X264_PRESET X264_CRF and WORK set) ----

make_photo_segment() { # SRC OUT DUR — Ken Burns pan/zoom over a photo
  local src="$1" out="$2" dur="$3" frames zstep
  frames=$(awk -v d="$dur" -v fps="$FPS" 'BEGIN{f = int(d*fps); if (f < 1) f = 1; printf "%d", f}')
  zstep=$(awk -v z="$ZOOM_MAX" -v f="$frames" 'BEGIN{if (f < 1) f = 1; printf "%.6f", (z-1)/f}')
  ffmpeg -hide_banner -loglevel error -y -loop 1 -i "$src" -t "$dur" \
    -filter_complex "scale=${W}*2:${H}*2:force_original_aspect_ratio=increase,crop=${W}*2:${H}*2,zoompan=z='min(zoom+${zstep},${ZOOM_MAX})':x='iw/2-(iw/zoom/2)':y='ih/2-(ih/zoom/2)':d=1:s=${W}x${H}:fps=${FPS},format=yuv420p" \
    -an -c:v libx264 -preset "$X264_PRESET" -crf "$X264_CRF" "$out"
}

make_clip_segment() { # SRC OUT IN DUR — trimmed, scaled and letterboxed clip
  local src="$1" out="$2" in="$3" dur="$4"
  ffmpeg -hide_banner -loglevel error -y -ss "$in" -t "$dur" -i "$src" \
    -vf "fps=${FPS},scale=${W}:${H}:force_original_aspect_ratio=decrease,pad=${W}:${H}:(ow-iw)/2:(oh-ih)/2:black,setsar=1,format=yuv420p" \
    -an -c:v libx264 -preset "$X264_PRESET" -crf "$X264_CRF" "$out"
}

make_title_segment() { # TITLE OUT DUR — dark card with centered text; returns 1 if no font
  local title="$1" out="$2" dur="$3" font safe fadeout size
  font="$(find_font)" || { warn "no font found, skipping title card: $title"; return 1; }
  safe=$(printf '%s' "$title" | sed -e "s/'/’/g" -e 's/:/\\:/g' -e 's/%/\\%/g' -e 's/\\/\\\\/g')
  fadeout=$(awk -v d="$dur" 'BEGIN{v = d - 0.6; if (v < 0) v = 0; printf "%.2f", v}')
  size=$((H / 12))
  ffmpeg -hide_banner -loglevel error -y \
    -f lavfi -i "color=c=0x0e0e14:s=${W}x${H}:r=${FPS}:d=${dur}" \
    -vf "drawtext=fontfile=${font}:text='${safe}':fontcolor=white:fontsize=${size}:x=(w-text_w)/2:y=(h-text_h)/2,fade=t=in:d=0.5,fade=t=out:st=${fadeout}:d=0.6,format=yuv420p" \
    -an -c:v libx264 -preset "$X264_PRESET" -crf "$X264_CRF" "$out"
}

# finish_output LIST OUT MUSIC TOTAL — concat pass with fades and music/ silence
finish_output() {
  local list="$1" out="$2" music="$3" total="$4"
  local fo afo
  fo=$(awk -v t="$total" -v d="$FADE_OUT" 'BEGIN{v = t - d; if (v < 0) v = 0; printf "%.2f", v}')
  afo=$(awk -v t="$total" 'BEGIN{v = t - 2.5; if (v < 0) v = 0; printf "%.2f", v}')
  mkdir -p "$(dirname "$out")"
  if [ -n "$music" ]; then
    ffmpeg -hide_banner -loglevel error -y \
      -f concat -safe 0 -i "$list" \
      -stream_loop -1 -i "$music" \
      -filter_complex "[0:v]fade=t=in:d=${FADE_IN},fade=t=out:st=${fo}:d=${FADE_OUT},format=yuv420p[v];[1:a]aformat=sample_fmts=fltp:sample_rates=48000:channel_layouts=stereo,volume=0.9,afade=t=in:d=1.5,afade=t=out:st=${afo}:d=2.5[a]" \
      -map "[v]" -map "[a]" -t "$total" \
      -c:v libx264 -preset medium -crf "$FINAL_CRF" -c:a aac -b:a 192k \
      -movflags +faststart "$out"
  else
    ffmpeg -hide_banner -loglevel error -y \
      -f concat -safe 0 -i "$list" \
      -f lavfi -i "anullsrc=r=48000:cl=stereo" \
      -filter_complex "[0:v]fade=t=in:d=${FADE_IN},fade=t=out:st=${fo}:d=${FADE_OUT},format=yuv420p[v]" \
      -map "[v]" -map 1:a -t "$total" \
      -c:v libx264 -preset medium -crf "$FINAL_CRF" -c:a aac -b:a 128k \
      -movflags +faststart "$out"
  fi
}
