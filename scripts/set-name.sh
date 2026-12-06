#!/usr/bin/env bash
# scripts/set-name.sh "<Name>" [options]: give the app a new name in one go.
#
#   scripts/set-name.sh "Homefront Chat"
#     -> APP_NAME "Homefront Chat", APP_ID io.github.ballparkbanter.HomefrontChat,
#        command and slug homefront-chat
#
# What it changes (and nothing else):
#   branding.env                    every name value; the old id goes to the front of IMPORT_FROM
#   data/<id>.desktop, .metainfo.xml, icons (scalable + symbolic), <id>.yml manifest
#                                   renamed with git mv, ids/names/command/slug rewritten inside
#   <id>.yml finish-args            adds --filesystem=~/.var/app/<old id>:ro so the first start
#                                   can copy the old name's account and settings (copy only)
# The Rust code reads everything from branding.env (build.rs), so no source file changes.
# Upstream's own files (data/ru.toxblh.Matras.*, build-aux/ru.toxblh.Matras.yml) are left alone.
#
# Then it checks for leftovers, runs the app's tests (scripts/test.sh -p matras, which compiles
# the app with the new name) and commits "Name: <Name>".
#
# Options:
#   --id <app id>      instead of io.github.ballparkbanter.<NameWithoutSpaces>
#   --bin <command>    instead of the lowercased, hyphenated name (also the repo/bundle slug)
#   --no-import-old    do not add the old id to IMPORT_FROM (when the old name was never installed)
#   --no-build         skip the tests/build
#   --no-commit        leave the changes staged
#   --dry-run          show what would change, change nothing
set -euo pipefail
cd "$(dirname "$0")/.."
R=$(pwd)

NAME="" ID="" BIN="" IMPORT_OLD=1 BUILD_IT=1 COMMIT=1 DRY=0
while [ $# -gt 0 ]; do
  case "$1" in
    --id) ID=$2; shift 2 ;;
    --bin) BIN=$2; shift 2 ;;
    --no-import-old) IMPORT_OLD=0; shift ;;
    --no-build) BUILD_IT=0; shift ;;
    --no-commit) COMMIT=0; shift ;;
    --dry-run) DRY=1; shift ;;
    -h|--help) sed -n '2,30p' "$0"; exit 0 ;;
    -*) echo "unknown option $1" >&2; exit 2 ;;
    *) NAME=$1; shift ;;
  esac
done
[ -n "$NAME" ] || { echo 'usage: scripts/set-name.sh "<Name>" [--id ID] [--bin CMD] [--no-import-old] [--no-build] [--no-commit] [--dry-run]' >&2; exit 2; }

# Derived names. "Homefront Chat" -> HomefrontChat / homefront-chat.
CAMEL=$(python3 -c 'import re,sys; print("".join(w[:1].upper()+w[1:] for w in re.findall(r"[A-Za-z0-9]+", sys.argv[1])))' "$NAME")
[ -n "$CAMEL" ] || { echo "the name needs at least one letter or digit" >&2; exit 2; }
ID=${ID:-io.github.ballparkbanter.$CAMEL}
BIN=${BIN:-$(python3 -c 'import re,sys; print("-".join(w.lower() for w in re.findall(r"[A-Za-z0-9]+", sys.argv[1])))' "$NAME")}
python3 -c 'import re,sys; sys.exit(0 if re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*(\.[A-Za-z_][A-Za-z0-9_-]*)+", sys.argv[1]) and len(sys.argv[1])<=255 else 1)' "$ID" \
  || { echo "not a valid app id: $ID" >&2; exit 2; }
[[ "$BIN" =~ ^[a-z0-9][a-z0-9-]*$ ]] || { echo "not a valid command name: $BIN" >&2; exit 2; }
[[ "$NAME" != *'"'* && "$NAME" != *'\'* && "$NAME" != *'$'* && "$NAME" != *'`'* ]] || { echo 'no quotes, backslashes, $ or backticks in the name' >&2; exit 2; }

# shellcheck disable=SC1091
source branding.env
OLD_NAME=$APP_NAME OLD_ID=$APP_ID OLD_BIN=$APP_BIN OLD_SLUG=$APP_SLUG OLD_URL=$APP_REPO_URL OLD_IMPORT=$IMPORT_FROM
SLUG=$BIN
URL=${OLD_URL%/*}/$SLUG

echo "name     : $OLD_NAME -> $NAME"
echo "app id   : $OLD_ID -> $ID"
echo "command  : $OLD_BIN -> $BIN"
echo "slug/url : $OLD_SLUG -> $SLUG ($URL)"
if [ "$OLD_ID" = "$ID" ] && [ "$OLD_NAME" = "$NAME" ] && [ "$OLD_BIN" = "$BIN" ]; then echo "nothing to change"; exit 0; fi
NEW_IMPORT=$OLD_IMPORT
if [ "$IMPORT_OLD" = 1 ] && [ "$OLD_ID" != "$ID" ]; then
  NEW_IMPORT=$(python3 -c 'import sys; ids=[sys.argv[1]]+[i.strip() for i in sys.argv[2].split(",") if i.strip()]; out=[]; [out.append(i) for i in ids if i not in out and i!=sys.argv[3]]; print(",".join(out))' "$OLD_ID" "$OLD_IMPORT" "$ID")
fi
echo "import   : $OLD_IMPORT -> $NEW_IMPORT"
[ "$DRY" = 1 ] && exit 0

if [ -n "$(git status --porcelain --untracked-files=no)" ]; then
  echo "uncommitted changes in the repo: commit or stash them first" >&2; exit 2
fi

# 1. Files whose names carry the id.
mv_id() { [ "$1" = "$2" ] || git mv "$1" "$2"; }
mv_id "data/$OLD_ID.desktop" "data/$ID.desktop"
mv_id "data/$OLD_ID.metainfo.xml" "data/$ID.metainfo.xml"
mv_id "data/icons/hicolor/scalable/apps/$OLD_ID.svg" "data/icons/hicolor/scalable/apps/$ID.svg"
mv_id "data/icons/hicolor/symbolic/apps/$OLD_ID-symbolic.svg" "data/icons/hicolor/symbolic/apps/$ID-symbolic.svg"
mv_id "$OLD_ID.yml" "$ID.yml"

# 2. Names inside them. Exact strings only; the id first (it never contains the name or command).
python3 - "$OLD_ID" "$ID" "$OLD_NAME" "$NAME" "$OLD_BIN" "$BIN" "$OLD_URL" "$URL" \
  "data/$ID.desktop" "data/$ID.metainfo.xml" "$ID.yml" <<'PY'
import sys, re
old_id, new_id, old_name, new_name, old_bin, new_bin, old_url, new_url, *files = sys.argv[1:]
for f in files:
    s = open(f).read()
    keep = []
    # Lines that point at an app we import from keep their id (the old id is a source now).
    def protect(m):
        keep.append(m.group(0)); return f"\0{len(keep)-1}\0"
    s = re.sub(r".*--filesystem=~/\.var/app/.*", protect, s)
    s = s.replace(old_url, new_url).replace(old_id, new_id).replace(old_name, new_name)
    s = re.sub(rf"(?<![A-Za-z0-9.-]){re.escape(old_bin)}(?![A-Za-z0-9-])", new_bin, s)
    s = re.sub(r"\0(\d+)\0", lambda m: keep[int(m.group(1))], s)
    open(f, "w").write(s)
PY

# 3. The import source: the old id gets a read-only mount in the manifest.
if [ "$NEW_IMPORT" != "$OLD_IMPORT" ]; then
  python3 - "$ID.yml" "$OLD_ID" <<'PY'
import sys
f, old = sys.argv[1:]
lines = open(f).read().split("\n")
new = f"  - --filesystem=~/.var/app/{old}:ro"
if new not in lines:
    idx = max(i for i, l in enumerate(lines) if "--filesystem=~/.var/app/" in l)
    lines.insert(idx + 1, new)
open(f, "w").write("\n".join(lines))
PY
fi

# 4. branding.env itself.
python3 - "$NAME" "$ID" "$BIN" "$SLUG" "$URL" "$NEW_IMPORT" <<'PY'
import sys, re
name, app_id, bin_, slug, url, imp = sys.argv[1:]
vals = {"APP_NAME": name, "APP_ID": app_id, "APP_BIN": bin_, "APP_SLUG": slug, "APP_REPO_URL": url, "IMPORT_FROM": imp}
s = open("branding.env").read()
for k, v in vals.items():
    s, n = re.subn(rf'^{k}=.*$', f'{k}="{v}"', s, flags=re.M)
    assert n == 1, k
open("branding.env", "w").write(s)
PY
git add -A branding.env data "$ID.yml"

# 5. Leftovers: the old id/name/command anywhere they should not be.
echo "== leftover check"
LEFT=$(git grep -n -I -F -e "$OLD_ID" -e "$OLD_NAME" -- . ':!docs/FORK.md' ':!scripts/set-name.sh' \
  | grep -v -e '--filesystem=~/.var/app/' -e '^branding.env:[0-9]*:IMPORT_FROM=' || true)
if [ -n "$LEFT" ]; then echo "$LEFT"; echo "!! old name still present above (check before shipping)"; else echo "none"; fi

# 6. Build: the app crate's tests compile it under the new name and check the branding.
if [ "$BUILD_IT" = 1 ]; then
  echo "== build and test (scripts/test.sh -p matras)"
  scripts/test.sh -p matras
fi

git --no-pager diff --cached --stat
if [ "$COMMIT" = 1 ]; then
  git commit -q -m "Name: $NAME ($ID)

Renamed with scripts/set-name.sh from $OLD_NAME ($OLD_ID). First start imports from: $NEW_IMPORT.

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
  echo "committed: $(git log -1 --oneline)"
fi
cat <<EOF

Next steps (by hand, see docs/FORK.md "Renaming"):
  - bump NURA_VERSION in branding.env + a <release> line in data/$ID.metainfo.xml (a rename is a minor bump)
  - rename the repos: Gitea bobray/$OLD_SLUG -> $SLUG, GitHub BallParkBanter/$OLD_SLUG -> $SLUG, then
      git remote set-url origin ssh://git@git.bray.house:2222/bobray/$SLUG.git
      git remote set-url github git@github.com:BallParkBanter/$SLUG.git
  - rename the folder: mv ~/projects/$OLD_SLUG ~/projects/$SLUG (build output moves to ~/build/$SLUG)
  - build: scripts/build-aarch64.sh -> dist/$SLUG-<version>-<hash>-aarch64.flatpak
EOF
