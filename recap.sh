#!/usr/bin/env bash
# recap.sh — build a quick recap video of one trip folder (photos + clips).
#
# Usage:
#   recap.sh [options] TRIP_DIR
#
# Options:
#   -s STYLE   edit style: montage (default) | chronicle | slideshow, or a
#              styles/<name>.conf of your own
#   -t TITLE   title card text (default: trip folder name, prettified)
#   -m MUSIC   audio file to use as soundtrack (loops; silence if omitted)
#   -o OUT     output file (default: TRIP_DIR/<name>-recap.mp4)
#   --dry-run  print the edit plan, do not encode (no ffmpeg needed)
#
# A <trip>-manifest.tsv is written next to the output; yearly.sh uses it to cut
# the highlights of each trip into the year compilation.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib/segments.sh
. "$SCRIPT_DIR/lib/segments.sh"

STYLE="montage" MUSIC="" TITLE="" OUT="" DRY_RUN=0

usage() { sed -n '2,20p' "$0" | sed 's/^# \{0,1\}//'; exit "${1:-0}"; }

# --dry-run (getopts has no long options)
ARGS=()
for a in "$@"; do
  if [ "$a" = "--dry-run" ]; then DRY_RUN=1; else ARGS+=("$a"); fi
done
set -- ${ARGS[@]+"${ARGS[@]}"}

while getopts ":s:t:m:o:h" opt; do
  case "$opt" in
    s) STYLE="$OPTARG" ;;
    t) TITLE="$OPTARG" ;;
    m) MUSIC="$OPTARG" ;;
    o) OUT="$OPTARG" ;;
    h) usage 0 ;;
    :) usage "missing argument for -$OPTARG" 1 ;;
    \?) usage "unknown option -$OPTARG" 1 ;;
  esac
done
shift $((OPTIND - 1))

[ $# -eq 1 ] || usage "exactly one TRIP_DIR expected" 1
TRIP_DIR="${1%/}"
[ -d "$TRIP_DIR" ] || die "not a directory: $TRIP_DIR"

STYLE_FILE="$SCRIPT_DIR/styles/$STYLE.conf"
[ -f "$STYLE_FILE" ] || die "unknown style '$STYLE' (no file $STYLE_FILE)"
. "$STYLE_FILE"

[ -n "$TITLE" ] || TITLE="$(prettify "$(basename "$TRIP_DIR")")"
[ -n "$OUT" ]   || OUT="$TRIP_DIR/$(basename "$TRIP_DIR")-recap.mp4"
MANIFEST="$(dirname "$OUT")/$(basename "${OUT%.mp4}")-manifest.tsv"

# ---- collect media ----
mapfile -t PHOTOS < <(find_photos "$TRIP_DIR")
mapfile -t CLIPS  < <(find_clips "$TRIP_DIR")
[ "${#PHOTOS[@]}" -gt 0 ] || [ "${#CLIPS[@]}" -gt 0 ] || die "no photos or clips found in $TRIP_DIR"

if [ "${#PHOTOS[@]}" -gt "$PHOTO_MAX" ]; then
  log "sampling ${#PHOTOS[@]} photos down to $PHOTO_MAX"
  mapfile -t PHOTOS < <(printf '%s\n' "${PHOTOS[@]}" | sample_even "$PHOTO_MAX")
fi
if [ "${#CLIPS[@]}" -gt "$CLIP_MAX" ]; then
  log "sampling ${#CLIPS[@]} clips down to $CLIP_MAX"
  mapfile -t CLIPS < <(printf '%s\n' "${CLIPS[@]}" | sample_even "$CLIP_MAX")
fi

# ---- build the plan: interleave photos and clips proportionally ----
declare -a P_KIND=() P_SRC=() P_IN=() P_DUR=()
add_photo() { P_KIND+=(photo); P_SRC+=("$1"); P_IN+=(0); P_DUR+=("$PHOTO_SEC"); }
add_clip()  { P_KIND+=(clip);  P_SRC+=("$1"); P_IN+=(0); P_DUR+=("$2"); }

# keep only clips with a usable duration
CLIPS_U=(); CLIP_D=()
for f in "${CLIPS[@]}"; do
  d="$(probe_duration "$f" || true)"
  [ -n "$d" ] || d="$CLIP_SEC"
  d=$(awk -v a="$d" -v b="$CLIP_SEC" 'BEGIN{print (a < b) ? a : b}')
  if awk -v d="$d" 'BEGIN{exit !(d >= 0.5)}'; then
    CLIPS_U+=("$f"); CLIP_D+=("$d")
  else
    warn "skipping very short clip: $f"
  fi
done

# decide next item: photo while photo progress <= clip progress
np=${#PHOTOS[@]} nc=${#CLIPS_U[@]} p=0 c=0
while [ "$p" -lt "$np" ] || [ "$c" -lt "$nc" ]; do
  if [ "$p" -lt "$np" ] && { [ "$c" -ge "$nc" ] || [ "$(awk -v a="$p" -v b="$np" -v x="$c" -v y="$nc" 'BEGIN{print (a/b <= x/y) ? 1 : 0}')" = 1 ]; }; then
    add_photo "${PHOTOS[$((p++))]}"
  else
    add_clip "${CLIPS_U[$((c))]}" "${CLIP_D[$((c))]}"; c=$((c + 1))
  fi
done

[ "${#P_KIND[@]}" -gt 0 ] || die "nothing usable to edit (clips all too short?)"

# ---- pick highlight segments (prefer clips, spread through the trip) ----
declare -a CAND=()
for i in "${!P_KIND[@]}"; do [ "${P_KIND[$i]}" = clip ] && CAND+=("$i"); done
[ "${#CAND[@]}" -gt 0 ] || { for i in "${!P_KIND[@]}"; do CAND+=("$i"); done; }
declare -A HL=()
want=$HIGHLIGHTS
[ "${#CAND[@]}" -lt "$want" ] && want="${#CAND[@]}"
for k in $(seq 0 $((want - 1))); do
  HL[${CAND[$(awk -v k="$k" -v w="$want" -v n="${#CAND[@]}" 'BEGIN{printf "%d", int((k + 0.5) * n / w)}')]}]=1
done

TOTAL=$(awk -v t="$TITLE_SEC" 'BEGIN{printf "%.2f", t}')
for i in "${!P_DUR[@]}"; do
  TOTAL=$(awk -v a="$TOTAL" -v b="${P_DUR[$i]}" 'BEGIN{printf "%.2f", a + b}')
done

# ---- plan report ----
echo "Trip      : $(basename "$TRIP_DIR")"
echo "Style     : $STYLE (${#P_KIND[@]} segments, $(awk -v t="$TOTAL" 'BEGIN{printf "%.0f", t}')s)"
echo "Title     : $TITLE"
echo "Output    : $OUT"
printf '%-8s %-8s %-8s %s\n' TYPE IN DUR FILE
for i in "${!P_KIND[@]}"; do
  printf '%-8s %-8s %-8s %s %s\n' "${P_KIND[$i]}" "${P_IN[$i]}" "${P_DUR[$i]}" \
    "$([ -n "${HL[$i]:-}" ] && echo '*' || echo ' ')" "${P_SRC[$i]}"
done
echo "(*) = highlighted in the yearly compilation"

if [ "$DRY_RUN" = 1 ]; then
  echo "dry run, nothing encoded"
  exit 0
fi

# ---- encode ----
need_deps
[ -n "$MUSIC" ] && { [ -f "$MUSIC" ] || die "music file not found: $MUSIC"; }

WORK="$(mktemp -d "${TMPDIR:-/tmp}/trip-recap.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT
mkdir -p "$WORK/src" "$WORK/segments"

N=0
if [ "${TITLE_CARD:-1}" = 1 ]; then
  N=$((N + 1))
  if make_title_segment "$TITLE" "$WORK/segments/$(printf '%04d' "$N")-card.mp4" "$TITLE_SEC"; then
    :
  else
    rm -f "$WORK/segments/$(printf '%04d' "$N")-card.mp4"
    N=$((N - 1))
  fi
fi

for i in "${!P_KIND[@]}"; do
  src="${P_SRC[$i]}" ext="${src##*.}"
  N=$((N + 1))
  seg="$WORK/segments/$(printf '%04d' "$N").mp4"
  ln -sf "$(realpath -- "$src")" "$WORK/src/$(printf '%04d' "$N").$ext"
  if [ "${P_KIND[$i]}" = photo ]; then
    if ! make_photo_segment "$WORK/src/$(printf '%04d' "$N").$ext" "$seg" "${P_DUR[$i]}"; then
      rm -f "$seg"; N=$((N - 1)); warn "skipping unreadable photo: $src"
    fi
  else
    if ! make_clip_segment "$WORK/src/$(printf '%04d' "$N").$ext" "$seg" "${P_IN[$i]}" "${P_DUR[$i]}"; then
      rm -f "$seg"; N=$((N - 1)); warn "skipping unreadable clip: $src"
    fi
  fi
done

LIST="$WORK/list.txt"; : > "$LIST"
for f in "$WORK/segments/"*.mp4; do
  [ -e "$f" ] && printf "file '%s'\n" "$f" >> "$LIST"
done
[ -s "$LIST" ] || die "nothing encoded (all media unreadable?)"

echo "encoding final video..."
finish_output "$LIST" "$OUT" "$MUSIC" "$TOTAL"
[ -n "$MUSIC" ] && log "soundtrack: $MUSIC"

# ---- manifest for yearly.sh ----
{
  printf '#trip-path\t%s\n' "$TRIP_DIR"
  printf '#output\t%s\n' "$OUT"
  printf '#title\t%s\n' "$TITLE"
  for i in "${!P_KIND[@]}"; do
    printf '%s\t%s\t%s\t%s\t%s\n' \
      "$([ -n "${HL[$i]:-}" ] && echo highlight || echo segment)" \
      "${P_KIND[$i]}" "${P_SRC[$i]}" "${P_IN[$i]}" "${P_DUR[$i]}"
  done
} > "$MANIFEST"

echo "done: $OUT"
echo "manifest: $MANIFEST"
