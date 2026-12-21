# Media server guide

duck-media can manage a video library for your TV: check which files your
TV cannot play, convert those files so it can, and download subtitles.
Media features are **Linux-only** and must be enabled with `--allow-media`
(`-A`/`--allow-all` implies it).

## Quick start

```sh
# Serve your library with media features
duck-media /srv/media -A --allow-media

# 1. Right-click a folder → "Check folder compatibility" (recursive)
# 2. Read the report, then "Normalize all incompatible"
# 3. Right-click a file → "Download subtitles…" for sidecar .srt files
```

Or drive everything over the API: `POST __duck-media__/tasks` with
`{"action":"compat-scan","source":"/movies"}`,
`{"action":"normalize","source":"/movies/a.mkv"}`, or
`{"action":"convert","source":"/movies/a.mkv"}`.

On first use duck-media looks for `ffmpeg`/`ffprobe`. If they are missing
it downloads pinned, checksum-verified static builds into the tools dir
(see [Tools](#tools)). `GET __duck-media__/media/tools` reports what was
found; `POST __duck-media__/media/tools/install` triggers the download
early. Pass `--no-install-tools` to disable downloading.

## LG TV profiles

Compatibility is judged against a **profile** you choose
(`--media-profile <id>`); per-request overrides are supported. LG support
varies by model/year — verify on your exact TV.

| Profile | Container | Video | Audio | Subtitles |
|---|---|---|---|---|
| `lg-safe` (default) | MP4/MOV | H.264/HEVC ≤ 2160p | AAC/MP3 ≤ 6ch | external `.srt` only |
| `lg-1080p` | MP4/MOV | H.264 ≤ 1080p | AAC/MP3 ≤ 2ch | external `.srt` only |
| `lg-hevc` | MP4/MOV | HEVC ≤ 2160p | AAC/AC3/E-AC3 ≤ 6ch | external `.srt` only |
| `lg-remux` | MP4/MOV/MKV | H.264/HEVC/VP9/MPEG4 | AAC/MP3/AC3/E-AC3 ≤ 8ch | embedded text allowed |
| `custom` | — | — | — | — |

`custom` loads from `--media-profile-file <yaml>`:

```yaml
containers: [mp4, mov]
video-codecs: [h264, hevc]
max-width: 3840
max-height: 2160
audio-codecs: [aac, mp3]
max-audio-channels: 6
allow-embedded-subtitles: false
```

A scan reports machine-readable reasons (`container_unsupported`,
`video_codec_unsupported`, `resolution_too_high`,
`audio_codec_unsupported`, `audio_channels_too_many`,
`subtitle_bitmap`, `subtitle_styled`, `subtitle_embedded`,
`probe_failed`) so you can see exactly why a file won't play.

## How normalize/convert works

- **Normalize** makes a file compatible with the chosen profile;
  already-compatible files are a fast no-op. The dialog asks whether to
  **Replace source file** (default; original removed on success) or
  **Keep both files** (original kept alongside the converted MP4).
  Successful results are remembered in the SQLite database, so running
  Normalize/Convert again on an unchanged file with the same profile is
  skipped (the stored output is reused) unless **Force** is checked; a
  changed source file, a different profile, or a missing output re-runs it
  automatically.
  **Convert** forces MKV → MP4 (destination defaults to `<stem>.mp4`).
  Both dialogs let you pick the LG TV profile; **Check compatibility**
  opens the same profile picker before scanning. Both also accept optional
  **Default audio language** and **Default subtitle language** fields
  (2- or 3-letter ISO codes): audio tracks in that language are mapped
  first and marked default (all tracks are kept; original order is kept
  with a warning if none match), and only text subtitles in the chosen
  language are extracted as sidecars (falls back to all text subtitles
  with a warning if none match). Blank fields keep the previous
  behaviour. The language pickers are filled from the selected file's
  actual streams (ffprobe, via `GET media/probe`), so you choose from the
  languages that really exist in the video; opening Normalize from the
  compatibility report closes the report dialog first.
- Streams that already satisfy the profile are **stream-copied**;
  only offending streams transcode (video → H.264 at `--media-crf`,
  default 18, scaled down only past the profile maximum; audio → AAC).
- Text subtitles are extracted to `<stem>.<lang>.srt` sidecars next to
  the output. Bitmap subtitles (PGS/VobSub/…) are **dropped with a
  warning** — there is no OCR in v1.
- Output is written to a temporary file in the same folder and renamed
  into place only on success; the source is untouched on failure and
  removed afterwards only when `replace_source` is set (default: on for
  normalize, off for convert; requires `--allow-delete`).
- Progress and cancellation come from the Background Tasks panel;
  `--media-concurrency` (default 1) limits simultaneous ffmpeg jobs.

## Subtitles (OpenSubtitles.com)

1. Create a free account at <https://www.opensubtitles.com> and a
   personal API key.
2. Start duck-media with the key (env var preferred for secrets), or
   paste the key into the subtitle dialog's **OpenSubtitles API key**
   field and click *Save settings*:

   ```sh
   DUCK_MEDIA_OPENSUBTITLES_API_KEY=… duck-media /srv/media -A --allow-media
   ```

   Downloads also need a user JWT: set
   `DUCK_MEDIA_OPENSUBTITLES_USERNAME` / `DUCK_MEDIA_OPENSUBTITLES_PASSWORD`
   (or the `--opensubtitles-*` flags / config keys) or save them in the
   dialog as well.
3. Right-click a file → **Download subtitles…**, pick languages
   (default `vi,en`, `--subtitle-languages`), search, choose a result,
   download. The subtitle lands as `<stem>.<lang>.srt` next to the video
   and is never overwritten under the default `skip` conflict policy.

The dialog's **API endpoint** (prefilled with
`https://api.opensubtitles.com/api/v1`), **API key**, **username**, and
**password** fields can be saved with *Save settings*: they persist in
the server's SQLite database, are prefilled next time, and apply to
every search/download without a restart (saved DB values override
config/env). The API key and password are write-only — they are never
sent back by the settings API (the fields just show a "saved"
placeholder), and leaving them blank when saving keeps the existing
ones.

Search uses the OpenSubtitles file hash first, then a filename fallback —
always skim the release name before downloading.

For whole folders use **Download missing subtitles…** in the folder
context menu: the `subtitle-fetch` batch task walks the folder
recursively, keeps existing sidecars, and for every media file missing a
requested language searches OpenSubtitles, auto-picks the best candidate
(non-hearing-impaired first, then highest downloads) and writes the
sidecar. A results modal lists per-file/language outcomes
(`downloaded`, `exists`, `not_found`, `failed`); the OpenSubtitles login
token is reused across the batch.

## Tools

Resolution order for `ffmpeg`/`ffprobe`/`mkvmerge`:
`--ffmpeg-path` (etc.) > `<data-dir>/tools/bin` > system `PATH`.

- Missing ffmpeg/ffprobe: pinned static builds (johnvansickle,
  SHA-256-verified before install) download into `<data-dir>/tools/bin`.
  Disable with `--no-install-tools`.
- Docker images for amd64/arm64 bundle the same static builds;
  `<data-dir>` defaults to `/data/.duck-media` there — keep `/data` on a
  persistent volume. The arm/v7 image has no bundled ffmpeg (no static
  build exists); mount your own and pass `--ffmpeg-path`.
- `mkvmerge` is detection-only (no official static Linux build); the
  converter needs only ffmpeg.

## Data & history

`<data-dir>/duck-media.db` (SQLite, default `~/.local/share/duck-media/`)
stores the ffprobe cache (keyed by path+size+mtime, so unchanged files
aren't re-probed), compatibility scan history, and normalize/convert/
subtitle job history, plus the OpenSubtitles settings you save from the
subtitle dialog (endpoint/API key/username/password — write-only, never
returned by the API). Scan history and jobs are browsable in the web UI
(Tasks panel → **History**, and **View latest scan** in folder context
menus). On startup, jobs left running by a crash are marked failed
(interrupted) and orphaned `*.duck-media-partial*` temp files are
removed. The database file (and its WAL/SHM siblings) is created with
owner-only `0600` permissions and the data dir with `0700`. The DB
contains no user accounts besides those saved OpenSubtitles settings.
If the DB
is corrupt/unwritable the server warns and continues in-memory.

## Web player

Media files can be played in the browser: right-click a video → **Play**.
The player streams the file (HTTP Range) and lists available subtitles —
sidecar `.srt` files next to the media and embedded text subtitles —
converted to WebVTT on the fly (`?vtt&lang=<lang>` sidecar,
`?vtt&track=<index>` embedded via ffmpeg). Bitmap subtitles cannot be
rendered in the browser.

## Limitations

- No OCR for bitmap subtitles; no HDR→SDR tone mapping guarantees.
- Transcoding is CPU-bound; watch disk space — a conversion writes a full
  temporary copy next to the source.
- Scan/job history is per-server (no sync between instances).
- Profiles are heuristics: always verify playback on your exact TV model.
