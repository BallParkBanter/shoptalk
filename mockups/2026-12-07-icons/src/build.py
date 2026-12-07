#!/usr/bin/env python3
"""Build an icon-directions review page (encore #15, shoptalk #7, coda #11).

usage: build.py <src dir with directions.py> <out dir>
Writes <out>/index.html (the review page), <out>/sheet.html (contact sheet of the newest round),
<out>/icons/*.svg, <out>/real/*.svg (Bo's other app icons) and fonts. Also writes every candidate SVG
back to <src>/../icons/. Same file in all three repos; the theme is picked by APP["key"].

directions.py provides APP and D (round 1 list). Optional:
  R2 = dict(words, intro, pick, pick_why, groups=[dict(title, note, original=(svg, label) or None, items=[...])],
            r1_summary)   -> round 2 goes on top, round 1 folds under a <details>.
  NEIGHBORS = [(key, label, svg path or None)]  -> the real apps shown on the grid (None = live copy).
"""
import html, os, shutil, sys

SRC, OUT = sys.argv[1], sys.argv[2]
sys.path.insert(0, SRC)
import directions as d  # noqa: E402

A = d.APP
R2 = getattr(d, "R2", None)
HOME = os.path.expanduser("~")
REAL_DIR = f"{HOME}/projects/encore/mockups/2026-12-07-colors/src/icons"   # copies of every app's live icon
WALL = f"{HOME}/projects/encore/mockups/2026-12-06-first-version/src/silk-blur.png"
FIG = f"{HOME}/projects/nura-design/mockups/auth-looks/img"
LIB = "/usr/share/fonts/opentype/linux-libertine"
DEFAULT_REAL = [("huddle", "Huddle"), ("coda", "Coda"), ("backroom", "Backroom"), ("homebase", "Homebase"),
                ("family", "Family"), ("reel", "Reel"), ("notebook", "Notebook"), ("shoebox", "Shoebox"),
                ("waypoint", "Waypoint"), ("vault", "Vault"), ("reprise", "Reprise"), ("homefront", "Settings")]
NEIGH = getattr(d, "NEIGHBORS", [(k, n, None) for k, n in DEFAULT_REAL])

THEME = {
    "encore": dict(bg="#2B1309", ink="#FFF4EA", soft="#E9C9AE", line="rgba(243,199,166,.22)",
                   card="#3A1B0E", paper="#FFF4EA", paper_ink="#2B1309", accent="#C8692E", tag_bg="#F3C7A6",
                   tag_ink="#2B1309", display="'Libertine Display', 'Linux Libertine Display O', Georgia, serif",
                   letter_font="'Libertine Display', Georgia, serif",
                   title="Encore needs a face", sub="Round 2: Coda's icon, poured in copper"),
    "shoptalk": dict(bg="#1E325C", ink="#FFFFFF", soft="#C9D6F2", line="rgba(93,137,234,.35)",
                     card="#243C6E", paper="#FFFFFF", paper_ink="#1E325C", accent="#1C58D9", tag_bg="#FFBC1F",
                     tag_ink="#1E325C", display="Figtree, sans-serif", letter_font="Figtree, sans-serif",
                     title="Shoptalk gets its own icon", sub="Round 2: your three favorites, under glass"),
    # Coda: a record-sleeve plum instead of the app's pure black, so the coral reads warm, not neon.
    "coda": dict(bg="#24111C", ink="#FFF1EC", soft="#E8BFB4", line="rgba(255,107,74,.28)",
                 card="#33182A", paper="#FFE9E3", paper_ink="#24111C", accent="#FF6B4A", tag_bg="#FF6B4A",
                 tag_ink="#24111C", display="Figtree, sans-serif", letter_font="Figtree, sans-serif",
                 title="Coda should look like music", sub="Ten icon directions in Coda's coral"),
}[A["key"]]

for sub in ("icons", "real", "fonts"):
    os.makedirs(f"{OUT}/{sub}", exist_ok=True)
repo_icons = os.path.join(SRC, "..", "icons")
os.makedirs(repo_icons, exist_ok=True)


def slug(x):
    return f"{x['letter']}-{x['name'].lower().replace(' ', '-').replace(',', '').replace('/', '-')}"


R2_ITEMS = [x for g in R2["groups"] for x in g["items"]] if R2 else []
for x in list(d.D) + R2_ITEMS:
    open(f"{OUT}/icons/{x['letter']}.svg", "w").write(x["svg"])
    open(f"{repo_icons}/{slug(x)}.svg", "w").write(x["svg"])
if R2:
    for i, g in enumerate(R2["groups"]):
        if g.get("original"):
            open(f"{OUT}/icons/orig{i}.svg", "w").write(g["original"][0])
for k, _, path in NEIGH:
    shutil.copy(path or f"{REAL_DIR}/{k}.svg", f"{OUT}/real/{k}.svg")
shutil.copy(WALL, f"{OUT}/wall-dark.png")
for f in ("Figtree-Regular.ttf", "Figtree-SemiBold.ttf", "Figtree-Bold.ttf"):
    shutil.copy(f"{FIG}/{f}", f"{OUT}/fonts/{f}")
shutil.copy(f"{LIB}/LinLibertine_DR.otf", f"{OUT}/fonts/LinLibertine_DR.otf")

e = html.escape
T = THEME
LIGHT = "linear-gradient(165deg, #F6F1E9, #DCE5EE 60%, #E8D9CA)"

CSS = f"""
@font-face {{ font-family: Figtree; src: url(fonts/Figtree-Regular.ttf); font-weight: 400; }}
@font-face {{ font-family: Figtree; src: url(fonts/Figtree-SemiBold.ttf); font-weight: 600; }}
@font-face {{ font-family: Figtree; src: url(fonts/Figtree-Bold.ttf); font-weight: 700; }}
@font-face {{ font-family: 'Libertine Display'; src: url(fonts/LinLibertine_DR.otf); }}
* {{ box-sizing: border-box; }}
html {{ -webkit-text-size-adjust: 100%; }}
body {{ margin: 0; background: {T['bg']}; color: {T['ink']}; font: 16px/1.5 Figtree, sans-serif; }}
main {{ max-width: 1180px; margin: 0 auto; padding: 22px 16px 60px; }}
h1 {{ font-family: {T['display']}; font-weight: 400; font-size: clamp(34px, 7vw, 60px); line-height: 1.02;
      margin: 6px 0 4px; letter-spacing: -.01em; }}
.shoptalk h1, .coda h1 {{ font-weight: 700; letter-spacing: -.02em; }}
.coda h1 {{ letter-spacing: -.035em; }}
.sub {{ color: {T['soft']}; margin: 0 0 18px; font-size: 17px; }}
.ctx {{ background: {T['paper']}; color: {T['paper_ink']}; border-radius: 6px; padding: 16px 18px; max-width: 760px; }}
.ctx p {{ margin: 0 0 10px; }} .ctx p:last-child {{ margin: 0; }}
.ctx b {{ font-weight: 700; }}
.ctx blockquote {{ margin: 4px 0 10px; padding: 0 0 0 12px; border-left: 4px solid {T['accent']}; font-style: italic; }}
.ctx a {{ color: {T['paper_ink']}; }}
h2 {{ font-family: {T['display']}; font-weight: 400; font-size: 30px; margin: 34px 0 6px; }}
.shoptalk h2, .coda h2 {{ font-weight: 700; font-size: 26px; }}
h3.grp {{ font-size: 21px; margin: 26px 0 4px; }}
.note {{ color: {T['soft']}; max-width: 760px; margin: 0 0 14px; }}
.note a, .foot a {{ color: {T['ink']}; }}
.phones {{ display: flex; gap: 16px; overflow-x: auto; padding-bottom: 8px; scroll-snap-type: x mandatory; }}
.phone {{ flex: 0 0 360px; scroll-snap-align: start; margin: 0; }}
.phone figcaption {{ font-size: 14px; color: {T['soft']}; margin-top: 6px; }}
.screen {{ position: relative; width: 360px; height: 800px; border-radius: 28px; overflow: hidden; }}
.screen.dark {{ background: url(wall-dark.png) center/cover; }}
.screen.light {{ background: radial-gradient(120% 70% at 20% 10%, #FBF7F0 0%, #EEE6DA 45%, transparent 70%),
               linear-gradient(165deg, #F6F1E9 0%, #DCE5EE 55%, #E8D9CA 100%); }}
.sb {{ position: absolute; top: 8px; left: 0; right: 0; text-align: center; font: 700 17px Figtree; color: #fff; }}
.light .sb {{ color: #1C1C1C; }}
.search {{ position: absolute; top: 53px; left: 16px; right: 16px; height: 40px; border-radius: 20px;
          background: rgba(0,0,0,.55); color: rgba(255,255,255,.55); font: 15px Figtree; padding: 9px 0 0 46px; }}
.light .search {{ background: rgba(255,255,255,.7); color: rgba(0,0,0,.45); }}
.search::before {{ content: ""; position: absolute; left: 17px; top: 11px; width: 12px; height: 12px;
                  border: 2.5px solid currentColor; border-radius: 50%; }}
.grid {{ position: absolute; top: 112px; left: 0; right: 0; display: grid; grid-template-columns: repeat(4, 90px);
        row-gap: 14px; }}
.app {{ text-align: center; font: 13px/1.2 Figtree; color: #fff; text-shadow: 0 1px 3px rgba(0,0,0,.6); }}
.light .app {{ color: #1C1C1C; text-shadow: none; }}
.app img {{ width: 64px; height: 64px; display: block; margin: 0 auto 6px; }}
.app.cand span {{ font-weight: 700; }}
.dirs {{ display: grid; grid-template-columns: repeat(auto-fill, minmax(360px, 1fr)); gap: 18px; margin-top: 10px; }}
.dir {{ background: {T['card']}; border-radius: 6px; padding: 14px; border: 1px solid {T['line']}; }}
.dir.pick {{ outline: 3px solid {T['tag_bg']}; outline-offset: 2px; }}
.dir header {{ display: flex; align-items: baseline; gap: 12px; }}
.letter {{ font-family: {T['letter_font']}; font-size: 54px; line-height: .9; color: {T['tag_bg']}; min-width: 36px; }}
.shoptalk .letter, .coda .letter {{ font-weight: 700; font-size: 44px; }}
.dir h4 {{ margin: 0; font-size: 20px; font-weight: 700; }}
.style {{ font-size: 14px; color: {T['soft']}; }}
.idea {{ margin: 8px 0 10px; }}
.mypick {{ background: {T['tag_bg']}; color: {T['tag_ink']}; border-radius: 4px; padding: 6px 10px; font-size: 14.5px; margin: 0 0 10px; }}
.big {{ display: grid; grid-template-columns: 1fr 1fr; gap: 8px; }}
.big div {{ aspect-ratio: 1; border-radius: 4px; display: grid; place-items: center; }}
.big img {{ width: 78%; height: 78%; }}
.big .d {{ background: url(wall-dark.png) center/cover; }}
.big .l {{ background: {LIGHT}; }}
.strip {{ margin-top: 8px; border-radius: 4px; display: grid; grid-template-columns: repeat(4, 1fr); padding: 12px 0 8px; }}
.strip.d {{ background: url(wall-dark.png) center 30%/cover; }}
.strip.l {{ background: {LIGHT}; }}
.strip.l .app {{ color: #1C1C1C; text-shadow: none; }}
.lbl {{ font-size: 13px; color: {T['soft']}; margin-top: 8px; }}
.cmp {{ border-radius: 6px; overflow: hidden; max-width: 760px; }}
.cmp .row {{ display: grid; grid-auto-flow: column; grid-auto-columns: 1fr; padding: 12px 4px 8px; }}
.cmp .row.d {{ background: url(wall-dark.png) center/cover; }}
.cmp .row.l {{ background: {LIGHT}; }}
.cmp .row.l .app {{ color: #1C1C1C; text-shadow: none; }}
.cmp .app img {{ width: min(112px, 18vw); height: min(112px, 18vw); }}
details.r1 {{ margin-top: 40px; border-top: 1px solid {T['line']}; padding-top: 8px; }}
details.r1 > summary {{ cursor: pointer; font-family: {T['display']}; font-size: 26px; padding: 8px 0; }}
.shoptalk details.r1 > summary, .coda details.r1 > summary {{ font-weight: 700; font-size: 22px; }}
details.r1 > summary:focus-visible, a:focus-visible {{ outline: 3px solid {T['tag_bg']}; outline-offset: 2px; }}
.foot {{ margin-top: 36px; font-size: 14px; color: {T['soft']}; max-width: 760px; }}
@media (max-width: 420px) {{ .dirs {{ grid-template-columns: 1fr; }} main {{ padding: 16px 10px 40px; }} }}
"""


def app_cell(src, label, cand=False):
    return f'<div class="app{" cand" if cand else ""}"><img src="{src}" alt=""><span>{e(label)}</span></div>'


def phones(cands, caption_extra=""):
    """cands: list of (src, label). Interleave with the real apps, 24 slots max (6 rows of 4)."""
    real = NEIGH[:max(0, 24 - len(cands))]
    cells, ri = [], 0
    for src, label in cands:
        if ri < len(real):
            k, n, _ = real[ri]; ri += 1
            cells.append(app_cell(f"real/{k}.svg", n))
        cells.append(app_cell(src, label, True))
    cells += [app_cell(f"real/{k}.svg", n) for k, n, _ in real[ri:]]
    out = []
    for kind, cap in (("dark", "Your silk wallpaper"), ("light", "A light wallpaper (made up)")):
        out.append(f'<figure class="phone"><div class="screen {kind}"><div class="sb">Dec 7&nbsp;&nbsp;&nbsp;2:18 PM</div>'
                   f'<div class="search">Search apps...</div><div class="grid">{"".join(cells)}</div></div>'
                   f'<figcaption>{cap}, 360 x 800, icons at 64 px{caption_extra}</figcaption></figure>')
    return f'<div class="phones">{"".join(out)}</div>'


def strip(x, kind, i):
    nb = (NEIGH[(i * 3) % len(NEIGH):] + NEIGH)[:3]
    cells = [app_cell(f"real/{k}.svg", n) for k, n, _ in nb]
    cells.insert(1, app_cell(f"icons/{x['letter']}.svg", A["name"], True))
    return f'<div class="strip {kind}">{"".join(cells)}</div>'


def card(x, i, pick, pick_why):
    is_pick = x["letter"] == pick
    return (f'<article class="dir{" pick" if is_pick else ""}" id="{x["letter"]}"><header><span class="letter">{x["letter"]}</span>'
            f'<div><h4>{e(x["name"])}</h4><div class="style">{e(x["style"])}</div></div></header>'
            f'<p class="idea">{e(x["idea"])}</p>'
            + (f'<p class="mypick"><b>My pick.</b> {e(pick_why)}</p>' if is_pick else "")
            + f'<div class="big"><div class="d"><img src="icons/{x["letter"]}.svg" alt="{e(x["name"])} on a dark wallpaper"></div>'
            f'<div class="l"><img src="icons/{x["letter"]}.svg" alt="{e(x["name"])} on a light wallpaper"></div></div>'
            f'<div class="lbl">Real size, next to your apps</div>{strip(x, "d", i)}{strip(x, "l", i)}</article>')


def label(x):
    return f"{x['letter']} {x.get('short', x['name'])}"


gitea = f"https://gitea.apps.bray.house/bobray/{A['repo']}/issues/{A['issue']}"
mask_note = (f"Phosh draws each app's SVG exactly as drawn: no rounded-square mask is forced on it. The Settings gear "
             f"on your app grid is already a bare gear with no tile, and Huddle is a bare bubble. So {e(A['name'])} can "
             f"be any shape. The sizes here are the phone's: 64 px icons on a 360 x 800 screen (measured from a phone "
             f"screenshot, where Coda's icon is 128 pixels at 2x).")
neigh_note = getattr(d, "NEIGHBORS_NOTE", "")

r1_cands = [(f"icons/{x['letter']}.svg", label(x)) for x in d.D]
r1_html = (f'<h2>On your home screen</h2><p class="note">{mask_note} {e(neigh_note)}</p>{phones(r1_cands)}'
           f'<h2>The ten directions</h2><p class="note">Each one is a real SVG drawn by hand for this page, ready to become '
           f'the app icon. Bold labels on the home screens above match these cards.</p>'
           f'<div class="dirs">{"".join(card(x, i, A["pick"], A["pick_why"]) for i, x in enumerate(d.D))}</div>')

if R2:
    r2_cands = []
    for i, g in enumerate(R2["groups"]):
        if g.get("original") and R2.get("originals_on_grid"):
            r2_cands.append((f"icons/orig{i}.svg", g["original"][1]))
        r2_cands += [(f"icons/{x['letter']}.svg", label(x)) for x in g["items"]]
    groups_html, n = [], 0
    for i, g in enumerate(R2["groups"]):
        row = []
        if g.get("original"):
            row.append((f"icons/orig{i}.svg", g["original"][1]))
        row += [(f"icons/{x['letter']}.svg", x["letter"]) for x in g["items"]]
        cmp = "".join(f'<div class="row {k}">{"".join(app_cell(s, l, s.endswith("/" + l + ".svg")) for s, l in row)}</div>' for k in ("d", "l"))
        cards = "".join(card(x, n + j, R2["pick"], R2["pick_why"]) for j, x in enumerate(g["items"]))
        n += len(g["items"])
        groups_html.append(f'<h3 class="grp">{e(g["title"])}</h3><p class="note">{e(g["note"])}</p>'
                           f'<div class="cmp">{cmp}</div><div class="dirs">{cards}</div>')
    body = (f'<section class="ctx">'
            f'<p><b>What this is:</b> round 2 of the {e(A["name"])} app icon (<a href="{gitea}">{A["repo"]} #{A["issue"]}</a>). Drawings only; nothing is built or installed.</p>'
            f'<p><b>Your words:</b></p><blockquote>{e(R2["words"])}</blockquote>'
            f'<p><b>What I did:</b> {e(R2["intro"])}</p>'
            f'<p><b>How to read it:</b> your home screen first (swipe for the light wallpaper), then a side-by-side row, then one card per option, big and at real size. My pick has a thick outline and a note saying why. Round 1 is folded at the bottom.</p>'
            f'<p><b>What I need from you:</b> answer with a label, like {e(R2["example"])}. Mixing is fine too.</p></section>'
            f'<h2>Round 2 on your home screen</h2><p class="note">{mask_note} {e(neigh_note)}</p>{phones(r2_cands)}'
            f'<h2>Round 2 options</h2>{"".join(groups_html)}'
            f'<details class="r1"><summary>{e(R2["r1_summary"])}</summary>'
            f'<section class="ctx" style="margin-top:8px"><p><b>Round 1 words:</b></p><blockquote>{e(A["words"])}</blockquote>'
            f'<p><b>The name:</b> {e(A["meaning"])}</p></section>{r1_html}</details>')
else:
    body = (f'<section class="ctx">'
            f'<p><b>What this is:</b> ten different ideas for the {e(A["name"])} app icon (<a href="{gitea}">{A["repo"]} #{A["issue"]}</a>). Drawings only; nothing is built or installed.</p>'
            f'<p><b>Your words:</b></p><blockquote>{e(A["words"])}</blockquote>'
            f'<p><b>The name:</b> {e(A["meaning"])}</p>'
            f'<p><b>How to read it:</b> first your home screen with all ten sitting among your real apps (swipe for the light wallpaper). Then one card per idea: big on dark and light, and at real size in a row of your apps. My pick has a thick outline and a note saying why.</p>'
            f'<p><b>What I need from you:</b> answer with a label, like {e(A.get("example", "C"))}. "C3 but rounder" or "mix two" works too.</p>'
            f'</section>{r1_html}')

colors = {"shoptalk": " (Mattermost's button blue, Denim and Marigold, shoptalk #6)",
          "encore": " (burnt copper, encore #1)", "coda": " (Coda's coral accent from crates/coda/src/style.css)"}[A["key"]]
page = f"""<!doctype html><html lang="en"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>{e(A['name'])} icon directions</title><style>{CSS}</style></head>
<body class="{A['key']}"><main>
<h1>{e(T['title'])}</h1><p class="sub">{e(T['sub'])}</p>
{body}
<p class="foot">Sources: <code>mockups/2026-12-07-icons/</code> in the {A['repo']} repo (directions.py draws every icon, build.py makes this page). Neighbor icons are the live icons from each app's repo. Colors: {e(A['accent'])} with {e(A['pressed'])} and {e(A['tint'])}{colors}.</p>
</main></body></html>"""
open(f"{OUT}/index.html", "w").write(page)

# Contact sheet of the newest round.
if R2:
    tiles = []
    for i, g in enumerate(R2["groups"]):
        if g.get("original"):
            tiles.append((f"icons/orig{i}.svg", g["original"][1], False, True))
        tiles += [(f"icons/{x['letter']}.svg", f"{x['letter']} {x['name']}", x["letter"] == R2["pick"], False) for x in g["items"]]
    cols = R2.get("sheet_cols", 5)
    head = f"{A['name']} icon, round 2 ({A['repo']} #{A['issue']})"
else:
    tiles = [(f"icons/{x['letter']}.svg", f"{x['letter']} {x['name']}", x["letter"] == A["pick"], False) for x in d.D]
    cols = 5
    head = f"{A['name']} icon directions ({A['repo']} #{A['issue']})"
cells = "".join(
    f'<div class="c{" pk" if pk else ""}{" og" if og else ""}"><div class="bd"><img src="{s}"></div>'
    f'<div class="bl"><img src="{s}"><img src="{s}" class="s"></div>'
    f'<div class="t">{e(t)}{" (my pick)" if pk else ""}{" (for comparison)" if og else ""}</div></div>' for s, t, pk, og in tiles)
sheet = f"""<!doctype html><html><head><meta charset="utf-8"><style>{CSS}
body {{ width: 1600px; padding: 26px 30px; }}
.sh {{ display: grid; grid-template-columns: repeat({cols}, 1fr); gap: 18px; margin-top: 14px; }}
.c {{ background: {T['card']}; border-radius: 6px; padding: 10px; }}
.c.pk {{ outline: 4px solid {T['tag_bg']}; }}
.c.og {{ opacity: .8; }}
.bd {{ background: url(wall-dark.png) center/cover; border-radius: 4px; height: {1400 // cols - 50}px; display: grid; place-items: center; }}
.bd img {{ width: 78%; max-width: 190px; aspect-ratio: 1; }}
.bl {{ margin-top: 6px; background: {LIGHT}; border-radius: 4px; height: 92px;
      display: flex; align-items: center; justify-content: center; gap: 22px; }}
.bl img {{ width: 64px; height: 64px; }} .bl img.s {{ width: 32px; height: 32px; }}
.t {{ margin-top: 6px; font-size: 19px; font-weight: 600; }}
h1 {{ font-size: 44px; margin: 0; }}
</style></head><body class="{A['key']}"><h1>{e(head)}</h1>
<p class="sub" style="margin:4px 0 0">Big on your dark wallpaper; 64 px and 32 px on a light one. Answer with a label. Page: http://100.105.133.14:{A['port']}/</p>
<div class="sh">{cells}</div></body></html>"""
open(f"{OUT}/sheet.html", "w").write(sheet)
print(f"wrote {OUT}/index.html, sheet.html, {len(d.D) + len(R2_ITEMS)} icons")
