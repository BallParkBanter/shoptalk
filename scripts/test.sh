#!/bin/bash
# scripts/test.sh [cargo args]: build and run the workspace tests (x86_64) inside the GNOME SDK
# the app ships on, with no network. Prints the summary lines and the total.
#   scripts/test.sh                  all tests
#   scripts/test.sh -p matras nura   only matching tests
set -uo pipefail
source "$(dirname "$0")/env.sh"
(cd "$R" && cargo fetch --locked >/dev/null 2>&1)
flatpak run --user --devel --no-documents-portal --filesystem="$R":ro --filesystem="$BUILD" --filesystem="$CARGO_HOME" \
  --unshare=network --env=CARGO_HOME="$CARGO_HOME" --env=CARGO_TARGET_DIR="$BUILD/target-sdk" \
  --env=PATH=/usr/lib/sdk/rust-stable/bin:/usr/bin --command=bash "org.gnome.Sdk//$GNOME" \
  -c "cd '$R' && cargo test --release --offline --locked --no-fail-fast ${*:---workspace} 2>&1" > "$BUILD/test.log"
rc=$?
grep -E '^(error|warning: unused)|test result|FAILED|panicked' "$BUILD/test.log" | head -40
awk '/test result/{for(i=1;i<=NF;i++) if($i=="passed;") p+=$(i-1); else if($i=="failed;") f+=$(i-1)} END{printf "TOTAL passed=%d failed=%d\n", p, f}' "$BUILD/test.log"
echo "full log: $BUILD/test.log"
exit $rc
