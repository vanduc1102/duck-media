#!/usr/bin/env python3
"""Regenerate favicon.ico + apple-touch-icon.png from the duck+play drawing.

Shapes mirror assets/favicon.svg (256px coordinate space) drawn at 1024px
and downscaled. Requires Pillow: python3 -c "import PIL"
"""
import pathlib
from PIL import Image, ImageDraw

ROOT = pathlib.Path(__file__).resolve().parent.parent / "assets"
S = 1024


def draw(size: int) -> Image.Image:
    img = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    d = ImageDraw.Draw(img)
    k = S / 256.0

    def p(x, y):
        return (x * k, y * k)

    d.rounded_rectangle([0, 0, S - 1, S - 1], radius=52 * k, fill=(15, 118, 110, 255))
    d.polygon([p(184, 128), p(218, 98), p(206, 160)], fill=(251, 191, 36, 255))
    d.ellipse([p(128 - 74, 162 - 54), p(128 + 74, 162 + 54)], fill=(251, 191, 36, 255))
    d.ellipse([p(90 - 46, 96 - 46), p(90 + 46, 96 + 46)], fill=(251, 191, 36, 255))
    d.polygon([p(52, 84), p(10, 100), p(54, 118)], fill=(249, 115, 22, 255))
    d.ellipse([p(80 - 7.5, 88 - 7.5), p(80 + 7.5, 88 + 7.5)], fill=(17, 24, 39, 255))
    d.polygon([p(118, 140), p(118, 186), p(158, 163)], fill=(255, 255, 255, 255))
    return img.resize((size, size), Image.LANCZOS)


def main():
    sizes = [16, 24, 32, 48, 64, 128, 256]
    imgs = [draw(s) for s in sizes]
    imgs[-1].save(
        ROOT / "favicon.ico",
        format="ICO",
        sizes=[(s, s) for s in sizes],
        append_images=imgs[:-1],
    )
    draw(180).convert("RGB").save(ROOT / "apple-touch-icon.png")
    print("wrote favicon.ico", sizes, "and apple-touch-icon.png")


if __name__ == "__main__":
    main()
