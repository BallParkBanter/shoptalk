#!/bin/bash
# scripts/build-x86.sh: build x86_64 inside the GNOME SDK the app ships on (no network) and pack
# a Flatpak bundle in dist/, for the Nura phone copy (VM) and desktop screenshot checks.
# BUNDLE=0 only compiles (what set-name.sh uses to prove a rename builds).
set -euo pipefail
source "$(dirname "$0")/env.sh"
[ "${BUNDLE:-1}" = 1 ] && require_clean
(cd "$R" && cargo fetch --locked >/dev/null)
flatpak run --user --devel --no-documents-portal --filesystem="$R":ro --filesystem="$BUILD" --filesystem="$CARGO_HOME" \
  --unshare=network --env=CARGO_HOME="$CARGO_HOME" --env=CARGO_TARGET_DIR="$BUILD/target-sdk" \
  --env=PATH=/usr/lib/sdk/rust-stable/bin:/usr/bin --command=bash "org.gnome.Sdk//$GNOME" \
  -c "cd '$R' && cargo build --release --offline --locked -p matras 2>&1 | grep -E '^(error|warning)|-->|Finished'"
[ "${BUNDLE:-1}" = 1 ] && package x86_64 "$BUILD/target-sdk/release/matras"
exit 0
