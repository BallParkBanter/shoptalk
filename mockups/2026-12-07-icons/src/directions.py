# Shoptalk icon directions (shoptalk #7). Each entry: letter, name, one-line idea, style, svg body (512 x 512).
# Every shape is drawn here by hand: no fonts, no clip art, nothing from Mattermost's logo or Matras's icon.
# Colors only come from Mattermost's palette (shoptalk #6). Run build.py to write the .svg files and the page.
import math

APP = dict(
    key="shoptalk", name="Shoptalk", issue=7, repo="shoptalk", port=8772,
    accent="#1C58D9", pressed="#1E325C", tint="#FFBC1F",
    words="I need icon options for Shoptalk... that icon does not belong to me... that's the icon for Matras.",
    meaning=("Shop talk is the work chat between people in the same trade. The icon borrows Mattermost's colors "
             "(button blue, Denim, Marigold) but none of its logo, and none of Matras's mattress."),
    pick="F",
    pick_why=("The hex nut says \"trade\" before it says \"chat\", it is a shape no other app on your phone has, and "
              "it can't be mistaken for Huddle's red bubble or for Mattermost's round logo."),
)

B, DN, M, L = "#1C58D9", "#1E325C", "#FFBC1F", "#5D89EA"
DARK, WHITE = "#101B33", "#FFFFFF"

def svg(body, defs=""):
    return ('<svg xmlns="http://www.w3.org/2000/svg" width="512" height="512" viewBox="0 0 512 512">'
            f'<defs>{defs}</defs>{body}</svg>\n')

def bubble(x0, y0, x1, y1, r, tail):
    """Rounded rectangle with a tail. tail = 'bl' or 'br'."""
    if tail == "bl":
        return (f"M{x0+r} {y0} H{x1-r} Q{x1} {y0} {x1} {y0+r} V{y1-r} Q{x1} {y1} {x1-r} {y1} "
                f"H{x0+r*1.6} L{x0-r*0.1} {y1+r*0.9} L{x0+r*0.35} {y1-r*0.2} Q{x0} {y1-r*0.5} {x0} {y1-r} V{y0+r} Q{x0} {y0} {x0+r} {y0} Z")
    return (f"M{x0+r} {y0} H{x1-r} Q{x1} {y0} {x1} {y0+r} V{y1-r} Q{x1} {y1-r*0.5} {x1-r*0.35} {y1-r*0.2} "
            f"L{x1+r*0.1} {y1+r*0.9} L{x1-r*1.6} {y1} H{x0+r} Q{x0} {y1} {x0} {y1-r} V{y0+r} Q{x0} {y0} {x0+r} {y0} Z")

def dots(cx, cy, gap, r, fill):
    return "".join(f'<circle cx="{cx+(i-1)*gap}" cy="{cy}" r="{r}" fill="{fill}"/>' for i in range(3))

def hexagon(cx, cy, r, rot=0):
    pts = " ".join(f"{cx+r*math.cos(math.radians(60*i+rot)):.1f},{cy+r*math.sin(math.radians(60*i+rot)):.1f}" for i in range(6))
    return pts

D = []

# A. Two bubbles ------------------------------------------------------------------------------------
front = bubble(176, 214, 466, 414, 66, "br")
D.append(dict(letter="A", short="Bubbles", name="Back and forth", style="Shape: two speech bubbles, no tile",
    idea="Two bubbles overlapping, one talking, one answering. Three Marigold dots: someone is typing.",
    svg=svg(
        f'<path d="{bubble(46, 70, 332, 270, 66, "bl")}" fill="{DN}" mask="url(#cut)"/>'
        f'<path d="M98 140 H270 M98 190 H220" stroke="{L}" stroke-width="22" stroke-linecap="round" mask="url(#cut)"/>'
        f'<path d="{front}" fill="url(#g)"/>' + dots(321, 314, 64, 24, M),
        f'<mask id="cut"><rect width="512" height="512" fill="#fff"/><path d="{front}" fill="#000" stroke="#000" stroke-width="36" stroke-linejoin="round"/></mask>'
        f'<linearGradient id="g" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#3A72EC"/><stop offset="1" stop-color="{B}"/></linearGradient>')))

# B. Shop sign --------------------------------------------------------------------------------------
D.append(dict(letter="B", short="Sign", name="Shop sign", style="Emblem: a hanging sign",
    idea="The sign over a workshop door, hanging from an iron bracket. The sign is a chat bubble.",
    svg=svg(
        f'<g transform="translate(-6 30) scale(1.04)">'
        f'<rect x="28" y="38" width="30" height="110" rx="10" fill="{L}"/>'
        f'<path d="M50 62 H470" stroke="{L}" stroke-width="22" stroke-linecap="round"/>'
        f'<path d="M58 96 C120 96 120 64 170 64" fill="none" stroke="{L}" stroke-width="12" stroke-linecap="round"/>'
        f'<g transform="rotate(-4 290 70)">'
        f'<path d="M140 72 V150 M420 72 V150" stroke="{L}" stroke-width="10" stroke-dasharray="14 8"/>'
        f'<rect x="96" y="146" width="370" height="250" rx="34" fill="{DN}"/>'
        f'<rect x="114" y="164" width="334" height="214" rx="22" fill="none" stroke="{M}" stroke-width="10"/>'
        f'<path d="{bubble(186, 214, 376, 318, 44, "bl")}" fill="{M}"/>' + dots(281, 266, 46, 15, DN) +
        f'</g></g>')))

# C. S monogram -------------------------------------------------------------------------------------
S = "M372 132 C340 82 156 70 150 170 C144 262 364 236 364 344 C364 446 176 452 136 392"
D.append(dict(letter="C", short="The S", name="The S", style="Letterform: the whole icon is the letter",
    idea="A fat S drawn like a ribbon. Its tail ends in a speech-bubble point, its head in a Marigold spark.",
    svg=svg(
        f'<path d="{S}" fill="none" stroke="{DARK}" stroke-width="96" stroke-linecap="round" transform="translate(0 12)" opacity=".5"/>'
        f'<path d="M150 360 L86 470 L210 420 Z" fill="{DN}" stroke="{DN}" stroke-width="18" stroke-linejoin="round"/>'
        f'<path d="{S}" fill="none" stroke="url(#g)" stroke-width="96" stroke-linecap="round"/>'
        f'<path d="{S}" fill="none" stroke="#fff" stroke-width="10" stroke-linecap="round" opacity=".3" transform="translate(-10 -10)"/>'
        f'<circle cx="410" cy="96" r="30" fill="{M}"/><path d="M410 30 V56 M410 136 V162 M344 96 H370 M450 96 H476" stroke="{M}" stroke-width="14" stroke-linecap="round"/>',
        f'<linearGradient id="g" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="{L}"/><stop offset=".55" stop-color="{B}"/><stop offset="1" stop-color="{DN}"/></linearGradient>')))

# D. Tape measure -----------------------------------------------------------------------------------
ticks = "".join(f'<path d="M{x} 350 V{368 if i % 2 else 380}" stroke="{DN}" stroke-width="5"/>' for i, x in enumerate(range(330, 460, 16)))
D.append(dict(letter="D", short="Tape", name="Tape measure", style="Playful object, flat",
    idea="Every trade owns one. The window on the case is a chat bubble, the tape is pulled out to talk.",
    svg=svg(
        f'<rect x="300" y="340" width="168" height="54" rx="6" fill="#FFE39A"/>' + ticks +
        f'<rect x="454" y="318" width="26" height="96" rx="8" fill="{DN}"/>'
        f'<rect x="40" y="118" width="300" height="300" rx="78" fill="#D99A00" transform="translate(0 14)"/>'
        f'<rect x="40" y="118" width="300" height="300" rx="78" fill="url(#g)"/>'
        f'<circle cx="190" cy="268" r="96" fill="{DN}"/>'
        f'<path d="{bubble(130, 220, 250, 304, 34, "bl")}" fill="{WHITE}"/>' + dots(190, 262, 30, 10, B) +
        f'<rect x="248" y="92" width="64" height="40" rx="12" fill="{DN}"/>',
        f'<linearGradient id="g" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#FFD15A"/><stop offset="1" stop-color="{M}"/></linearGradient>')))

# E. Glass cards ------------------------------------------------------------------------------------
D.append(dict(letter="E", short="Glass", name="Glass stack", style="Layered glass, in the Homefront look",
    idea="Two frosted message cards stacked in a blue glow, with a Marigold mention dot on top.",
    svg=svg(
        f'<circle cx="256" cy="270" r="190" fill="{B}" opacity=".55" filter="url(#bl)"/>'
        f'<rect x="56" y="80" width="330" height="230" rx="46" fill="{B}" transform="rotate(-9 220 195)"/>'
        f'<rect x="120" y="196" width="340" height="236" rx="46" fill="{DN}" fill-opacity=".9"/>'
        f'<rect x="120" y="196" width="340" height="236" rx="46" fill="url(#hl)"/>'
        f'<rect x="122" y="198" width="336" height="232" rx="44" fill="none" stroke="#fff" stroke-opacity=".35" stroke-width="4"/>'
        f'<circle cx="190" cy="270" r="34" fill="{L}"/>'
        f'<path d="M248 256 H404 M248 300 H360 M162 362 H404" stroke="#fff" stroke-width="20" stroke-linecap="round" stroke-opacity=".85"/>'
        f'<circle cx="448" cy="200" r="40" fill="{M}" stroke="{DN}" stroke-width="10"/>',
        f'<filter id="bl" x="-30%" y="-30%" width="160%" height="160%"><feGaussianBlur stdDeviation="34"/></filter>'
        f'<linearGradient id="hl" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#fff" stop-opacity=".22"/><stop offset=".55" stop-color="#fff" stop-opacity="0"/></linearGradient>')))

# F. Hex nut ----------------------------------------------------------------------------------------
D.append(dict(letter="F", short="Hex nut", name="Hex nut", style="Shape: a hexagon, from the toolbox",
    idea="A steel-blue hex nut where the hole is a Marigold chat bubble. Hardware first, chat second.",
    svg=svg(
        f'<polygon points="{hexagon(256, 270, 214)}" fill="{DARK}" stroke="{DARK}" stroke-width="40" stroke-linejoin="round" opacity=".55"/>'
        f'<polygon points="{hexagon(256, 256, 214)}" fill="url(#g)" stroke="url(#g)" stroke-width="40" stroke-linejoin="round"/>'
        f'<polygon points="{hexagon(256, 256, 196)}" fill="none" stroke="#fff" stroke-opacity=".22" stroke-width="6" stroke-linejoin="round"/>'
        f'<circle cx="256" cy="256" r="160" fill="{DN}" opacity=".55"/>'
        f'<circle cx="256" cy="256" r="160" fill="none" stroke="{L}" stroke-width="8" opacity=".7"/>'
        f'<path d="{bubble(160, 178, 352, 316, 58, "bl")}" fill="{M}"/>' + dots(258, 247, 52, 17, DN),
        f'<linearGradient id="g" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#3A72EC"/><stop offset=".5" stop-color="{B}"/><stop offset="1" stop-color="{DN}"/></linearGradient>')))

# G. Walkie-talkie ----------------------------------------------------------------------------------
D.append(dict(letter="G", short="Radio", name="Job-site radio", style="Line drawing, tall shape",
    idea="The walkie-talkie the crew calls each other on, drawn in one Marigold line.",
    svg=svg(
        f'<path d="M194 120 V34" stroke="{M}" stroke-width="26" stroke-linecap="round"/>'
        f'<path d="M244 58 a40 40 0 0 1 40 40 M244 18 a80 80 0 0 1 80 80" fill="none" stroke="{L}" stroke-width="18" stroke-linecap="round"/>'
        f'<rect x="140" y="120" width="232" height="364" rx="56" fill="{DN}" stroke="{M}" stroke-width="26"/>'
        f'<path d="M196 196 H316 M196 236 H316 M196 276 H316" stroke="{M}" stroke-width="16" stroke-linecap="round"/>'
        f'<circle cx="256" cy="382" r="46" fill="none" stroke="{M}" stroke-width="18"/>'
        f'<circle cx="256" cy="382" r="12" fill="{L}"/>'
        f'<rect x="112" y="196" width="28" height="80" rx="10" fill="{M}"/>')))

# H. Quote marks ------------------------------------------------------------------------------------
def comma(cx, cy, r):
    return (f'<circle cx="{cx}" cy="{cy}" r="{r}"/>'
            f'<path d="M{cx+r*0.98} {cy+r*0.2} C{cx+r} {cy+r*1.9} {cx-r*0.2} {cy+r*2.5} {cx-r*1.05} {cy+r*2.6} '
            f'C{cx-r*0.3} {cy+r*2.0} {cx+r*0.05} {cy+r*1.5} {cx-r*0.1} {cy+r*0.95} Z"/>')
D.append(dict(letter="H", short="Quotes", name="Quote, unquote", style="Typographic, no background",
    idea="Two heavy quote marks side by side, like two people at the bench. Blue speaks, Marigold answers.",
    svg=svg(
        f'<g fill="{DARK}" opacity=".45" transform="translate(0 12)">{comma(150, 170, 92)}{comma(356, 170, 92)}</g>'
        f'<g fill="url(#b)">{comma(150, 170, 92)}</g><g fill="url(#m)">{comma(356, 170, 92)}</g>'
        f'<circle cx="122" cy="140" r="26" fill="#fff" opacity=".22"/><circle cx="328" cy="140" r="26" fill="#fff" opacity=".35"/>',
        f'<linearGradient id="b" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="{L}"/><stop offset="1" stop-color="{B}"/></linearGradient>'
        f'<linearGradient id="m" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#FFD15A"/><stop offset="1" stop-color="#F0A800"/></linearGradient>')))

# I. Hard hat ---------------------------------------------------------------------------------------
D.append(dict(letter="I", short="Hard hat", name="Hard hat", style="Playful character",
    idea="A Marigold hard hat with a face under the brim, mid-sentence in a blue bubble.",
    svg=svg(
        f'<path d="M86 300 C86 150 172 66 256 66 C340 66 426 150 426 300 Z" fill="url(#h)"/>'
        f'<path d="M226 72 C230 140 230 230 226 300 H286 C282 230 282 140 286 72 Z" fill="#FFE08A"/>'
        f'<rect x="40" y="288" width="432" height="52" rx="26" fill="#E8A300"/>'
        f'<path d="M150 340 H362 V352 C362 400 320 418 256 418 C192 418 150 400 150 352 Z" fill="{DN}"/>'
        f'<circle cx="214" cy="372" r="13" fill="#fff"/><circle cx="298" cy="372" r="13" fill="#fff"/>'
        f'<path d="{bubble(300, 396, 476, 486, 40, "bl")}" fill="{B}"/>' + dots(390, 441, 36, 11, WHITE),
        f'<linearGradient id="h" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#FFD15A"/><stop offset="1" stop-color="{M}"/></linearGradient>')))

# J. Two halves -------------------------------------------------------------------------------------
D.append(dict(letter="J", short="Halves", name="Two halves", style="Abstract geometric",
    idea="Two half circles facing each other at different heights, a Marigold spark between them: a conversation.",
    svg=svg(
        f'<path d="M226 40 A176 176 0 0 0 226 392 Z" fill="{B}"/>'
        f'<path d="M286 120 A176 176 0 0 1 286 472 Z" fill="{DN}"/>'
        f'<path d="M286 120 A176 176 0 0 1 286 472" fill="none" stroke="{L}" stroke-width="8" opacity=".8"/>'
        f'<rect x="226" y="226" width="60" height="60" rx="10" fill="{M}" transform="rotate(45 256 256)"/>')))
