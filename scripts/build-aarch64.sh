#!/usr/bin/env bash
# scripts/build-aarch64.sh: cross-compile for the phone (aarch64) and pack a Flatpak bundle in dist/.
# Same method as the original ~/build/matras/tools/build-aarch64.sh (homefront1-3 builds):
#   1. `cargo fetch` (no build scripts run) downloads crates, with network;
#   2. `cargo build` runs inside bwrap: host filesystem read-only, only the build folder and
#      the cargo home writable, no network. Upstream and crate build scripts cannot touch
#      anything else. (qemu-aarch64-static is not installed, so flatpak-builder --arch=aarch64
#      is not an option on ROG-STRIX.)
# Needs: aarch64-linux-gnu-gcc, the aarch64 GNOME SDK (flatpak --user), rustup target aarch64.
set -euo pipefail
source "$(dirname "$0")/env.sh"
require_clean
TARGET=aarch64-unknown-linux-gnu
export PATH=$HOME/.cargo/bin:$HOME/build/matras/hosttools/bin:$PATH

SDK=$(flatpak info --user -l "org.gnome.Sdk/aarch64/$GNOME")/files
SYSROOT=$BUILD/sysroot-aarch64
mkdir -p "$SYSROOT"
ln -sfn "$SDK" "$SYSROOT/usr"
ln -sfn usr/lib "$SYSROOT/lib"
LDS=$BUILD/ldscripts-aarch64
rm -rf "$LDS"; mkdir -p "$LDS"
for f in "$SDK"/lib/aarch64-linux-gnu/*.so; do
  if [ -f "$f" ] && head -c 64 "$f" | grep -q 'GNU ld script'; then
    sed -e "s#/usr/lib/#$SDK/lib/#g" -e "s#\([ (]\)/lib/#\1$SDK/lib/#g" "$f" > "$LDS/$(basename "$f")"
  fi
done

(cd "$R" && cargo fetch --locked)

bwrap --ro-bind / / --dev /dev --proc /proc --tmpfs /tmp --bind "$BUILD" "$BUILD" --bind "$CARGO_HOME" "$CARGO_HOME" \
  --unshare-net --unshare-pid --die-with-parent --chdir "$R" \
  --setenv CARGO_HOME "$CARGO_HOME" --setenv CARGO_NET_OFFLINE true \
  --setenv PKG_CONFIG_ALLOW_CROSS 1 \
  --setenv PKG_CONFIG_SYSROOT_DIR "$SYSROOT" \
  --setenv PKG_CONFIG_LIBDIR "$SYSROOT/usr/lib/aarch64-linux-gnu/pkgconfig:$SYSROOT/usr/share/pkgconfig" \
  --setenv CC_aarch64_unknown_linux_gnu aarch64-linux-gnu-gcc \
  --setenv CXX_aarch64_unknown_linux_gnu aarch64-linux-gnu-g++ \
  --setenv CFLAGS_aarch64_unknown_linux_gnu "--sysroot=$SYSROOT" \
  --setenv AR_aarch64_unknown_linux_gnu aarch64-linux-gnu-ar \
  --setenv CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER aarch64-linux-gnu-gcc \
  --setenv CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS "-L $LDS -C link-arg=--sysroot=$SYSROOT" \
  --setenv CARGO_TARGET_DIR "$BUILD/target-aarch64" --setenv PATH "$PATH" \
  cargo build --release --locked --offline -p matras --target $TARGET
package aarch64 "$BUILD/target-aarch64/$TARGET/release/matras" aarch64-linux-gnu-strip
file "$BUILD/flatpak-aarch64/files/bin/$APP_BIN"
