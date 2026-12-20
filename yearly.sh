#!/usr/bin/env bash
# yearly.sh — cut the highlights of every trip recap into one year compilation.
#
# Usage:
#   yearly.sh [options] DIR [DIR...]
#
# DIR is either a trips root folder (searched recursively for
# *-manifest.tsv, e.g. an NFS-mounted /media/trips) or a manifest file itself.
#
# Options:
#   -y YEAR    year title card text (e.g. 2026); no year card if omitted
#   -H COUNT   highlights per trip (default 3)
#   -m MUSIC   soundtrack (loops; silence if omitted)
#   -o OUT     output file (default: YEAR-recap.mp4 or yearly-recap.mp4)
#   -s STYLE   style profile (default montage)
#   --dry-run  print the plan, do not encode
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib/segments.sh
. "$SCRIPT_DIR/lib/segments.sh"

STYLE="montage" MUSIC="" YEAR="" OUT="" HL_COUNT=3 DRY_RUN=0

usage() { sed -n '2,17p' "$0" | sed 's/^# \{0,1\}//'; exit "${1:-0}"; }

ARGS=()
for a in "$@"; do
  if [ "$a" = "--dry-run" ]; then DRY_RUN=1; else ARGS+=("$a"); fi
done
set -- ${ARGS[@]+"${ARGS[@]}"}

while getopts ":y:H:m:o:s:h" opt; do
  case "$opt" in
    y) YEAR="$OPTARG" ;;
    H) HL_COUNT="$OPTARG" ;;
    m) MUSIC="$OPTARG" ;;
    o) OUT="$OPTARG" ;;
    s) STYLE="$OPTARG" ;;
    h) usage 0 ;;
    :) usage "missing argument for -$OPTARG" 1 ;;
    \?) usage "unknown option -$OPTARG" 1 ;;
  esac
done
shift $((OPTIND - 1))
[ $# -ge 1 ] || usage "at least one directory expected" 1

STYLE_FILE="$SCRIPT_DIR/styles/$STYLE.conf"
[ -f "$STYLE_FILE" ] || die "unknown style '$STYLE'"
. "$STYLE_FILE"

if [ -n "$OUT" ]; then :; elif [ -n "$YEAR" ]; then OUT="$YEAR-recap.mp4"; else OUT="yearly-recap.mp4"; fi

# ---- gather manifests ----
MANIFESTS=()
for d in "$@"; do
  if [ -f "$d" ]; then
    MANIFESTS+=("$d")
  elif [ -d "$d" ]; then
    while IFS= read -r m; do MANIFESTS+=("$m"); done \
      < <(find "$d" -type f -name '*-manifest.tsv' | LC_ALL=C sort)
  else
    die "not a file or directory: $d"
  fi
done
[ "${#MANIFESTS[@]}" -gt 0 ] || die "no *-manifest.tsv found (run recap.sh on your trips first)"
mapfile -t MANIFESTS < <(printf '%s\n' "${MANIFESTS[@]}" | LC_ALL=C sort -u)

# ---- parse manifests ----
T_PATH=(); T_TITLE=()
H_KIND=(); H_SRC=(); H_IN=(); H_DUR=(); H_TRIP=()

for m in "${MANIFESTS[@]}"; do
  trip_path=""; trip_title=""; hl_seen=0
  while IFS=$'\t' read -r f1 f2 f3 f4 f5; do
    case "$f1" in
      '#trip-path') trip_path="$f2" ;;
      '#title')     trip_title="$f2" ;;
      highlight)
        [ "$hl_seen" -lt "$HL_COUNT" ] || continue
        H_KIND+=("$f2"); H_SRC+=("$f3"); H_IN+=("$f4"); H_DUR+=("$f5")
        H_TRIP+=("${#T_TITLE[@]}")
        hl_seen=$((hl_seen + 1))
        ;;
    esac
  done < "$m"
  T_PATH+=("$trip_path")
  T_TITLE+=("${trip_title:-$(prettify "$(dirname "$m")")}")
done

# ---- plan report ----
echo "Yearly compilation"
[ -n "$YEAR" ] && echo "Year      : $YEAR"
echo "Trips     : ${#T_TITLE[@]}"
echo "Style     : $STYLE, $HL_COUNT highlights per trip"
echo "Output    : $OUT"
for i in "${!T_TITLE[@]}"; do
  printf '  %s\n' "${T_TITLE[$i]}"
  for j in "${!H_TRIP[@]}"; do
    [ "${H_TRIP[$j]}" = "$i" ] && printf '      %-6s %-7s %s\n' "${H_KIND[$j]}" "${H_DUR[$j]}s" "${H_SRC[$j]##*/}"
  done
done

if [ "$DRY_RUN" = 1 ]; then
  echo "dry run, nothing encoded"
  exit 0
fi

# ---- encode ----
need_deps
[ -n "$MUSIC" ] && { [ -f "$MUSIC" ] || die "music file not found: $MUSIC"; }

WORK="$(mktemp -d "${TMPDIR:-/tmp}/yearly-recap.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT
mkdir -p "$WORK/src" "$WORK/segments"

TOTAL=0
N=0
emit_card() { # TEXT
  N=$((N + 1))
  if make_title_segment "$1" "$WORK/segments/$(printf '%04d' "$N")-card.mp4" "$TITLE_SEC"; then
    TOTAL=$(awk -v a="$TOTAL" -v b="$TITLE_SEC" 'BEGIN{printf "%.2f", a + b}')
  else
    rm -f "$WORK/segments/$(printf '%04d' "$N")-card.mp4"; N=$((N - 1))
  fi
}

[ -n "$YEAR" ] && emit_card "$YEAR"

for j in "${!H_SRC[@]}"; do
  trip="${T_PATH[${H_TRIP[$j]}]}"
  case "${H_SRC[$j]}" in
    /*) abs="${H_SRC[$j]}" ;;
    *)  abs="$trip/${H_SRC[$j]}" ;;
  esac
  if [ ! -f "$abs" ]; then
    warn "source gone, skipping: $abs"
    continue
  fi
  # first highlight of a trip gets its trip title card
  if [ "$j" -eq 0 ] || [ "${H_TRIP[$((j - 1))]}" != "${H_TRIP[$j]}" ]; then
    emit_card "${T_TITLE[${H_TRIP[$j]}]}"
  fi
  in="${H_IN[$j]}"
  [ "${H_KIND[$j]}" = photo ] && in="0"
  ext="${abs##*.}"
  N=$((N + 1))
  seg="$WORK/segments/$(printf '%04d' "$N").mp4"
  ln -sf "$(realpath -- "$abs")" "$WORK/src/$(printf '%04d' "$N").$ext"
  if [ "${H_KIND[$j]}" = photo ]; then
    ok=$(make_photo_segment "$WORK/src/$(printf '%04d' "$N").$ext" "$seg" "${H_DUR[$j]}" && echo 1 || echo 0)
  else
    ok=$(make_clip_segment "$WORK/src/$(printf '%04d' "$N").$ext" "$seg" "$in" "${H_DUR[$j]}" && echo 1 || echo 0)
  fi
  if [ "$ok" = 1 ]; then
    TOTAL=$(awk -v a="$TOTAL" -v b="${H_DUR[$j]}" 'BEGIN{printf "%.2f", a + b}')
  else
    rm -f "$seg"; N=$((N - 1)); warn "skipping unreadable media: $abs"
  fi
done

LIST="$WORK/list.txt"; : > "$LIST"
for f in "$WORK/segments/"*.mp4; do
  [ -e "$f" ] && printf "file '%s'\n" "$f" >> "$LIST"
done
[ -s "$LIST" ] || die "nothing encoded (sources gone or unreadable?)"

echo "encoding final video..."
finish_output "$LIST" "$OUT" "$MUSIC" "$TOTAL"
echo "done: $OUT"
