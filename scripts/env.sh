# Sourced by the other scripts: repo root, branding values, build folders.
# Build output lives outside the repo, in ~/build/<APP_SLUG> (override with NURA_BUILD).
R=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
# shellcheck disable=SC1091
source "$R/branding.env"
# Host cargo (rustup) for `cargo fetch`; compiling happens in the SDK or a bwrap sandbox.
export PATH=$HOME/.cargo/bin:$PATH
BUILD=${NURA_BUILD:-$HOME/build/$APP_SLUG}
# Crates are shared with the original ~/build/matras checkout when it exists (saves ~1 GB).
if [ -z "${CARGO_HOME:-}" ]; then
  if [ -d "$HOME/build/matras/cargo-home" ]; then CARGO_HOME=$HOME/build/matras/cargo-home; else CARGO_HOME=$BUILD/cargo-home; fi
fi
export CARGO_HOME
mkdir -p "$BUILD" "$CARGO_HOME"
GNOME=$(awk '/^runtime-version:/{v=$2; gsub(/["\047]/,"",v); print v; exit}' "$R/$APP_ID.yml")
# finish-args from the manifest, one per line.
finish_args() { awk '/^finish-args:/{f=1;next} f&&/^[^ #]/{f=0} f&&/^ *- --/{sub(/^ *- /,"");print}' "$R/$APP_ID.yml"; }
# Short hash, with -dirty when tracked files differ from HEAD (same rule as build.rs).
git_hash() {
  local h; h=$(git -C "$R" rev-parse --short=7 HEAD)
  [ -n "$(git -C "$R" status --porcelain --untracked-files=no)" ] && h="$h-dirty"
  echo "$h"
}

# package <arch> <binary>: wrap a built binary into a single-file Flatpak bundle in $R/dist:
#   dist/<slug>-<version>-<hash>-<arch>.flatpak, dist/<slug>-<arch>.flatpak (newest, same file)
#   and dist/<slug>-<arch>.build-info ("version hash date"), as nura-design RELEASES.md says.
package() {
  local arch=$1 bin=$2 strip=${3:-strip}
  local B=$BUILD/flatpak-$arch REPO=$BUILD/repo-$arch hash date
  hash=$(git_hash); date=$(date +%Y-%m-%d)
  rm -rf "$B" "$REPO"
  flatpak build-init --arch="$arch" "$B" "$APP_ID" org.gnome.Sdk org.gnome.Platform "$GNOME"
  install -Dm755 "$bin" "$B/files/bin/$APP_BIN"
  $strip "$B/files/bin/$APP_BIN"
  install -Dm644 "$R/data/$APP_ID.desktop" "$B/files/share/applications/$APP_ID.desktop"
  install -Dm644 "$R/data/$APP_ID.metainfo.xml" "$B/files/share/metainfo/$APP_ID.metainfo.xml"
  # Figtree Bold for the team name (shoptalk #27), under the SIL Open Font License 1.1, whose
  # text travels with it. Fonts in /app/share/fonts are found by the runtime's fontconfig.
  install -Dm644 "$R/data/fonts/Figtree-Bold.ttf" "$B/files/share/fonts/Figtree-Bold.ttf"
  install -Dm644 "$R/data/fonts/OFL-Figtree.txt" "$B/files/share/licenses/$APP_ID/OFL-Figtree.txt"
  # Every size the launcher and About use, each drawn from the SVG (sharper at 32-64 px than a
  # scaled-down 128).
  for s in 32 48 64 128 256 512; do
    mkdir -p "$B/files/share/icons/hicolor/${s}x${s}/apps"
    rsvg-convert -w $s -h $s -o "$B/files/share/icons/hicolor/${s}x${s}/apps/$APP_ID.png" \
      "$R/data/icons/hicolor/scalable/apps/$APP_ID.svg"
  done
  # No SVG icons in the export: flatpak build-export checks icons through glycin, which has no
  # SVG loader in the GNOME 49/50 SDKs (same note as upstream's manifest).
  mapfile -t FINISH < <(finish_args)
  # Homefront patched GTK: touch scrolling without the start jump, moved once per frame (homefront#191).
  if [ "$arch" = aarch64 ]; then "$R/../nura-design/tools/bundle-patched-gtk.sh" "$B" "$APP_BIN" "$GNOME"; fi
  flatpak build-finish "$B" --command="$APP_BIN" "${FINISH[@]}"
  ostree init --mode=archive-z2 --repo="$REPO"
  ostree config --repo="$REPO" set core.min-free-space-percent 0
  flatpak build-export --arch="$arch" "$REPO" "$B" master
  mkdir -p "$R/dist"
  local out="$R/dist/$APP_SLUG-$NURA_VERSION-$hash-$arch.flatpak"
  flatpak build-bundle --arch="$arch" "$REPO" "$out" "$APP_ID" master \
    --runtime-repo=https://dl.flathub.org/repo/flathub.flatpakrepo
  cp -f "$out" "$R/dist/$APP_SLUG-$arch.flatpak"
  echo "$NURA_VERSION $hash $date" > "$R/dist/$APP_SLUG-$arch.build-info"
  local mark; mark=$(f="$B/files/bin/$APP_BIN"; [ -e "$f-bin" ] && f="$f-bin"; LC_ALL=C grep -ao 'nura-build:[^;]*;' "$f" | head -1)
  echo "== $APP_NAME ($APP_ID) $NURA_VERSION ($hash, $date), based on Matras $(awk -F'"' '/^version =/{print $2; exit}' "$R/Cargo.toml")"
  echo "== marker: $mark"
  ls -l "$out"
}

# Only committed builds go on the phone (RELEASES.md rule 1). ALLOW_DIRTY=1 for local tries.
require_clean() {
  if [[ "$(git_hash)" == *-dirty ]] && [ -z "${ALLOW_DIRTY:-}" ]; then
    echo "uncommitted changes: commit first (or ALLOW_DIRTY=1 for a build that must not go on the phone)" >&2
    exit 2
  fi
}
