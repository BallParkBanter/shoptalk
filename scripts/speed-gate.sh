#!/bin/bash
# scripts/speed-gate.sh <label> [v04|v05] [--regrade]: Bo's speed budgets (shoptalk #16), measured in
# the Nura VM copy with real touch and the app's frame log. Prints a pass/fail table; exit 1 on a fail.
# Needs the VM up, vm-touch running in it, the app installed there, and the fake server on :8070.
# Results: ~/build/shoptalk/speed/<label>.{log,json}; commit a run on purpose by copying it into speed/.
set -uo pipefail
exec python3 "$(dirname "$0")/speed_gate.py" "$@"
