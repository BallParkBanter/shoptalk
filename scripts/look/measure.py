#!/usr/bin/env python3
"""measure.py list|chat <screenshot.png> [scale]: measure the Homefront look on a Nura VM copy
screenshot (450x1000 at scale 1.25 = a 360 px phone) against the approved sheet's numbers
(docs/mockup-specs/*.md). Finds each part by its colour inside a search box, prints the measured
size in logical px next to the sheet's, PASS within 1.5 px. Exit 1 if anything fails."""
import sys
from PIL import Image

kind, path = sys.argv[1], sys.argv[2]
S = float(sys.argv[3]) if len(sys.argv) > 3 else 1.25
im = Image.open(path).convert("RGB")
W, H = im.size
px = im.load()


def near(c, ref, tol):
    return all(abs(a - b) <= tol for a, b in zip(c, ref))


def bbox(region, ref, tol=18):
    """Bounding box (logical px) of pixels near `ref` inside region (logical px)."""
    x0, y0, x1, y1 = [int(v * S) for v in region]
    xs, ys = [], []
    for y in range(max(0, y0), min(H, y1)):
        for x in range(max(0, x0), min(W, x1)):
            if near(px[x, y], ref, tol):
                xs.append(x)
                ys.append(y)
    if not xs:
        return None
    return (min(xs) / S, min(ys) / S, (max(xs) + 1) / S, (max(ys) + 1) / S)


def over_black(rgba):
    r, g, b, a = rgba
    return (round(r * a), round(g * a), round(b * a))


GREEN = (41, 214, 148)
CHIP = over_black((237, 248, 244, 0.12))
GLASS = over_black((40, 46, 44, 0.85))
COMPOSER = over_black((40, 46, 44, 0.9))
BUBBLE = (30, 35, 34)
results = []


def check(name, got, want, tol=1.5):
    ok = got is not None and abs(got - want) <= tol
    results.append(ok)
    print(f"{'PASS' if ok else 'FAIL'}  {name:42s} sheet {want:6.1f}  measured {'-' if got is None else f'{got:6.1f}'}")


def size(b, axis):
    if b is None:
        return None
    return (b[2] - b[0]) if axis == "w" else (b[3] - b[1])


# The window ends above the copy's gesture bar: 784.5 logical px down a 1000 px (800 logical)
# screen, measured from the composer and search bar (both 15.5 px above the screen edge).
BOTTOM = 784.5
if kind == "list":
    nb = bbox((280, 30, 360, 90), GREEN)
    check("+ button width", size(nb, "w"), 40)
    check("+ button height", size(nb, "h"), 40)
    check("+ button right margin", None if nb is None else 360 - nb[2], 14)
    chip = bbox((0, 85, 110, 135), GREEN)
    check("selected chip (All) height", size(chip, "h"), 29, 2.5)
    check("chips left margin", None if chip is None else chip[0], 14)
    tile = bbox((0, 140, 100, 210), GREEN)
    check("channel tile width", size(tile, "w"), 44)
    check("channel tile height", size(tile, "h"), 44)
    check("row left margin (tile x)", None if tile is None else tile[0], 14)
    tile2 = bbox((0, 205, 100, 270), (41, 166, 214), 30) or bbox((0, 205, 100, 270), (91, 141, 239), 30)
    check("row pitch (tile to tile)", None if (tile is None or tile2 is None) else tile2[1] - tile[1], 62)
    sb = bbox((0, 680, 300, 800), GLASS, 6)
    check("search bar height", size(sb, "h"), 46)
    check("search bar left", None if sb is None else sb[0], 14)
    check("search bar right edge (360-70)", None if sb is None else sb[2], 290)
    check("search bar bottom margin", None if sb is None else BOTTOM - sb[3], 22, 2.5)
    mb = bbox((295, 680, 360, 800), GLASS, 6)
    check("menu button width", size(mb, "w"), 46)
    check("menu button height", size(mb, "h"), 46)
    check("menu button right margin", None if mb is None else 360 - mb[2], 14)
elif kind == "chat":
    tile = None
    for colour in (GREEN, (91, 141, 239), (187, 107, 217), (229, 83, 75), (41, 166, 214), (242, 153, 74), (85, 85, 85)):
        tile = tile or bbox((40, 30, 140, 80), colour, 12)
    check("header tile width", size(tile, "w"), 32)
    check("header tile height", size(tile, "h"), 32)
    rb = bbox((260, 30, 360, 80), CHIP, 10)
    send = bbox((290, 700, 360, 800), GREEN)
    check("send button width", size(send, "w"), 42)
    check("send button height", size(send, "h"), 42)
    check("send button right margin", None if send is None else 360 - send[2], 10)
    check("composer bottom margin", None if send is None else BOTTOM - send[3], 20, 2.5)
    plus = bbox((0, 700, 60, 800), COMPOSER, 6)
    check("+ button width", size(plus, "w"), 42)
    check("+ button left margin", None if plus is None else plus[0], 10)
    field = bbox((60, 700, 300, 800), COMPOSER, 6)
    check("field height", size(field, "h"), 42)
    bub = bbox((40, 120, 340, 260), BUBBLE, 4)
    check("first bubble left (12+32+8)", None if bub is None else bub[0], 52)
    mine = bbox((150, 100, 360, 690), GREEN, 10)
    if mine and size(mine, "w") > 40:
        check("own bubble right margin", 360 - mine[2], 12)
print(f"{sum(results)}/{len(results)} pass")
sys.exit(0 if all(results) else 1)
