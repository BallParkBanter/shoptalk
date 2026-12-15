#!/usr/bin/env python3
"""make-icon.py [--body-width W] [--glow SIGMA] out.svg: the Shoptalk app icon, Bo's pick S4 "job-site
radio, frosted glass" (shoptalk #7, mockups/2026-12-07-icons/icons/S4-job-site-radio-frosted.svg on the
mockups/icon-7 branch), redrawn from its own parts so it can fill the 512 canvas:

- the whole drawing (signal arcs at the top to the glow under the body) is scaled to the full height
  with a 3% margin top and bottom, and centered; the original ran from y=9 to a glow cut off at y=511;
- the glow under the body is tighter (blur 26 -> 12) so it ends inside the canvas;
- the body is 272 wide instead of 232 (same height, corner radius, parts and colors): it reads
  better at 64 px and fills more of the square (Bo asked "is it as big as it can be?").
The shipped icon is: make-icon.py data/icons/hicolor/scalable/apps/<APP_ID>.svg (the defaults).
Coordinates below are the original's (a 512 canvas); one transform does the fitting."""
import argparse

p = argparse.ArgumentParser()
p.add_argument("--body-width", type=float, default=272)
p.add_argument("--glow", type=float, default=12)
p.add_argument("--margin", type=float, default=0.03)
p.add_argument("out")
a = p.parse_args()

W = a.body_width
x0, x1 = 256 - W / 2, 256 + W / 2          # body left / right
top, bot, r = 120, 484, 56                 # body top / bottom / corner radius
ant = x0 + 54                              # antenna x (original 194 = 140 + 54)
arc = ant + 50                             # arcs' center x (original 244)
body = (f"M{x0+r} {top} H{x1-r} A{r} {r} 0 0 1 {x1} {top+r} V{bot-r} A{r} {r} 0 0 1 {x1-r} {bot} "
        f"H{x0+r} A{r} {r} 0 0 1 {x0} {bot-r} V{top+r} A{r} {r} 0 0 1 {x0+r} {top} Z")

def draw(tx, ty, s, size=512):
    return f'''<svg xmlns="http://www.w3.org/2000/svg" width="{size}" height="{size}" viewBox="0 0 {size} {size}">
<defs><linearGradient id="hl" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#fff" stop-opacity=".34"/><stop offset=".55" stop-color="#fff" stop-opacity="0"/></linearGradient><filter id="glow" x="-40%" y="-40%" width="180%" height="180%"><feGaussianBlur stdDeviation="{a.glow}"/></filter></defs>
<g transform="translate({tx:.2f} {ty:.2f}) scale({s:.5f})">
<path d="{body}" fill="#1C58D9" opacity=".8" filter="url(#glow)"/>
<path d="M{ant} {top} V34" stroke="#FFBC1F" stroke-width="26" stroke-linecap="round"/>
<path d="M{arc} 58 a40 40 0 0 1 40 40 M{arc} 18 a80 80 0 0 1 80 80" fill="none" stroke="#5D89EA" stroke-width="18" stroke-linecap="round"/>
<rect x="{x0-28}" y="196" width="28" height="80" rx="10" fill="#FFBC1F"/>
<path d="{body}" fill="#1E325C" fill-opacity="0.62"/>
<path d="{body}" fill="url(#hl)"/>
<path d="{body}" fill="none" stroke="#fff" stroke-opacity="0.5" stroke-width="6" stroke-linejoin="round"/>
<path d="{body}" fill="none" stroke="#FFBC1F" stroke-width="10" opacity=".9"/>
<path d="M{x0+56} 196 H{x1-56} M{x0+56} 236 H{x1-56} M{x0+56} 276 H{x1-56}" stroke="#FFBC1F" stroke-width="16" stroke-linecap="round"/>
<circle cx="256" cy="382" r="46" fill="none" stroke="#FFBC1F" stroke-width="18"/>
<circle cx="256" cy="382" r="12" fill="#5D89EA"/>
</g></svg>
'''


# Where the drawing actually paints (alpha above 8 of 255, which is where the glow stops being
# visible), measured on a large canvas so nothing is cut, then placed: full height less the
# margin, centered both ways.
import subprocess, tempfile
from PIL import Image

with tempfile.TemporaryDirectory() as tmp:
    open(f"{tmp}/m.svg", "w").write(draw(512, 512, 1, 1536))
    subprocess.run(["rsvg-convert", "-o", f"{tmp}/m.png", f"{tmp}/m.svg"], check=True)
    alpha = Image.open(f"{tmp}/m.png").convert("RGBA").split()[3]
    l, t, r_, b = alpha.point(lambda v: 255 if v > 8 else 0).getbbox()
x_lo, x_hi, y_lo, y_hi = l - 512, r_ - 512, t - 512, b - 512
avail = 512 * (1 - 2 * a.margin)
s = min(avail / (y_hi - y_lo), avail / (x_hi - x_lo))
tx = 256 - s * (x_lo + x_hi) / 2
ty = 256 - s * (y_lo + y_hi) / 2
open(a.out, "w").write(draw(tx, ty, s))
print(f"body {W:.0f} wide: scale {s:.3f}, paints {s*(x_hi-x_lo):.0f} x {s*(y_hi-y_lo):.0f} px of 512")
