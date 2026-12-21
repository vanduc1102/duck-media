# Plan: turn duck-fs into duck-media (Linux media server manager)

Status: implemented as a stack of per-ticket PRs (#16–#29) on top of each other, each closing its ticket (see [Epic #12](https://github.com/vanduc1102/duck-media/issues/12)). This doc is the map; each ticket's GitHub issue remains the detailed spec + acceptance criteria.

## Target

A Linux-only file/media server (existing Rust server + web UI) that manages a video library for an LG TV:

1. **Check** a folder recursively: which media files will the TV not play, and why?
2. **Normalize** those files to a user-chosen LG profile (MP4, legal codecs, external `.srt`).
3. **Convert MKV → MP4** on demand (stream-copy when the streams are already legal, transcode only what isn't).
4. **Download subtitles** from OpenSubtitles.com (default languages `vi,en`).
5. **Self-provision tools**: detect `ffmpeg`/`ffprobe` (optional `mkvtoolnix`); if missing, download pinned static builds into a data dir — no `sudo`, no apt.

## Current state (why this is feasible)

| Asset | Where | Reuse for media |
|---|---|---|
| Background tasks: queue, concurrency cap, progress, cancel, owner-scoped polling | `src/tasks.rs` (`TaskManager`, `__duck-fs__/tasks` → renamed), `src/server.rs` `handle_tasks`/`create_task` | compat-scan, normalize, convert, subtitle search/download become new `TaskAction`s |
| Recursive folder scan w/ auth-skip + progress | `scan_info` in `src/tasks.rs` (the `info` task) | model for the compat scan |
| External tool detection + progress parsing (rsync) | `detect_rsync`, `run_rsync` in `src/tasks.rs` | pattern for ffmpeg/ffprobe detection + `-progress` parsing |
| HTTP client, archive extraction, atomic binary replace, checksum-style staging | `src/update.rs` (reqwest, tar/`async-deflate-zip`, temp+rename) | static-tools download/install |
| Access control (per-path rw/ro, readonly-descendant guards) | `src/auth.rs`, `src/server.rs` | media actions: check = read, convert/subtitles = write, replace-source = delete |
| ZIP download, search, WebDAV, UI context menus (copy/move/rename/cleanup) | `src/server.rs`, `assets/index.js` | media actions slot into the same menus/dialogs |
| `walkdir`, `glob`, `reqwest`, `serde_json` already dependencies | `Cargo.toml` | probing/scan/subtitle API need no new heavy deps |

No database exists today. Ticket [#13](https://github.com/vanduc1102/duck-media/issues/13) adds SQLite (`rusqlite`, bundled) for generated/history data only — ffprobe cache, scan history, media job history — while config/auth stay in YAML/env and library files stay on the serve-path filesystem. Live tasks stay in memory (max 200, like current tasks); the DB is the durable record they write into, and a corrupt/unwritable DB degrades to in-memory-only operation.

## Decisions (made with maintainer)

| Question | Decision |
|---|---|
| "Normalize" means? | Make LG-compatible: remux/transcode to profile-legal MP4 + extract text subs to `<stem>.<lang>.srt` sidecars. Not audio loudnorm, not renaming. |
| MKV → MP4? | Stream-copy if video/audio already profile-legal; else transcode only offending streams (video → libx264 if needed, audio → AAC, subs → sidecar, never mux bitmap/ASS subs into MP4). |
| LG strictness? | **User picks a profile** (preset or custom YAML). Presets in #5: `lg-safe` (default), `lg-1080p`, `lg-hevc`, `lg-remux`, `custom`. Verify against your exact TV model — LG support varies by year/size. |
| Subtitle source? | OpenSubtitles.com API v1 (`/subtitles` by hash/name, `/download` needs API key + user JWT). Languages default `vi,en`, configurable. No Python/subliminal. |
| Missing tools? | Static ffmpeg/ffprobe (johnvansickle builds), SHA-256-pinned, installed under tools dir (`~/.local/share/duck-media/tools`), opt-out via `--no-install-tools`. `mkvmerge` stays optional/system-only (no official static Linux build). |
| Rename? | Yes: `duck-fs` → `duck-media` (binary, `DUCK_MEDIA_*` env, `__duck-media__/` endpoints, Docker, systemd unit). Breaking, ticket #1. |
| Persistence? | SQLite via `rusqlite` (bundled, WAL) at `<data-dir>/duck-media.db` (default `~/.local/share/duck-media/`), ticket #13. Stores only: probe cache (path+size+mtime → MediaInfo JSON), scan runs/entries, media job history. No secrets, no auth/config migration. Corrupt DB ⇒ warning + in-memory fallback. |
| macOS/Windows? | Server platform Linux-only. Windows/macOS *clients* (browser, Microsoft WebDAV client) keep working; temp-file cleanup groups for `.DS_Store`/`Thumbs.db` stay (they clean shared libraries). |
| This session | Plan + GitHub tickets only. Implementation starts ticket by ticket after review. |

## New surface (summary — details in tickets)

CLI/config (all `DUCK_MEDIA_*` env, `--allow-all` implies `--allow-media`):

```
--allow-media                      enable media endpoints/tasks
--media-profile lg-safe|lg-1080p|lg-hevc|lg-remux|custom   (default lg-safe)
--media-profile-file <yaml>        for custom profile
--media-concurrency <n>            ffmpeg jobs at once (default 1; probes use their own cap)
--media-crf <n>                    x264 quality when transcoding (default 18)
--data-dir <path>                  default ~/.local/share/duck-media (SQLite db + tools live here)
--tools-dir <path>                 default <data-dir>/tools
--ffmpeg-path / --ffprobe-path / --mkvmerge-path
--no-install-tools                 never download static tools
--subtitle-languages vi,en
--opensubtitles-api-key / --opensubtitles-username / --opensubtitles-password  (env preferred for secrets)
```

Endpoints (under `__duck-media__/`, owner/read-write auth as noted):

```
GET  /media/tools            tool found/path/version + install hint
POST /media/tools/install    download missing static tools (rw user)
GET  /media/profiles         presets + active default
POST /tasks  {"action":"compat-scan",     "source":"/Movies", "profile":"lg-safe"}
POST /tasks  {"action":"normalize",       "source":"/a.mkv", "destination":"/a.mp4", "profile":..., "replace_source":true}
POST /tasks  {"action":"convert", ...}    same engine, forced MKV→MP4
POST /tasks  {"action":"subtitle-search", "source":"/a.mkv", "languages":"vi,en"}   -> media.subtitle_candidates[]
POST /tasks  {"action":"subtitle-download", "source":"/a.mkv", "file_id":..., "language":"vi"}
GET  /media/scans?path=/Movies     stored scan history for a folder (SQLite, #13)
GET  /media/scans/<id>             stored scan report (same shape as task media.entries)
GET  /media/jobs?limit=50          recent normalize/convert/subtitle job history (SQLite, #13)
```

Task snapshots gain an optional `media` object (profile, per-file entries with machine-readable reason codes, subtitle candidates) — existing copy/move/info snapshots unchanged.

Compatibility reasons (initial vocabulary, finalised in #5): `container_not_mp4`, `video_codec_unsupported` (AV1/VP9/MPEG2… per profile), `video_profile_unsupported`, `resolution_too_high`, `audio_codec_unsupported` (DTS/TrueHD/FLAC… per profile), `audio_channels_too_many`, `subtitle_bitmap` (PGS/VobSub), `subtitle_styled` (ASS), `probe_failed`.

New code layout: `src/media/{mod,tools,probe,profiles,scan,convert,subtitles}.rs` plus `src/store/` (SQLite: migrations, probe cache, scan/job repositories); touchpoints in `src/args.rs` (`--data-dir`), `src/server.rs` (`create_task`, index payload, scans/jobs endpoints), `src/tasks.rs` (actions/semaphore), `src/error.rs` (new codes), `assets/*` (menus/dialogs/report/history).

## Tickets (implement in this order)

| # | Ticket | Outcome |
|---|---|---|
| [#1](https://github.com/vanduc1102/duck-media/issues/1) | Rename duck-fs → duck-media + version reset to 1.0.0 | Binary/env/endpoints/packaging renamed; version 1.0.14 → 1.0.0 via `bump-version.sh` (new product line, supersedes duck-fs 1.0.x); changelog breaking note; pre-existing `v1.0.0` tag/CHANGELOG-heading collision resolved by recorded decision; green suite |
| [#14](https://github.com/vanduc1102/duck-media/issues/14) | Favicon + verbiage design | SVG favicon (+multi-size ICO generation), chosen tagline applied to Cargo/README/About/`--help`, approved terminology list for #9/#11 (runs after #1, parallel with #2–#8) |
| [#2](https://github.com/vanduc1102/duck-media/issues/2) | Drop macOS/Windows support — Linux only | ubuntu-only CI, Linux-only releases, `cfg(windows/macos)` deleted, compile-error guard for non-Linux |
| [#15](https://github.com/vanduc1102/duck-media/issues/15) | AI-maintainability restructure | Root `AGENTS.md` (commands, repo map, recipes, invariants) + `docs/architecture.md`; mechanical split of `server.rs` (3,257 lines) into `server/{mod,files,dirs,webdav,api,assets}.rs` and `tasks.rs` into `tasks/{mod,engine,info}.rs`; section banners in `index.js` (5,202 lines, no ES-module conversion). Move-only, no behaviour change |
| [#3](https://github.com/vanduc1102/duck-media/issues/3) | Media module + tools detection | `src/media/tools.rs`, `--allow-media` + tool path flags (grouped `MediaArgs`, flat config preserved), `GET .../media/tools` via split `server/api.rs` seam |
| [#4](https://github.com/vanduc1102/duck-media/issues/4) | Auto-download static ffmpeg/ffprobe | SHA-256-pinned install into tools dir, `POST .../media/tools/install`, lazy ensure on first media task |
| [#5](https://github.com/vanduc1102/duck-media/issues/5) | ffprobe MediaInfo + LG profiles | Probe parser, presets `lg-safe/lg-1080p/lg-hevc/lg-remux/custom`, reason evaluation, fixture tests |
| [#13](https://github.com/vanduc1102/duck-media/issues/13) | SQLite persistence | `rusqlite` (bundled, WAL) at `<data-dir>/duck-media.db`; migrations; `probe_cache` (path+size+mtime), `scan_runs`/`scan_entries`, `media_jobs`; retention pruning; corrupt-DB fallback; `/media/scans` + `/media/jobs` read APIs |
| [#6](https://github.com/vanduc1102/duck-media/issues/6) | Recursive compatibility scan task | `compat-scan` action, auth-skipping walk, per-file report in task snapshot **and persisted to SQLite** (amended by #13: probe-cache reuse, stored runs) |
| [#7](https://github.com/vanduc1102/duck-media/issues/7) | Normalize + MKV→MP4 engine | ffmpeg argv builder, copy-vs-transcode, sub extraction to sidecars, temp+atomic replace, progress/cancel; jobs recorded in SQLite (#13 amendment) |
| [#8](https://github.com/vanduc1102/duck-media/issues/8) | OpenSubtitles subtitle download | Hash+name search, JWT login, two-phase search/download tasks, sidecar write; downloads recorded in SQLite (#13 amendment) |
| [#9](https://github.com/vanduc1102/duck-media/issues/9) | Web UI | Context-menu actions, profile picker, scan-report modal (+bulk normalize), subtitle dialog, tools banner, stored-scan/job history views (#13 amendment) |
| [#10](https://github.com/vanduc1102/duck-media/issues/10) | Docker & systemd packaging | Tools available in container (bundle static or slim base), tools-dir + SQLite data-dir volume guidance, unit update |
| [#11](https://github.com/vanduc1102/duck-media/issues/11) | Docs | `docs/media.md`, README flags/env/config, changelog |

Epic tracker: [#12](https://github.com/vanduc1102/duck-media/issues/12).

Dependency sketch: 1 → 2 → 15 → 3 → 4 → 5 → 13 → 6 → 7 → 9 → 10 → 11, with 8 parallelisable after 5 (only needs `src/media/` layout + reqwest; amended by #13 to record `media_jobs`). 3→4→5→13 is the critical path: nothing media-related can run without tools, and scan/convert/subtitles all build on probe+profiles+store. Branding #14 runs after 1 in parallel with 2–8 and blocks the final strings in 9/11; current favicon is an inherited single-size 256px ICO and copy still says "distinctive utility file server" until #14 lands. AI-maintainability #15 (after 1/2, before 3) splits the monoliths (`server.rs` 3,257 lines, `tasks.rs`, `index.js` 5,202 lines) and adds `AGENTS.md` so the media work lands in right-sized modules — move-only PRs gated by `scripts/check.sh`, safe because integration tests are black-box (spawn the binary).

## Risks / open points (resolve inside the noted ticket)

- **Static ffmpeg source pinning** (#4): johnvansickle "release" URLs float; pin version+SHA-256 captured at implementation time, fail closed on mismatch. GPLv3 static builds include libx264 — fine for personal/home use, note licence in docs.
- **Docker in scratch has no shell/tools** (#10): must choose bundle-static vs slim-base before release; image-size vs simplicity tradeoff.
- **LG support varies by model/year** (#5): presets are starting points, not guarantees; `custom` profile is the escape hatch. Document "test on your TV" caveat.
- **Subtitle search accuracy** (#8): hash match is best; filename fallback can pick wrong release — UI shows release name + downloads so user confirms (#9).
- **Transcode cost/disk**: conversion writes a full temp copy next to the source; UI/ticket #7 must surface disk-full errors cleanly and never touch the source on failure.
- **No HDR/SDR tone-mapping or OCR** in v1: bitmap subs (PGS) are reported and dropped on convert, with a warning — documented limitation, possible follow-up ticket.
- **SQLite durability (#13)**: WAL needs a writable data dir (Docker volume / systemd `ReadWritePaths`); probe cache is keyed by path+size+mtime so replaced files re-probe, but a file rewritten with identical size+mtime (e.g. `touch -d`) can serve stale probe data until its mtime changes — acceptable for a home library, documented in #11. Corrupt DB must never block startup (in-memory fallback).
- **Breaking rename + version reset** (#1): old env vars/endpoints/bookmarks/systemd unit stop working; changelog + docs migration note required. Version resets `1.0.14` → `1.0.0` as a new product line, but a `v1.0.0` tag/release and a `## [1.0.0]` CHANGELOG heading already exist from duck-fs — #1 must resolve both collisions by explicit recorded decision (recommended: redefine `v1.0.0` for duck-media, annotate the historical changelog entry) and verify self-upgrade degrades gracefully while the latest release is still duck-fs `v1.0.14`. Same for Linux-only (#2): last dual-platform release is the current `main` if users need macOS/Windows binaries.
- **Monolith files vs AI/human editing** (#15): `server.rs`/`index.js`/`tasks.rs` are split mechanically along existing seams before media code lands in them; risk is accidental behaviour drift during moves, mitigated by move-only PRs + full black-box test suite per PR. ES-module conversion of `index.js` is deferred (touches asset serving + `--assets` override).

## Verification strategy (per ticket, enforced by acceptance criteria)

- `scripts/check.sh` (fmt + clippy `-D warnings` + full tests) green on Linux for every ticket.
- Offline-first tests: ffprobe JSON fixtures, ffmpeg argv-builder assertions, OpenSubtitles hash/JSON fixtures, local-tarball install test, SQLite migration/cache-invalidation/retention tests on temp DBs — CI must not need network or a real ffmpeg.
- Integration tests generate 1-second media with ffmpeg lavfi (`color` video + `anullsrc`/sine audio + srt input) and skip cleanly when tools are absent, mirroring existing rsync tolerances.
- Manual end-to-end (final tickets): scan mixed folder → report reasons → normalize all → re-scan clean → subtitle sidecars appear → play on LG TV via the server share.
