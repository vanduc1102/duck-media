#!/usr/bin/env python3
"""Regenerate favicon.ico + apple-touch-icon.png from assets/favicon.svg.

Rasterizes the SVG master (1024px) using the first available renderer:
cairosvg (pip install cairosvg) -> rsvg-convert -> macOS `sips`.
Then downscales with Pillow to ICO sizes (16..256) and the 180px
apple-touch-icon (composited opaque; iOS masks the corners itself).

Usage: python3 scripts/gen-favicon.py   (requires Pillow)
"""
import pathlib
import shutil
import subprocess
import sys
import tempfile

ROOT = pathlib.Path(__file__).resolve().parent.parent / "assets"
SVG = ROOT / "favicon.svg"


def render_master(size: int) -> pathlib.Path:
    tmp = pathlib.Path(tempfile.mkdtemp()) / "master.png"
    try:
        import cairosvg

        cairosvg.svg2png(url=str(SVG), write_to=str(tmp), output_width=size, output_height=size)
        return tmp
    except ImportError:
        pass
    if shutil.which("rsvg-convert"):
        subprocess.run(
            ["rsvg-convert", "-w", str(size), "-h", str(size), "-o", str(tmp), str(SVG)],
            check=True,
        )
        return tmp
    if sys.platform == "darwin" and shutil.which("sips"):
        subprocess.run(
            ["sips", "-s", "format", "png", str(SVG), "--out", str(tmp)],
            check=True,
            capture_output=True,
        )
        return tmp
    raise SystemExit(
        "No SVG rasterizer found. Install cairosvg (`pip install cairosvg`), "
        "or librsvg (`rsvg-convert`), and re-run."
    )


def main():
    from PIL import Image

    master_path = render_master(1024)
    master = Image.open(master_path).convert("RGBA")
    sizes = [16, 24, 32, 48, 64, 128, 256]
    imgs = [master.resize((s, s), Image.LANCZOS) for s in sizes]
    imgs[-1].save(
        ROOT / "favicon.ico",
        format="ICO",
        sizes=[(s, s) for s in sizes],
        append_images=imgs[:-1],
    )
    # Apple touch icon: opaque square (dark teal sampled from the artwork bg).
    apple = Image.new("RGBA", (180, 180), (11, 77, 71, 255))
    small = master.resize((180, 180), Image.LANCZOS)
    apple.alpha_composite(small)
    apple.convert("RGB").save(ROOT / "apple-touch-icon.png")
    print("wrote favicon.ico", sizes, "and apple-touch-icon.png from", SVG.name)


if __name__ == "__main__":
    main()
