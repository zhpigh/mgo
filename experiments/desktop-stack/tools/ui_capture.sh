#!/bin/sh
# Capture the real UI of both spike shells on this build machine.
#
# The capture is a rendering check of the local shells over deterministic mock state.
# It is not a real-device, real-account, or real-user-session check.
#
# No pointer or keyboard input is synthesised: the script only launches the app, reads
# the CoreGraphics window inventory, and asks `screencapture -l` for that window's own
# pixels. It never activates the app and never moves the pointer.
#
# A window is only captured once it is realized (onscreen=true and a non-zero size);
# a window that exists but is not yet realized cannot be captured by `screencapture`,
# so the script waits for a usable window and retries the capture a few times.
#
# Usage: sh tools/ui_capture.sh <output-directory>
set -u
ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT" || exit 1
OUT=${1:-reports/raw/desktop-stack-spike-2026-12-06/ui-capture}
mkdir -p "$OUT"

for candidate in tauri slint; do
  case "$candidate" in
    tauri) APP=mgo-desktop-tauri; BIN=target/release/mgo-desktop-tauri ;;
    slint) APP=mgo-desktop-slint; BIN=target/release/mgo-desktop-slint ;;
  esac
  LOG=$OUT/$candidate-commands.txt
  {
    echo "candidate=$candidate"
    echo "app_display_name=$APP"
    echo "launch_command=$BIN --auto-exit-ms 180000"
  } > "$LOG"

  "$BIN" --auto-exit-ms 180000 > "$OUT/$candidate-app.stdout.log" 2> "$OUT/$candidate-app.stderr.log" &
  PID=$!
  echo "launch_pid=$PID" >> "$LOG"

  WINDOW_ID=""
  TRIES=0
  while [ "$TRIES" -lt 60 ]; do
    TRIES=$((TRIES + 1))
    INVENTORY=$(swift tools/window_list.swift "$APP" 2>> "$LOG")
    WINDOW_ID=$(printf '%s\n' "$INVENTORY" | awk '
      $0 ~ /title=mgo / && $0 ~ /onscreen=true/ {
        split($0, f, "width="); split(f[2], w, " ");
        if (w[1] + 0 > 0) { split($0, id, "window_id="); split(id[2], n, " "); print n[1]; exit }
      }')
    [ -n "$WINDOW_ID" ] && break
    sleep 1
  done
  echo "command=swift tools/window_list.swift $APP" >> "$LOG"
  printf '%s\n' "$INVENTORY" > "$OUT/$candidate-windows.txt"
  echo "window_id=$WINDOW_ID" >> "$LOG"
  if [ -z "$WINDOW_ID" ]; then
    echo "capture_status=FAILED: no realized window with title 'mgo' appeared after $TRIES probes" >> "$LOG"
    kill "$PID" 2> /dev/null
    wait "$PID" 2> /dev/null
    continue
  fi

  CAPTURE_EXIT=1
  ATTEMPT=0
  while [ "$ATTEMPT" -lt 5 ] && [ "$CAPTURE_EXIT" -ne 0 ]; do
    ATTEMPT=$((ATTEMPT + 1))
    echo "command=screencapture -x -l $WINDOW_ID $OUT/$candidate-window.png (attempt $ATTEMPT)" >> "$LOG"
    screencapture -x -l "$WINDOW_ID" "$OUT/$candidate-window.png" >> "$LOG" 2>&1
    CAPTURE_EXIT=$?
    echo "screencapture_exit=$CAPTURE_EXIT" >> "$LOG"
    if [ "$CAPTURE_EXIT" -ne 0 ]; then
      sleep 1
    fi
  done

  if [ "$CAPTURE_EXIT" -eq 0 ] && [ -s "$OUT/$candidate-window.png" ]; then
    echo "capture_status=OK" >> "$LOG"
  else
    echo "capture_status=FAILED: screencapture_exit=$CAPTURE_EXIT" >> "$LOG"
  fi

  kill "$PID" 2> /dev/null
  wait "$PID" 2> /dev/null
  echo "app_terminated_by_worker=kill $PID" >> "$LOG"
done

ls -l "$OUT" | sed 's/^/file: /' > "$OUT/capture-summary.txt" 2>&1
cat "$OUT/capture-summary.txt"
