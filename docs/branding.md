# duck-media branding

## Tagline

**A Linux media server manager for your library and TV**

Applied identically in `Cargo.toml` description (feeds `--help`), `README.md`
headline, and the web UI About modal (`assets/index.html`).
Keep it single-sourced: change it in those three places together.

## Favicon

Gradient yellow duck (orange beak, white play button, broadcast waves)
sitting on a media server rack, on a teal rounded square — duck + server +
play carries the "media server" meaning, and the silhouette stays readable
at 16×16.

- Source of truth: `assets/favicon.svg` (hand-editable vector artwork).
- `assets/favicon.ico` (16/24/32/48/64/128/256) and
  `assets/apple-touch-icon.png` (180×180) are **generated** from the SVG
  by rasterizing it (cairosvg → rsvg-convert → macOS `sips`, whichever is
  available) and downscaling with Pillow:

  ```sh
  python3 -c "import PIL" # Pillow required; plus cairosvg/rsvg/sips for the SVG step
  scripts/gen-favicon.py
  ```

  If you redraw `assets/favicon.svg`, just re-run the script and commit
  the regenerated outputs together with the SVG.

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
