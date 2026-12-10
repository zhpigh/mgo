#!/usr/bin/env bash
# Read-only AI Harness pre-flight for `mgo` across all 7 OSes / 4 directions.
# Runs `mgo doctor --json` and, when the local daemon is reachable, `mgo devices --json`.
#
# Usage:
#   ./skills/mgo-control/scripts/preflight.sh [daemon_url]
#   MGO_BIN=./target/debug/mgo ./skills/mgo-control/scripts/preflight.sh http://127.0.0.1:17320

set -euo pipefail

DAEMON_URL="${1:-http://127.0.0.1:17320}"
MGO_BIN="${MGO_BIN:-mgo}"

echo "==> 1. mgo doctor --json (read-only host/toolchain/runtime probe)" >&2
DOCTOR_JSON="$("${MGO_BIN}" --daemon-url "${DAEMON_URL}" doctor --json)"
printf '%s\n' "${DOCTOR_JSON}"

if printf '%s' "${DOCTOR_JSON}" | grep -q '"daemon_reachable":[[:space:]]*true'; then
  echo "==> 2. mgo devices --json (read-only target discovery)" >&2
  "${MGO_BIN}" --daemon-url "${DAEMON_URL}" devices --json
else
  echo "==> 2. Skipping mgo devices --json (mgo daemon not reachable at ${DAEMON_URL}; start with: mgo daemon)" >&2
fi
