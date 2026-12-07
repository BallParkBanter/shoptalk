#!/usr/bin/env bash
# Rebuild the icon page into ~/www/<app>-icons, then shoot the contact sheet and a 412 px phone-width check.
set -euo pipefail
cd "$(dirname "$0")"
APP=$(python3 -c 'import sys; sys.path.insert(0,"src"); import directions as d; print(d.APP["key"])')
OUT=~/www/$APP-icons
python3 src/build.py src "$OUT"
shot() { google-chrome --headless=new --disable-gpu --hide-scrollbars --force-device-scale-factor="$3" \
  --window-size="$2" --virtual-time-budget=3000 --screenshot="$1" "$4" >/dev/null 2>&1; }
shot contact-sheet.png 1600,${SHEET_H:-925} 1 "file://$OUT/sheet.html"
shot page-412.png 412,${PAGE_H:-3200} 1 "http://100.105.133.14:$(python3 -c 'import sys; sys.path.insert(0,"src"); import directions as d; print(d.APP["port"])')/"
cp contact-sheet.png "$OUT/contact-sheet.png"
echo "built $OUT, contact-sheet.png, page-412.png"
