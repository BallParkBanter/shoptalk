#!/bin/bash
# scripts/fake-server.sh: (re)start the fake Mattermost server for the Nura VM copy on 127.0.0.1:8070
# (the VM reaches it as 10.0.2.2:8070). Built for the host; made-up people and channels only.
set -euo pipefail
source "$(dirname "$0")/env.sh"
BIN="$BUILD/target-host/release/matras-testserver"
(cd "$R" && CARGO_TARGET_DIR="$BUILD/target-host" cargo build -q --release -p matras-testserver)
for p in $(ps -eo pid,comm | awk '$2 ~ /^matras-testserv/ {print $1}'); do
  case "$(readlink /proc/$p/exe)" in "$BIN"*) kill "$p";; esac
done
sleep 1
cd "$R"
env -u MM_BRIDGE_URL -u MM_BRIDGE_SECRET MM_THREAD_REPLIES=40 MM_BOT_SECONDS=100000 \
  MM_IMAGE_BASE=10.0.2.2:8070 MM_TESTSERVER_ADDR=127.0.0.1:8070 \
  setsid nohup "$BIN" > "$BUILD/fake-server.log" 2>&1 < /dev/null &
sleep 1
curl -s -o /dev/null -w 'fake server on :8070: %{http_code}\n' http://127.0.0.1:8070/static/poster.jpg
