#!/usr/bin/env bash
# Drive any mgo v2 target (attached phone, local desktop, or paired remote node)
# through the scriptable `mgo --json` CLI.
#
# Usage:
#   ./examples/scripts/drive-target.sh [device_id] [daemon_url]
#   MGO_BIN=./target/debug/mgo ./examples/scripts/drive-target.sh mock-android-01 http://127.0.0.1:17320

set -euo pipefail

DEVICE_ID="${1:-mock-android-01}"
DAEMON_URL="${2:-http://127.0.0.1:17320}"
MGO_BIN="${MGO_BIN:-mgo}"

echo "==> 1. Discovering devices on ${DAEMON_URL}"
"${MGO_BIN}" --daemon-url "${DAEMON_URL}" --json devices >/dev/null

echo "==> 2. Opening fenced session for ${DEVICE_ID}"
SESSION_JSON="$("${MGO_BIN}" --daemon-url "${DAEMON_URL}" --json sessions open --device "${DEVICE_ID}")"
SESSION_ID="$(python3 -c 'import json,sys; print(json.load(sys.stdin)["session_id"])' <<< "${SESSION_JSON}")"
echo "    session_id=${SESSION_ID}"

cleanup() {
  "${MGO_BIN}" --daemon-url "${DAEMON_URL}" --json sessions close --session "${SESSION_ID}" >/dev/null 2>&1 || true
}
trap cleanup EXIT

echo "==> 3. Read-only observe snapshot"
"${MGO_BIN}" --daemon-url "${DAEMON_URL}" --json observe --session "${SESSION_ID}" \
  | python3 -c 'import json,sys; d=json.load(sys.stdin); assert d["width"]>0 and d["png_base64"]; print("    observed {}x{} nodes={} is_mock={}".format(d["width"], d["height"], len(d["ui_nodes"]), d["is_mock"]))'

echo "==> 4. Executing fenced AI Tap action"
"${MGO_BIN}" --daemon-url "${DAEMON_URL}" --json action --session "${SESSION_ID}" tap 150 220 \
  | python3 -c 'import json,sys; d=json.load(sys.stdin); assert d["outcome"]["status"]=="sent"; print("    outcome={} effect={}".format(d["outcome"]["status"], d["outcome"]["verified_effect"]))'

echo "==> 5. Human 0ms takeover blocks AI (expect non-zero exit + HUMAN_CONTROL_ACTIVE)"
"${MGO_BIN}" --daemon-url "${DAEMON_URL}" --json takeover --session "${SESSION_ID}" --reason "script_demo" >/dev/null
if "${MGO_BIN}" --daemon-url "${DAEMON_URL}" --json action --session "${SESSION_ID}" tap 100 100 >/dev/null 2>&1; then
  echo "ERROR: AI action unexpectedly succeeded while human held control" >&2
  exit 1
fi
echo "    blocked as expected (HUMAN_CONTROL_ACTIVE)"

echo "==> 6. Human release + audit check"
"${MGO_BIN}" --daemon-url "${DAEMON_URL}" --json release --session "${SESSION_ID}" >/dev/null
"${MGO_BIN}" --daemon-url "${DAEMON_URL}" --json audit --session "${SESSION_ID}" \
  | python3 -c 'import json,sys; d=json.load(sys.stdin); assert d["coverage_complete"]; print("    audit entries={} coverage_complete={}".format(d["total_entries"], d["coverage_complete"]))'

echo "OK: drive-target.sh completed cleanly for ${DEVICE_ID}"
