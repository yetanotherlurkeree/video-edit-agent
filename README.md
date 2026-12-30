# video-edit-agent

Two ways to turn holiday photos and clips into recap videos:

1. **`videorecap`** (Rust, in `src/`) — smart, beat-matched compilations with
   on-device analysis and an optional TUI. No AI model or API key required.
2. **`recap.sh` / `yearly.sh`** (bash, original) — simpler ffmpeg pipelines for
   trip recaps and a yearly "best of" (see bottom of this README).

---

## videorecap (Rust)

`videorecap` selects the most interesting moments from a directory (or a list)
of photos and clips, cuts them to the beat of your music, and renders one MP4
of typically 2–5 minutes. Everything runs locally on the CPU; it is designed
to stay usable on slow machines.

### What makes the edit "smart" (no model needed)

- Large collections are uniformly presampled to at most 512 clips **before**
  ffprobe. A quick scan compares two small frames per clip (20% and 80%), then
  only the best 64 clips receive the full 128×96 @ 8 fps proxy and mono 8 kHz
  audio analysis. `ANALYSIS_SCAN_LIMIT` and `ANALYSIS_CLIP_LIMIT` control both
  stages; `0` makes either stage exhaustive. Presampling is a heuristic and can
  miss a highlight outside the sample, so raise the limits or use `0` when
  exhaustive quality is more important than speed.
- Full analysis computes per-frame **motion**, **sharpness** (Laplacian energy),
  **exposure**, a 64-bit perceptual hash, and per-window **audio energy**.
  Candidate windows are scored from these signals; the best non-overlapping
  windows become the highlights. Static windows and extreme-motion windows are
  excluded, excessive motion is penalized, and windows with calmer cut edges
  score better.
- Similar photos and clip windows are filtered with the perceptual hash before
  selection, including duplicates across photos and clips. The default maximum
  Hamming distance is 6; set `SIMILARITY_THRESHOLD=0` to disable this filter.
- Montage sequencing avoids clip–photo–clip by removing the middle photo and
  targets 55% clips / 45% photos before other constraints are applied.
- Every source clip is used at most once. If unique media cannot fill the
  target, the video ends early instead of extending or repeating footage.
  Unused unique clips form a reserve bank for the pre-render review.
- Photos are scored on sharpness and exposure, so blurry or black frames sink
  to the bottom. Landscape photos receive a 0.35 score bonus, while portrait
  and square photos remain eligible. Display rotation metadata (90°/270°) is
  respected, and black proxy-padding is excluded from sharpness measurement.
- People detection and people counting are not performed.
- **Beat detection**: onset-strength autocorrelation estimates BPM and phase
  of the soundtrack. Segment durations are quantized to whole beats and the
  music is seeked to the first beat, so every cut lands on the beat.
- Styles control pacing and ordering: `montage` (fast, score-ordered by
  default), `chronicle` (slower, chronological), `slideshow` (photo-forward).
  Montage can instead use `--chronological`, which sorts photos and clips
  together by natural path order and then by clip in-point.

### Install

Requirements: Rust ≥ 1.88 (required by `ratatui 0.30`) and `ffmpeg`/`ffprobe` on PATH.
A font (DejaVu) is only needed for title cards.

**NixOS / Nix**

```console
$ nix build          # builds and wraps ffmpeg + fonts into the package
$ ./result/bin/videorecap --help
$ nix develop        # shell with cargo, rustc, ffmpeg, fonts
```

**Alpine Linux** (musl, static by default)

```console
# apk add build-base cargo rust ffmpeg font-dejavu
$ cargo build --release
# install -Dm755 target/release/videorecap /usr/local/bin/videorecap
```

**Debian/Ubuntu, Fedora, Arch, other distros**

```console
# install cargo/rustc (≥ 1.88, use rustup if your distro is older) + ffmpeg
$ cargo build --release
$ install -Dm755 target/release/videorecap ~/.local/bin/videorecap
```

For a portable static binary on glibc distros:
`cargo build --release --target x86_64-unknown-linux-musl`.

### Usage

```console
# interactive terminal UI: pick files, music, style, duration, output
$ videorecap --tui ~/media/trips

# plan only — shows scores, chosen highlights and cut points, no encoding
$ videorecap --dry-run -m ~/music/summer.flac ~/media/trips/2026-portugal

# render a beat-matched recap (default style: montage; FLAC needs no conversion)
$ videorecap -m ~/music/summer.flac -t "Portugal 2026" ~/media/trips/2026-portugal

# concatenate two soundtracks and use their total length as the target
$ videorecap --duration-music -m ~/music/one.flac -m ~/music/two.mp3 -t "Portugal" ~/media/trips

# read-only input with an explicit writable output location
$ videorecap -o /writable/output/portugal.mp4 -m ~/music/summer.flac /readonly/trips/portugal

# combine photos and videos from separate folders
$ videorecap -m ~/music/summer.flac ~/media/photos ~/media/gopro/videos

# target duration and style
$ videorecap -s chronicle -d 240 -m ~/music/best-of.mp3 ~/media/trips

# montage with one chronological sequence across both photos and clips
$ videorecap --chronological -m ~/music/summer.flac ~/media/trips

# inspect the detected beat grid of a song
$ videorecap beats ~/music/summer.mp3

# list built-in styles
$ videorecap styles
```

Inputs may be directories (searched recursively) and/or individual files, in
any mix. Pass multiple inputs as separate arguments, for example
`videorecap ~/media/photos ~/media/videos`, to combine media from different
locations. Duplicate files are included only once. Default output is written in
the **current working directory** as `./<YYYYMMDD>-<Title>-<Style>-vN.mp4`, using
the UTC date. The title comes from `--title`, the input directory, or `recap`;
the style comes from the selected style. `N` starts at `v1` and increases past
the highest existing version in that directory. An explicit `-o` keeps its custom
filename. Output is never written inside the input directory by default, so
read-only inputs are supported. Output is **always 1920×1080 H.264 + AAC in an
`.mp4` container** with `+faststart`. Other output resolutions and container
extensions are rejected, and the encoded file is verified with ffprobe. Before a
non-dry-run render, the destination is checked for writability **before media
probing or encoding starts**. The check preserves existing files and removes its
temporary write probe afterwards.

### TUI: browsers, scan cancellation, and progress

Start the interface with `videorecap --tui`.

- Press **F2** on the input screen to browse for media. Use **Up/Down** to move,
  **Enter** to open a directory or add a file, **A** to add the current directory,
  and **Esc** to return. Reopen the browser to add more locations.
- On the options screen, select **Output** and press **F2** to browse for an
  output directory. **Enter** opens a directory and **A** selects it. Automatic
  mode applies the dated title/style/version filename; typing a custom output
  path disables automatic naming.
- On the music screen, press **F2** to browse for audio. **Enter** adds typed
  paths or moves on when the input is empty, **Delete** removes the selected
  track, and **F4** detects the first track's beat grid. Multiple tracks are
  concatenated in selection order and looped as one playlist when necessary.
  **Ctrl+Q** quits without interfering with typed characters.
- On **Duration**, press **Enter** to toggle between fixed seconds and the total
  soundtrack length as a target. Long plans are scaled down; short plans end
  early without extending photos or repeating clips.
- On **Style**, press **Enter** to toggle chronological ordering for `montage`.
  Changing to another style turns this option off.
- Pressing **Enter** on **Render** first checks that the output is writable. An
  error stays visible in the TUI and prevents analysis and encoding from starting.
- After analysis, **Review fragments** appears before encoding. Use **Up/Down**
  to inspect the sequence and **Delete** to remove the selected photo or clip.
  The vacancy is filled immediately with the best unused reserve clip, shortened
  to the removed fragment's duration when needed. If the reserve bank is empty,
  the fragment stays removed and the video becomes shorter. Chronological plans
  are sorted again after replacement. Press **Enter** to render or **Q/Esc** to
  cancel. The title card cannot be replaced.
- Press **Enter** on the input screen to scan in a background worker. While the
  interface remains responsive, press **Esc** or **S** to stop the scan; **Q**
  quits the TUI.
- Probing, analysis, and rendering show completed/total counts, percentages,
  elapsed time, and an estimated ETA. Quick scan and full analysis have separate
  ETA timers. Directory scanning shows directory/file counts because its total
  is not known in advance. ETA is an estimate based on the current average speed.
- The media list scrolls to keep the selection visible. The right panel shows
  the selected file's metadata and an RGB preview: one larger image for a photo,
  or a 3×2 contactsheet with six timestamped frames for a clip. Previews are
  generated asynchronously with ffmpeg; stale requests are cancelled when the
  selection moves quickly.
- Manually entered paths can be separated by spaces. Quote paths containing
  spaces, for example `'/media/my photos' "/media/my videos"`. Title and Output
  use an explicit text-input mode: every character is inserted without triggering
  option shortcuts.

### FLAC, GoPro, and 4K inputs

- **FLAC** works directly for beat detection and as soundtrack through ffmpeg;
  no intermediate WAV is needed. Multiple `-m` options form a playlist in the
  given order; the beat grid uses the first track. The MP4 soundtrack is encoded
  as AAC.
- GoPro `MP4`/`MOV` inputs, including 4K and 1080p H.264/HEVC, are supported when
  the installed ffmpeg has the corresponding decoder.
- A permanent downscaled copy of large GoPro files is **not needed**. Analysis
  uses a 128×96 proxy, and rendering decodes only the selected fragments with
  fast input seeking before scaling them directly to 1920×1080. This avoids
  extra disk usage, a full extra encode, and generation loss.
- Scaling uses `fast_bilinear` by default to reduce CPU cost on 4K sources. Set
  `SCALE_FLAGS=bicubic` or `lanczos` in a custom style for slower, higher-quality
  scaling. Aspect ratio is preserved and padded to the fixed 1080p frame.

### Optional Mistral AI direction

Local analysis remains the default. To let a Mistral model choose and order the
highlight candidates, copy `videorecap.conf.example` to `videorecap.conf`, set
`AI_ENABLED=true`, and provide the API key through an environment variable:

```console
$ cp videorecap.conf.example videorecap.conf
$ export MISTRAL_API_KEY='your-key-here'
$ videorecap --config videorecap.conf -m ~/music/summer.mp3 ~/media/trips
```

The same `--config` option works with `--tui` and `--dry-run`. The model receives
only candidate filenames, timestamps, durations, local scores, and analysis
signals (motion, audio energy, sharpness, luma, and photo orientation).
**Photos, videos, and audio are not uploaded.** `AI_MAX_CANDIDATES` limits the
candidate list per media type to control latency and token usage.

For `montage` (score ordering), the returned order is used for selection and
sequencing. For chronological `montage`, `chronicle`, and `slideshow`, Mistral
selects candidates but the local planner keeps chronological ordering. Missing
API keys, network errors, invalid JSON, and unknown candidate IDs produce a
warning and fall back to the local selection. The plan report shows whether AI
was applied or the fallback was used.

Config keys: `AI_ENABLED`, `AI_PROVIDER=mistral`, `AI_MODEL`, `AI_API_KEY_ENV`,
`AI_ENDPOINT`, `AI_TIMEOUT_SECS`, and `AI_MAX_CANDIDATES`. Use `AI_API_KEY_ENV`
rather than putting a key directly in the config file.

### Slow-machine tuning

- The default final assembly is **stream copy**: segments are encoded once, in
  parallel (`--jobs`, default min(CPU count, 4)), then concatenated and muxed
  with the soundtrack without a second video encode. `--final-encode` trades
  speed for overall fade in/out.
- `--analysis-fps 4` halves full-analysis decode work; lower
  `ANALYSIS_SCAN_LIMIT` and `ANALYSIS_CLIP_LIMIT` reduce the number of clips
  analyzed. `--encoder-threads N` caps x264 threads per job; `--jobs 1` gives a
  single-job, low-memory run.
- Keep the required 1080p output, but use `X264_PRESET=ultrafast` and the default
  `SCALE_FLAGS=fast_bilinear` in a custom style for slower CPUs.
- The target duration is content-limited: if the selected unique highlights
  cannot fill it, the video ends earlier rather than extending or repeating
  shots. This applies to fixed-duration and music-length modes.

### Styles

Built-ins: `montage`, `chronicle`, `slideshow`. Custom styles use the same
`KEY=VALUE` format as the bash scripts (`W`, `H`, `FPS`, `PHOTO_SEC`,
`CLIP_SEC`, `ZOOM_MAX`, `TITLE_SEC`, `X264_PRESET`, `X264_CRF`, …) plus Rust
specific keys: `PHOTO_BEATS`, `CLIP_BEATS` (segment lengths in beats),
`MIN_DURATION`, `MAX_DURATION`, `DEFAULT_DURATION`, `PHOTO_RATIO`,
`MAX_HIGHLIGHTS_PER_CLIP`, `WINDOW_SEC`, `WINDOW_STEP`, `ORDER`
(`score|chronological`), `ANALYSIS_FPS`, `ANALYSIS_SCAN_LIMIT`,
`ANALYSIS_CLIP_LIMIT`, `SIMILARITY_THRESHOLD`, `PROXY_WIDTH`, `PROXY_HEIGHT`, and
`SCALE_FLAGS` (`fast_bilinear`, `bilinear`, `bicubic`, or `lanczos`). `W` and `H`
may be present for compatibility but must remain `1920` and `1080`.
Pass a style with `-s name` (found in `./styles` or next to the binary) or
`-s path/to/file.conf`. `MAX_HIGHLIGHTS_PER_CLIP` remains accepted for
compatibility, but selection is always capped at one segment per source clip.

---

## recap.sh / yearly.sh (bash)

Quick video recaps of every trip, plus a yearly "best of" compilation, built
with plain `ffmpeg`. Designed for holiday media that lives on a media vault
(served over NFS) and is edited on a desktop machine, because a low-power
homeserver CPU can't encode video.

### What it does

- **`recap.sh TRIP_DIR`** turns one trip folder (~100 photos, ~50 clips is the
  sweet spot) into a single MP4: title card, Ken Burns pans over photos,
  trimmed clips, music, fades. Output: `TRIP_DIR/<name>-recap.mp4`.
- It also writes `TRIP_DIR/<name>-manifest.tsv` recording exactly which media
  was used and which segments were bookmarked as highlights.
- **`yearly.sh DIR`** finds all manifests under your trips root, re-cuts the
  bookmarked highlights from the *original* files, adds a card per trip and
  a year card, and renders one compilation: `2026-recap.mp4`.
- Output is H.264 + AAC MP4 (`+faststart`), so it plays on TVs and streaming
  boxes (e.g. MiniDLNA/DLNA clients).

### Requirements

- Linux with `ffmpeg`/`ffprobe` and GNU `awk`, `sort -V`, `find`.
- On NixOS, run everything inside a shell that has ffmpeg:

  ```console
  $ nix-shell -p ffmpeg_7-full gawk fontconfig dejavu_fonts
  ```

  (`ffmpeg_7-full` also decodes HEIC/HEIF phone photos; `dejavu_fonts` +
  `fontconfig` provide the title-card font.)

### Usage

```console
# edit plan only — shows which photos/clips get used, no encoding, fast:
$ ./recap.sh --dry-run /media/trips/2026-portugal

# full recap with a soundtrack:
$ ./recap.sh -m ~/music/summer.mp3 /media/trips/2026-portugal

# another trip in a calmer style:
$ ./recap.sh -s chronicle /media/trips/2026-november-citytrip

# at the end of the year:
$ ./yearly.sh --dry-run -y 2026 -m ~/music/best-of.mp3 /media/trips
$ ./yearly.sh -y 2026 -m ~/music/best-of.mp3 /media/trips
```

### Styles

| Style        | Feel                                  | Length for 60 photos + 25 clips |
|--------------|---------------------------------------|---------------------------------|
| `montage`    | fast, punchy (default)                | ~1 min 40 s                      |
| `chronicle`  | slower, chronological storytelling    | ~6 min                          |
| `slideshow`  | photo-forward, gentle motion          | ~7 min                          |

Copy a file from `styles/` and tweak it to make your own style; pass it with
`-s <name>`.

### Notes

- Media is picked in camera-name order (`sort -V`, so `IMG_0001…IMG_0500`
  stays chronological) and sampled down evenly if a folder exceeds the
  style's caps. Photos and clips are interleaved proportionally.
- Music loops automatically if shorter than the video; with `-m` omitted the
  recap is silent (a silent AAC track is still written, so TVs stay happy).
- Re-running a trip regenerates the recap and its manifest; `yearly.sh`
  always cuts from the original files, so deleting a recap does not lose the
  yearly material.
- Everything renders with software encoding (`libx264`). Expect roughly
  real-time to a few times real-time on a desktop CPU; a 2-minute recap is
  a coffee-break job, not an overnight one.
