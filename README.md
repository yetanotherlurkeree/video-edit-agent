# video-edit-agent

Quick video recaps of every trip, plus a yearly "best of" compilation, built
with plain `ffmpeg`. Designed for holiday media that lives on a media vault
(served over NFS) and is edited on a desktop machine, because a low-power
homeserver CPU can't encode video.

## DupeScope duplicate file dashboard

DupeScope is a standalone, local duplicate-file finder with a browser dashboard.
It requires Python 3.10+ and uses only the standard library—no package installation,
account, cloud service, or external JavaScript dependencies.

```console
$ python3 -m duplicate_finder --open
# Or choose a different loopback port:
$ python3 -m duplicate_finder --port 9000
```

Open `http://127.0.0.1:8765` if the browser does not open automatically. Add one
or more absolute folder paths and start the scan. The server binds only to
`127.0.0.1`; files never leave the computer.

- Size and broad file type identify candidates; SHA-256 confirms exact content
  matches. Unique-size files are not hashed.
- Live progress separates folder discovery from checksum verification.
- The dashboard summarizes total data, duplicate data, reclaimable space, file
  types, and the largest storage locations. Duplicate groups support search,
  filters, sorting, and pagination for large scans.
- Images, audio, video, PDFs, and text files have inline previews.
- Select the copy to keep in each group, then review the exact permanent
  deletion list. Deletion requires explicit confirmation and revalidates file
  metadata and checksums; changed files are not removed.

### Run as a Linux user service

On Linux with systemd user services, install and start DupeScope without root:

```console
$ python3 -m duplicate_finder --service install --port 8765
$ python3 -m duplicate_finder --service status
$ journalctl --user -u dupescope.service
```

Installation writes `~/.config/systemd/user/dupescope.service` (or the equivalent
`XDG_CONFIG_HOME` path), starts the service immediately, and enables it at login.
It runs as your user with the same file permissions as the foreground app and
still binds only to `127.0.0.1`. The normal command without `--service` remains
foreground-only.

To stop, disable, and remove the service:

```console
$ python3 -m duplicate_finder --service remove
```

Remove and reinstall the service after moving the project or changing its port.
Existing unit files are never overwritten.

Run the duplicate-finder tests with:

```console
$ python3 -m unittest discover -s tests -v
```

## Video recap tools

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

## Requirements

- Linux with `ffmpeg`/`ffprobe` and GNU `awk`, `sort -V`, `find`.
- On NixOS, run everything inside a shell that has ffmpeg:

  ```console
  $ nix-shell -p ffmpeg_7-full gawk fontconfig dejavu_fonts
  ```

  (`ffmpeg_7-full` also decodes HEIC/HEIF phone photos; `dejavu_fonts` +
  `fontconfig` provide the title-card font.)

## Usage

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

## Styles

| Style        | Feel                                  | Length for 60 photos + 25 clips |
|--------------|---------------------------------------|---------------------------------|
| `montage`    | fast, punchy (default)                | ~1 min 40 s                      |
| `chronicle`  | slower, chronological storytelling    | ~6 min                          |
| `slideshow`  | photo-forward, gentle motion          | ~7 min                          |

Copy a file from `styles/` and tweak it to make your own style; pass it with
`-s <name>`.

## Notes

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
