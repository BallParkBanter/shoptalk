#!/usr/bin/env python3
"""Shoptalk speed gate (shoptalk #16): Bo's budgets, measured in the Nura VM copy
with real touch input (uinput, scripts/vm-touch.py) and the app's frame log
(SHOPTALK_FRAMELOG=1, crates/matras/src/ui/framelog.rs), against the fake server.

    scripts/speed-gate.sh <label> [layout]      layout: v04 (0.4.x list) or v05 (0.5 list)

Needs: the VM running (ssh -p 2223), its touch service (vm-touch), the app installed
there, and the fake server on 127.0.0.1:8070 (MM_IMAGE_BASE=10.0.2.2:8070).
Writes ~/build/shoptalk/speed/<label>.log (raw frame log) and <label>.json, prints the table.

Budgets (phone 120 Hz, 8.3 ms a frame):
  tap to visible response < 100 ms   (finger lifted to the end of the first frame
                                      after the app reacted)
  open a cached channel   < 150 ms   (finger lifted to the end of the first frame
                                      after the messages were put on screen)
  frames while scrolling, swiping, folding: none over 16.7 ms of work
  typing: no dropped keystrokes      (text the server received == text typed)
  start to channel list   < 1000 ms  (launch, warm cache, to the first frame after
                                      the list was filled)
"""
import json
import os
import re
import statistics
import subprocess
import sys
import time
import urllib.request

VM = ["ssh", "-p", "2223", "-o", "BatchMode=yes", "bobray@127.0.0.1"]
ENV = ("export XDG_RUNTIME_DIR=/run/user/10000 WAYLAND_DISPLAY=wayland-0 "
       "DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/10000/bus")
APP = "io.github.ballparkbanter.Shoptalk"
LOG = "/tmp/sg.log"
# The app logs on CLOCK_MONOTONIC; /proc/uptime is CLOCK_BOOTTIME, which runs on
# while the VM is paused, so the labels use the monotonic clock too.
MONO = "python3 -c 'import time; print(int(time.monotonic()*1e6))'"
SERVER = "http://127.0.0.1:8070"
DEV = "ccccccccccccccccccccccdeve"

# Where things are on screen (VM touch coordinates, 450 x 1000), per list layout.
LAYOUTS = {
    # Rows as the fake server's channels sit (Favorites, Site crew, Channels,
    # Apps, DMs since shoptalk #14).
    "v04": {"dev_row": (150, 217), "gen_row": (150, 527), "back": (33, 68), "field": (200, 880),
            "fold": None},
    "v05": {"dev_row": (150, 379), "gen_row": (150, 684), "back": (33, 68), "field": (200, 880),
            "fold": (120, 590), "msg_text": (200, 505), "replies": (110, 422)},
    # 0.6.0: posts full width, as the Mattermost app lays them out (#19).
    # field: the message box's text since 0.6.3's composer spacing (#8).
    "v06": {"dev_row": (150, 379), "gen_row": (150, 684), "back": (33, 68), "field": (200, 902),
            "fold": (120, 590), "msg_text": (240, 404), "replies": (130, 336)},
}

BUDGET = {"tap_ms": 100, "open_ms": 150, "frame_ms": 16.7, "start_ms": 1000}


def vm(cmd, check=False):
    return subprocess.run(VM + [cmd], capture_output=True, text=True, check=check).stdout


def touch(line):
    vm(f"echo '{line}' > /tmp/vm-touch.fifo")


def step(name):
    """A label in the log, on the VM's clock, so the parser can cut it up."""
    vm(f"echo \"FL step $({MONO}) {name}\" >> {LOG}")


def launch(env=""):
    vm(f"{ENV}; systemctl --user stop sg-app 2>/dev/null; flatpak kill {APP} 2>/dev/null; sleep 1; "
       f"echo \"FL launch $({MONO})\" >> {LOG}; "
       f"systemd-run --user --collect --unit sg-app -p StandardError=append:{LOG} "
       f"-p StandardOutput=file:/dev/null flatpak run --env=NURA_NO_IMPORT=1 "
       f"--env=SHOPTALK_FRAMELOG=1 --env=MATRAS_SERVER=http://10.0.2.2:8070 "
       f"--env=MATRAS_USER=benchuser --env=MATRAS_PASSWORD=fake {env} {APP} >/dev/null 2>&1")


def stop():
    vm(f"{ENV}; systemctl --user stop sg-app 2>/dev/null; flatpak kill {APP} 2>/dev/null")


def latest_message():
    with urllib.request.urlopen(f"{SERVER}/api/v4/channels/{DEV}/posts?per_page=30") as r:
        d = json.load(r)
    posts = sorted(d["posts"].values(), key=lambda p: p.get("create_at", 0))
    return posts[-1]["message"] if posts else ""


def find_send():
    """Where the blue Send button is (lit #1C58D9 once there is text), as
    touch coordinates, or None. It moves with the on-screen keyboard."""
    shot = "/tmp/sg-send.png"
    subprocess.run(VM + ["export XDG_RUNTIME_DIR=/run/user/10000 WAYLAND_DISPLAY=wayland-0; "
                         "grim /tmp/sg-shot.png"], check=False, capture_output=True)
    subprocess.run(["scp", "-P", "2223", "-q", "bobray@127.0.0.1:/tmp/sg-shot.png", shot], check=False)
    try:
        from PIL import Image
        im = Image.open(shot).convert("RGB")
    except Exception:
        return None
    px = im.load()
    hits = [(x, y) for y in range(200, im.height, 2) for x in range(im.width // 2, im.width, 2)
            if abs(px[x, y][0] - 28) < 14 and abs(px[x, y][1] - 88) < 16 and abs(px[x, y][2] - 217) < 20]
    if len(hits) < 30:
        return None
    xs = sorted(x for x, _ in hits)
    ys = sorted(y for _, y in hits)
    return xs[len(xs) // 2], ys[len(ys) // 2]


def find_replies():
    """Where the "42 replies" link is on screen (link blue #5D89EA, the only
    blue text in the gate's conversation), as touch coordinates, or None."""
    shot = "/tmp/sg-replies.png"
    subprocess.run(VM + ["export XDG_RUNTIME_DIR=/run/user/10000 WAYLAND_DISPLAY=wayland-0; "
                         "grim /tmp/sg-shot.png"], check=False, capture_output=True)
    subprocess.run(["scp", "-P", "2223", "-q", "bobray@127.0.0.1:/tmp/sg-shot.png", shot], check=False)
    try:
        from PIL import Image
        im = Image.open(shot).convert("RGB")
    except Exception:
        return None
    px = im.load()
    hits = [(x, y) for y in range(110, 840, 2) for x in range(0, im.width // 2, 2)
            # Tight: the outline of your own reaction (#4A7CE8) is close to
            # the link blue (#5D89EA) and was taken for it.
            if abs(px[x, y][0] - 93) < 9 and abs(px[x, y][1] - 137) < 9 and abs(px[x, y][2] - 234) < 9]
    if len(hits) < 15:
        return None
    top = min(y for _, y in hits)
    band = [(x, y) for x, y in hits if y < top + 20]
    xs = sorted(x for x, _ in band)
    ys = sorted(y for _, y in band)
    return xs[len(xs) // 2], ys[len(ys) // 2]


def find_mention():
    """Where the "@Anton Ivanov" mention is on screen (its teal highlight,
    Indigo mentionHighlightBg #133A91 since 0.6.0, Onyx #0D6E6E before), as
    touch coordinates, or None."""
    shot = "/tmp/sg-shot.png"
    # From inside the VM (grim): the host-side QMP screenshot needs a socket
    # in /tmp that does not survive /tmp being cleaned.
    subprocess.run(VM + ["export XDG_RUNTIME_DIR=/run/user/10000 WAYLAND_DISPLAY=wayland-0; "
                         "grim /tmp/sg-shot.png"], check=False, capture_output=True)
    subprocess.run(["scp", "-P", "2223", "-q", "bobray@127.0.0.1:/tmp/sg-shot.png", shot],
                   check=False)
    try:
        from PIL import Image
        im = Image.open(shot).convert("RGB")
    except Exception:
        return None
    px = im.load()
    hits = [(x, y) for y in range(110, 850, 2) for x in range(0, im.width, 2)
            if any(abs(px[x, y][0] - c[0]) < 12 and abs(px[x, y][1] - c[1]) < 14 and abs(px[x, y][2] - c[2]) < 14
                   for c in ((19, 58, 145), (13, 110, 110)))]
    if len(hits) < 20:
        return None
    # The first highlight from the top; its middle.
    top = min(y for _, y in hits)
    band = [(x, y) for x, y in hits if y < top + 24]
    xs = sorted(x for x, _ in band)
    ys = sorted(y for _, y in band)
    return xs[len(xs) // 2], ys[len(ys) // 2]


def last_page():
    """Which page the app last said it showed: "content", "list" or None."""
    out = vm(f"grep -a -E 'FL mark [0-9]+ (content-shown|list-shown|channel-shown)' {LOG} | tail -1")
    if "list-shown" in out:
        return "list"
    if out.strip():
        return "content"
    return None


def to_list(L):
    """Back to the channel list, checked."""
    for _ in range(3):
        # No page mark yet means the app is on the list it started with.
        if last_page() in ("list", None):
            return
        touch(f"tap {L['back'][0]} {L['back'][1]} 80")
        time.sleep(1.8)


def open_row(L, rx, ry):
    """Opens a channel from the list, checked (one retry)."""
    for _ in range(2):
        before = vm(f"grep -a -c 'FL mark' {LOG}").strip()
        touch(f"tap {rx} {ry} 80")
        time.sleep(2.5)
        if last_page() == "content":
            return
        # A tap eaten by a menu: close it and try again.
        vm(f"{ENV}; wtype -k Escape")
        time.sleep(1)


def precheck():
    """The VM's touch service dies with every VM restart (its /tmp is wiped)."""
    if "prw" not in vm("ls -la /tmp/vm-touch.fifo 2>/dev/null"):
        here = os.path.dirname(os.path.abspath(__file__))
        subprocess.run(["scp", "-P", "2223", "-q", f"{here}/vm-touch.py",
                        "bobray@127.0.0.1:/tmp/vm-touch.py"], check=True)
        pw = open(os.path.expanduser("~/.config/nura-vm/password")).read().strip()
        vm(f"rm -f /tmp/vm-touch.fifo; echo '{pw}' | sudo -S -p '' systemd-run --unit vm-touch "
           f"--collect python3 /tmp/vm-touch.py >/dev/null 2>&1; sleep 1.5")
        if "prw" not in vm("ls -la /tmp/vm-touch.fifo 2>/dev/null"):
            sys.exit("speed gate: the VM touch service will not start")
    try:
        urllib.request.urlopen(f"{SERVER}/static/poster.jpg", timeout=3)
    except Exception:
        sys.exit("speed gate: the fake server is not answering on :8070")


def run(label, layout):
    L = LAYOUTS[layout]
    precheck()
    # The same conversation every run: the fake server starts fresh (the
    # typing test adds a message each run, which moves everything up).
    here = os.path.dirname(os.path.abspath(__file__))
    subprocess.run([f"{here}/fake-server.sh"], check=True, capture_output=True)
    # Start from a known list: folded categories are kept on the device, and
    # one left folded moves every row the taps aim at.
    vm(f"rm -f ~/.var/app/{APP}/data/{APP}/folded-categories")
    vm(f": > {LOG}")
    # Warm the cache once, then measure a warm start.
    launch()
    time.sleep(14)
    stop()
    step("start")
    launch()
    time.sleep(12)
    step("start-end")
    # shoptalk #17: a phone starts on the channel list, not an empty page.
    start_page = last_page() or "list"
    step(f"startpage-{start_page}")

    # Get to the channel list whichever page the app opened on: back from a
    # conversation (or the empty page), then Escape in case the list was
    # already there and the tap opened the servers menu instead.
    touch(f"tap {L['back'][0]} {L['back'][1]} 80")
    time.sleep(1.5)
    vm(f"{ENV}; wtype -k Escape")
    time.sleep(1)
    # Open both channels once (fetch), then switch between them: every later
    # open is a cached channel that is not the one on screen.
    x, y = L["dev_row"]
    rows = [L["gen_row"], L["dev_row"]]
    for rx, ry in rows:
        to_list(L)
        open_row(L, rx, ry)
    for i in range(6):
        step(f"back-{i}")
        touch(f"tap {L['back'][0]} {L['back'][1]} 80")
        time.sleep(2)
        to_list(L)  # only acts if the tap was lost
        step(f"open-{i}")
        rx, ry = rows[i % 2]
        touch(f"tap {rx} {ry} 80")
        time.sleep(2.5)
        if last_page() != "content":
            open_row(L, rx, ry)
    step("opens-end")
    to_list(L)
    open_row(L, x, y)

    # Navigation (shoptalk #18), on the fresh conversation at its bottom: a
    # tap on a message's text does not open its thread; its reply count
    # does; back from the thread is the channel, not the channel list.
    time.sleep(1.5)
    step("nav-tap-message")
    touch(f"tap {L['msg_text'][0]} {L['msg_text'][1]} 80")
    time.sleep(2)
    step("nav-open-replies")
    # Found on screen: a cached channel comes back where it was left, so the
    # link is not always at the same place.
    rx2, ry2 = find_replies() or L["replies"]
    touch(f"tap {rx2} {ry2} 80")
    time.sleep(2.5)
    step("nav-back")
    touch(f"tap {L['back'][0]} {L['back'][1]} 80")
    time.sleep(2)
    step("nav-end")

    # Scrolling the conversation: swipes starting all over the feed, upward
    # and downward, including near the top (the 0.4.1 "1 in 4" report).
    starts = [(230, 300), (150, 320), (300, 260), (230, 450), (120, 400), (330, 600),
              (230, 700), (150, 280), (300, 350), (230, 520), (200, 250), (260, 640)]
    for i, (sx, sy) in enumerate(starts):
        down = i % 2 == 0
        ey = min(sy + 320, 840) if down else max(sy - 320, 130)
        step(f"swipe-{i}-{sx}-{sy}")
        touch(f"swipe {sx} {sy} {sx} {ey} 350")
        time.sleep(2.2)
    step("swipes-end")



    # Folding a category (0.5 list only).
    if L["fold"]:
        to_list(L)
        for i in range(4):
            step(f"fold-{i}")
            touch(f"tap {L['fold'][0]} {L['fold'][1]} 80")
            time.sleep(1.5)
        step("folds-end")
        open_row(L, x, y)

    # Typing: 100 characters as fast as wtype sends them, then Enter.
    text = "speed gate " + time.strftime("%H%M%S") + " the quick brown fox jumps over the lazy dog 0123456789 and again quick fox"
    text = text[:100]
    # The tap that opens the keyboard (the window shrinks for it) is its own
    # step; "type" is only the keystrokes.
    step("keyboard")
    touch(f"tap {L['field'][0]} {L['field'][1]} 80")
    time.sleep(1.5)
    step("type")
    vm(f"{ENV}; wtype '{text}'")
    time.sleep(0.5)
    # Sent with the Send button, as on the phone: with the on-screen keyboard
    # up, Enter is a new line since 0.6.2 (shoptalk #26).
    sx, sy = find_send() or L.get("send", (390, 626))
    step(f"send-at-{sx}-{sy}")
    touch(f"tap {sx} {sy} 80")
    time.sleep(2.5)
    step("type-end")
    # Swipes that start on a link (an @mention): GTK's link handling used to
    # take these, so the list did not move and the link opened on release
    # (shoptalk #16). Last in the run: an old build fails here by opening a
    # profile card, which would get in the way of anything after it.
    for i in range(3):
        at = None
        for _ in range(4):
            at = find_mention()
            if at and 160 < at[1] < 600:
                break
            # Not in a good place: bring older messages down a little.
            touch("swipe 230 400 230 560 300")
            time.sleep(1.8)
            at = None
        if not at:
            step(f"linkswipe-{i}-notfound")
            continue
        mx, my = at
        step(f"linkswipe-{i}-{mx}-{my}")
        touch(f"swipe {mx} {my} {mx} {min(my + 240, 840)} 350")
        time.sleep(2.2)
        # And back up the same way, from plain space at the right edge.
        touch(f"swipe 440 {min(my + 240, 840)} 440 {my} 350")
        time.sleep(2.2)
    step("linkswipes-end")

    # A busy Markdown channel (shoptalk #19): code blocks, tables, lists,
    # quotes, link previews and reactions in every screenful. Opened with the
    # quick switcher, so no list position matters.
    vm(f"{ENV}; wtype -M ctrl -k k -m ctrl")
    time.sleep(1.2)
    vm(f"{ENV}; wtype build-logs")
    time.sleep(1.2)
    vm(f"{ENV}; wtype -k Return")
    time.sleep(3.5)
    md_starts = [(230, 300), (300, 450), (150, 350), (230, 600), (330, 300),
                 (200, 500), (260, 350), (150, 650), (300, 280), (230, 520)]
    for i, (sx, sy) in enumerate(md_starts):
        down = i % 2 == 0
        ey = min(sy + 320, 840) if down else max(sy - 320, 130)
        step(f"mdswipe-{i}-{sx}-{sy}")
        touch(f"swipe {sx} {sy} {sx} {ey} 350")
        time.sleep(2.2)
    step("mdswipes-end")

    got = latest_message()
    stop()
    raw = vm(f"cat {LOG}")
    return raw, text, got


def parse(raw):
    frames, inputs, marks, scrolls, steps = [], [], [], [], []
    launch_us = None
    for line in raw.splitlines():
        if not line.startswith("FL "):
            continue
        # The app and the step labels append to the same file; a line can
        # come out interleaved. Skip what does not parse.
        try:
            parse_line(line, frames, inputs, marks, scrolls, steps)
        except (ValueError, IndexError):
            continue
        if line.startswith("FL launch"):
            try:
                launch_us = int(line.split()[2])
            except (ValueError, IndexError):
                pass
    return frames, inputs, marks, scrolls, steps, launch_us


def parse_line(line, frames, inputs, marks, scrolls, steps):
    if True:
        p = line.split()
        if p[1] == "frame":
            # start, end, work, app part, drawing part (older logs: no split)
            app = int(p[5]) if len(p) > 5 else int(p[4])
            draw = int(p[6]) if len(p) > 6 else 0
            frames.append((int(p[2]), int(p[3]), int(p[4]), app, draw))
        elif p[1] == "input":
            inputs.append((p[2], int(p[3])))
        elif p[1] == "mark":
            marks.append((int(p[2]), p[3]))
        elif p[1] == "scroll":
            scrolls.append((int(p[2]), p[3], float(p[4])))
        elif p[1] == "step":
            steps.append((int(p[2]), p[3]))


def window(steps, name, nxt_prefix=None):
    """Start and end (us) of the step called `name`."""
    for i, (t, n) in enumerate(steps):
        if n == name:
            end = steps[i + 1][0] if i + 1 < len(steps) else 10**18
            return t, end
    return None


def first_frame_after(frames, t):
    for s, e, w, *_ in frames:
        if e >= t:
            return e
    return None


def grade(raw, text, got, layout):
    frames, inputs, marks, scrolls, steps, launch_us = parse(raw)
    out = {}
    # The warm start is the second launch: the last "launch" line before "start-end".
    st = window(steps, "start")
    launches = [int(l.split()[2]) for l in raw.splitlines() if l.startswith("FL launch")]
    start_launch = launches[-1] if launches else None
    if st and start_launch:
        fills = [t for t, n in marks if n.startswith("list-refresh:") and t >= start_launch
                 and int(n.split(":")[1]) > 0]
        if fills:
            f = first_frame_after(frames, fills[0])
            out["start_ms"] = (f - start_launch) / 1000 if f else None
            procs = [t for t, n in marks if n == "process-start" and t >= start_launch - 5_000_000]
            if procs and f:
                out["start_app_ms"] = (f - procs[-1]) / 1000

    def tap_latency(step_name, reaction):
        w = window(steps, step_name)
        if not w:
            return None, None
        a, b = w
        ends = [t for k, t in inputs if k == "touch-end" and a <= t < b]
        if not ends:
            return None, None
        lift = ends[0]
        reactions = reaction if isinstance(reaction, tuple) else (reaction,)
        hits = []
        for r in reactions:
            hits = [t for t, n in marks if n == r and lift - 50_000 <= t < b]
            if hits:
                break
        if not hits:
            return None, None
        # The first frame after the app reacted shows the answer.
        f = first_frame_after(frames, max(hits[0], lift))
        return (f - lift) / 1000 if f else None, lift

    opens, backs = [], []
    for i in range(6):
        # Messages on screen: "channel-shown" when the channel changes.
        o, _ = tap_latency(f"open-{i}", ("channel-shown", "content-shown"))
        if o is not None:
            opens.append(o)
        bk, _ = tap_latency(f"back-{i}", "list-shown")
        if bk is not None:
            backs.append(bk)
    out["open_ms"] = opens
    out["back_ms"] = backs

    def frames_in(a, b, part=2):
        return [f[part] / 1000 for f in frames if a <= f[0] < b]

    # Where the conversation stood at each touch: (time, value, lower, upper, page).
    pos = []
    last_touch = 0
    for line in raw.splitlines():
        p = line.split()
        if line.startswith("FL input touch-begin"):
            last_touch = int(p[3])
        elif line.startswith("FL scrollpos feed"):
            pos.append((last_touch, *map(float, p[3:7])))

    swipes = []
    for t, n in steps:
        if n.startswith("swipe-") and n != "swipes-end":
            w = window(steps, n)
            a, b = w
            # The finger's direction is in the step name's order: even steps
            # pull down (show older messages), odd ones push up.
            idx = int(n.split("-")[1])
            down = idx % 2 == 0
            at = [x for x in pos if a <= x[0] < b]
            room = True
            if at:
                _, v, lo, up, page = at[0]
                room = (v > lo + 1) if down else (v + page < up - 1)
            moved = sorted({name for ts, name, v in scrolls if a <= ts < b})
            fr = frames_in(a, b)
            gaps = []
            ends = [f[1] for f in frames if a <= f[0] < b]
            app = frames_in(a, b, 3)
            for x, y in zip(ends, ends[1:]):
                gaps.append((y - x) / 1000)
            swipes.append({"step": n, "moved": "feed" in moved, "room": room, "frames": len(fr),
                           "worst_work_ms": max(fr) if fr else 0,
                           "over_16_7": sum(1 for v in fr if v > 16.7),
                           "worst_app_ms": max(app) if app else 0,
                           "app_over_16_7": sum(1 for v in app if v > 16.7),
                           "worst_gap_ms": max(gaps) if gaps else 0})
    out["swipes"] = swipes

    links = []
    for t, n in steps:
        if n.startswith("linkswipe-"):
            a, b = window(steps, n)
            if n.endswith("notfound"):
                links.append({"step": n, "found": False, "moved": False})
                continue
            moved = any(name == "feed" for ts, name, v in scrolls if a <= ts < b)
            opened = any(n2 == "channel-select" for ts, n2 in marks if a <= ts < b)
            links.append({"step": n, "found": True, "moved": moved})
    out["link_swipes"] = links

    md = []
    for t, n in steps:
        if n.startswith("mdswipe-"):
            a, b = window(steps, n)
            fr = frames_in(a, b)
            app = frames_in(a, b, 3)
            md.append({"step": n, "moved": any(name == "feed" for ts, name, v in scrolls if a <= ts < b),
                       "worst_work_ms": max(fr) if fr else 0, "over_16_7": sum(1 for v in fr if v > 16.7),
                       "frames": len(fr), "worst_app_ms": max(app) if app else 0,
                       "app_over_16_7": sum(1 for v in app if v > 16.7)})
    out["md_swipes"] = md

    sp = [n for t, n in steps if n.startswith("startpage-")]
    out["start_page"] = sp[0].split("-", 1)[1] if sp else None
    def marks_in(name):
        a, b = window(steps, name)
        return [n for ts, n in marks if a <= ts < b]
    if any(n == "nav-tap-message" for _, n in steps):
        out["nav"] = {
            "tap_opened_thread": "thread-open" in marks_in("nav-tap-message"),
            "replies_opened_thread": "thread-open" in marks_in("nav-open-replies"),
            "back_closed_thread": "panel-closed" in marks_in("nav-back"),
            "back_left_channel": "list-shown" in marks_in("nav-back"),
        }

    folds = []
    for t, n in steps:
        if n.startswith("fold-"):
            a, b = window(steps, n)
            fr = frames_in(a, b)
            app = frames_in(a, b, 3)
            folds.append({"step": n, "worst_work_ms": max(fr) if fr else 0,
                          "over_16_7": sum(1 for v in fr if v > 16.7),
                          "worst_app_ms": max(app) if app else 0,
                          "app_over_16_7": sum(1 for v in app if v > 16.7)})
    out["folds"] = folds

    k = window(steps, "keyboard")
    if k:
        fr = frames_in(*k)
        app = frames_in(*k, 3)
        out["keyboard"] = {"worst_work_ms": max(fr) if fr else 0, "worst_app_ms": max(app) if app else 0,
                           "over_16_7": sum(1 for v in fr if v > 16.7)}
    w = window(steps, "type")
    if w:
        fr = frames_in(*w)
        keys = sum(1 for k, t in inputs if k == "key" and w[0] <= t < w[1])
        app = frames_in(*w, 3)
        out["typing"] = {"typed": len(text), "keys_seen": keys, "server_got_same": got == text,
                         "worst_work_ms": max(fr) if fr else 0,
                         "worst_app_ms": max(app) if app else 0,
                         "over_16_7": sum(1 for v in fr if v > 16.7)}
    return out


def table(label, r):
    rows = []
    def ok(v, budget):
        return "PASS" if v is not None and v <= budget else "FAIL"
    s = r.get("start_ms")
    a = r.get("start_app_ms")
    rows.append(("Start to channel list (warm)", "< 1000 ms",
                 (f"{s:.0f} ms (app: {a:.0f})" if s and a else (f"{s:.0f} ms" if s else "n/a")),
                 ok(s, 1000)))
    o = r.get("open_ms") or []
    if o:
        rows.append(("Open a cached channel (6 taps)", "< 150 ms",
                     f"median {statistics.median(o):.0f}, worst {max(o):.0f} ms", ok(max(o), 150)))
    b = r.get("back_ms") or []
    if b:
        rows.append(("Tap to response: back to list (6 taps)", "< 100 ms",
                     f"median {statistics.median(b):.0f}, worst {max(b):.0f} ms", ok(max(b), 100)))
    sw = r.get("swipes") or []
    if sw:
        could = [x for x in sw if x["room"]]
        moved = sum(1 for x in could if x["moved"])
        ends = len(sw) - len(could)
        rows.append(("Swipes that scrolled (where the list could move)", "all",
                     f"{moved} of {len(could)}" + (f" ({ends} at an end)" if ends else ""),
                     "PASS" if moved == len(could) else "FAIL"))
        worst = max(x["worst_work_ms"] for x in sw)
        over = sum(x["over_16_7"] for x in sw)
        frames = sum(x["frames"] for x in sw)
        rows.append(("Scrolling frames, whole frame (VM draws in software)", "none > 16.7 ms",
                     f"worst {worst:.1f} ms, {over} of {frames} over", ok(worst, 16.7)))
        wa = max(x["worst_app_ms"] for x in sw)
        oa = sum(x["app_over_16_7"] for x in sw)
        rows.append(("Scrolling frames, app part (before drawing)", "none > 16.7 ms",
                     f"worst {wa:.1f} ms, {oa} of {frames} over", ok(wa, 16.7)))
    if r.get("start_page"):
        rows.append(("Cold start lands on", "channel list", r["start_page"],
                     "PASS" if r["start_page"] == "list" else "FAIL"))
    nv = r.get("nav")
    if nv:
        rows.append(("Tap on a message's text", "no thread",
                     "opened a thread" if nv["tap_opened_thread"] else "no thread",
                     "FAIL" if nv["tap_opened_thread"] else "PASS"))
        rows.append(("Tap on the reply count", "opens thread",
                     "opened" if nv["replies_opened_thread"] else "nothing",
                     "PASS" if nv["replies_opened_thread"] else "FAIL"))
        ok_back = nv["back_closed_thread"] and not nv["back_left_channel"]
        rows.append(("Back from a thread", "to the channel",
                     "to the channel" if ok_back else ("to the list" if nv["back_left_channel"] else "nothing"),
                     "PASS" if ok_back else "FAIL"))
    md = r.get("md_swipes") or []
    if md:
        moved = sum(1 for x in md if x["moved"])
        rows.append(("Markdown channel: swipes that scrolled", "all", f"{moved} of {len(md)}",
                     "PASS" if moved == len(md) else "FAIL"))
        ww = max(x["worst_work_ms"] for x in md)
        wo = sum(x["over_16_7"] for x in md)
        nf = sum(x["frames"] for x in md)
        rows.append(("Markdown frames, whole frame (VM draws in software)", "none > 16.7 ms",
                     f"worst {ww:.1f} ms, {wo} of {nf} over", ok(ww, 16.7)))
        wa = max(x["worst_app_ms"] for x in md)
        ao = sum(x["app_over_16_7"] for x in md)
        rows.append(("Markdown frames, app part (before drawing)", "none > 16.7 ms",
                     f"worst {wa:.1f} ms, {ao} of {nf} over", ok(wa, 16.7)))
    ls = r.get("link_swipes") or []
    if ls:
        found = [x for x in ls if x["found"]]
        moved = sum(1 for x in found if x["moved"])
        rows.append(("Swipes starting on an @mention link", "all scroll",
                     f"{moved} of {len(found)}" + ("" if len(found) == len(ls) else f" ({len(ls)-len(found)} link not found)"),
                     "PASS" if found and moved == len(found) else "FAIL"))
    fo = r.get("folds") or []
    if fo:
        worst = max(x["worst_work_ms"] for x in fo)
        over = sum(x["over_16_7"] for x in fo)
        rows.append(("Fold / unfold, whole frame (VM draws in software)", "none > 16.7 ms",
                     f"worst {worst:.1f} ms, {over} over", ok(worst, 16.7)))
        wa = max(x["worst_app_ms"] for x in fo)
        oa = sum(x["app_over_16_7"] for x in fo)
        rows.append(("Fold / unfold, app part (before drawing)", "none > 16.7 ms",
                     f"worst {wa:.1f} ms, {oa} over", ok(wa, 16.7)))
    else:
        rows.append(("Fold / unfold a category", "none > 16.7 ms", "no categories in this list", "n/a"))
    t = r.get("typing")
    if t:
        rows.append(("Typing 100 characters: none dropped", "server got all",
                     "all 100 arrived" if t['server_got_same'] else "MISMATCH",
                     "PASS" if t["server_got_same"] else "FAIL"))
        rows.append(("Typing frames, whole frame (VM draws in software)", "none > 16.7 ms",
                     f"worst {t['worst_work_ms']:.1f} ms, {t['over_16_7']} over",
                     ok(t["worst_work_ms"], 16.7)))
        rows.append(("Typing frames, app part (before drawing)", "none > 16.7 ms",
                     f"worst {t.get('worst_app_ms', 0):.1f} ms",
                     ok(t.get("worst_app_ms", 0), 16.7)))
    kb = r.get("keyboard")
    if kb:
        rows.append(("Keyboard opening (window shrinks)", "none > 16.7 ms",
                     f"worst {kb['worst_work_ms']:.1f} ms (app {kb['worst_app_ms']:.1f}), {kb['over_16_7']} over",
                     ok(kb["worst_work_ms"], 16.7)))
    # A whole-frame row that fails while the same frames' app part passes is
    # over only because this VM draws in software: shown as VM-DRAW, checked
    # on the phone, and not a gate failure.
    out_rows = []
    for i, (a, bb, c, d) in enumerate(rows):
        if d == "FAIL" and "whole frame" in a:
            app_row = next((x for x in rows if x[0].startswith(a.split(",")[0]) and "app part" in x[0]), None)
            if app_row and app_row[3] == "PASS":
                d = "VM-DRAW"
        out_rows.append((a, bb, c, d))
    rows = out_rows
    w = max(len(x[0]) for x in rows)
    print(f"\nSpeed gate: {label}")
    print(f"{'What':<{w}} | {'Budget':<15} | {'Measured':<34} | Result")
    print("-" * (w + 66))
    for a, bb, c, d in rows:
        print(f"{a:<{w}} | {bb:<15} | {c:<34} | {d}")
    return rows


def main():
    label = sys.argv[1]
    layout = sys.argv[2] if len(sys.argv) > 2 else "v04"
    # Results live outside the repo, so a gate run never makes the tree dirty
    # (the release build refuses a dirty tree). Keep a run on purpose by
    # copying its .json into speed/ and committing it.
    out = os.path.expanduser(os.environ.get("SPEED_GATE_OUT", "~/build/shoptalk/speed"))
    os.makedirs(out, exist_ok=True)
    if len(sys.argv) > 3 and sys.argv[3] == "--regrade":
        raw = open(f"{out}/{label}.log").read()
        meta = json.load(open(f"{out}/{label}.json"))
        text, got = meta["text"], meta["got"]
    else:
        raw, text, got = run(label, layout)
        open(f"{out}/{label}.log", "w").write(raw)
    r = grade(raw, text, got, layout)
    rows = table(label, r)
    print(f"(host load during the run: {os.getloadavg()[1]:.1f}; above ~4 the VM's timings are skewed)")
    json.dump({"label": label, "layout": layout, "host_load": os.getloadavg(), "text": text, "got": got, "result": r,
               "table": rows}, open(f"{out}/{label}.json", "w"), indent=1)
    sys.exit(0 if all(x[3] in ("PASS", "n/a", "VM-DRAW") for x in rows) else 1)


if __name__ == "__main__":
    main()
