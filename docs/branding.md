# duck-media branding

## Tagline

**A Linux media server manager for your library and TV**

Applied identically in `Cargo.toml` description (feeds `--help`), `README.md`
headline, and the web UI About modal (`assets/index.html`).
Keep it single-sourced: change it in those three places together.

## Favicon

Duck silhouette (yellow duck, orange beak, white play triangle) on a teal
rounded square — the play button carries the "media" meaning at 16×16.

- Source of truth: `assets/favicon.svg` (hand-editable).
- `assets/favicon.ico` (16/24/32/48/64/128/256) and
  `assets/apple-touch-icon.png` (180×180) are **generated** from the drawing
  in `assets/favicon.svg` with Python/Pillow:

  ```sh
  python3 -c "import PIL" # Pillow required
  scripts/gen-favicon.py
  ```

  The script mirrors the SVG shapes (teal `#0f766e` rounded rect, amber
  `#fbbf24` duck, orange `#f97316` beak, white play triangle); if you redraw
  the SVG, update `scripts/gen-favicon.py` to match and commit all outputs.

## Terminology (use exactly these strings in UI and docs)

| Concept | Term |
|---|---|
| Package / binary / product | `duck-media` |
| Recursive library check | **Check compatibility** |
| Make a file play on the chosen TV profile | **Normalize** |
| MKV → MP4 conversion | **Convert MKV to MP4** |
| Fetching subtitles | **Download subtitles** |
| External tools (ffmpeg etc.) | **media tools** |
| Compatibility presets | `lg-safe`, `lg-1080p`, `lg-hevc`, `lg-remux`, `custom` |

Buttons/menus use Title Case action labels ("Check compatibility",
"Download subtitles"); prose uses sentence case.
