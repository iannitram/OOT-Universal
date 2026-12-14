"""Regenerate the authored placeholder Steam artwork in this directory.

Everything is drawn from scratch with simple shapes: a dusk gradient, a pale
disc and a ring of dots. It depicts nothing from any game. Needs Pillow.
Run from anywhere: python3 generate_placeholder_art.py
"""

import math
from pathlib import Path

from PIL import Image, ImageDraw

OUT = Path(__file__).resolve().parent
TOP = (24, 32, 72)
BOTTOM = (96, 52, 110)
DISC = (236, 226, 190)
DOT = (120, 200, 190)
SCALE = 4  # supersampling factor for smooth edges


def gradient(w, h):
    img = Image.new("RGB", (w, h))
    px = img.load()
    for y in range(h):
        t = y / max(h - 1, 1)
        row = tuple(round(TOP[i] + (BOTTOM[i] - TOP[i]) * t) for i in range(3))
        for x in range(w):
            px[x, y] = row
    return img


def emblem(draw, cx, cy, r):
    draw.ellipse([cx - r, cy - r, cx + r, cy + r], fill=DISC)
    ring = r * 1.45
    dot = max(r * 0.09, 1)
    for k in range(12):
        a = 2 * math.pi * k / 12
        x, y = cx + ring * math.cos(a), cy + ring * math.sin(a)
        draw.ellipse([x - dot, y - dot, x + dot, y + dot], fill=DOT)


def make(name, w, h, emblem_scale, transparent=False):
    big_w, big_h = w * SCALE, h * SCALE
    if transparent:
        img = Image.new("RGBA", (big_w, big_h), (0, 0, 0, 0))
    else:
        img = gradient(big_w, big_h).convert("RGBA")
    draw = ImageDraw.Draw(img)
    emblem(draw, big_w / 2, big_h / 2, min(big_w, big_h) * emblem_scale)
    img = img.resize((w, h), Image.LANCZOS)
    if not transparent:
        img = img.convert("RGB")
    img.save(OUT / name, "PNG", optimize=True)


def main():
    make("grid.png", 920, 430, 0.22)
    make("portrait.png", 600, 900, 0.16)
    make("hero.png", 1920, 620, 0.22)
    make("logo.png", 640, 360, 0.22, transparent=True)
    make("icon.png", 256, 256, 0.26)
    for size in (48, 128, 256):
        make(f"hicolor-{size}.png", size, size, 0.26)


if __name__ == "__main__":
    main()
