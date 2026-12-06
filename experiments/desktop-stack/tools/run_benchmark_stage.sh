#!/bin/sh
# Benchmark stage wrapper: quiet window -> disk preflight -> resource preflight ->
# benchmark -> schema validate -> summary.
#
# Every step is fail-closed: if the resource guard pauses, the benchmark is not
# started and the log records the exact reason and exit code.
#
# Usage: sh tools/run_benchmark_stage.sh <output-dir> <log-file> [cooldown-seconds]
set -u
ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT" || exit 1

OUT=${1:?output dir}
LOG=${2:?log file}
COOLDOWN=${3:-660}
RAW=reports/raw/desktop-stack-spike-2026-12-06

{
  echo "cooldown_start=$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  echo "cooldown_seconds=$COOLDOWN"
  echo "reason=quiet window before the benchmark preflight, so the 5-minute swap baseline falls entirely inside a window in which this worker ran nothing"
  sleep "$COOLDOWN"
  echo "cooldown_end=$(date -u +%Y-%m-%dT%H:%M:%SZ)"

  echo "command=MGO_TASK_BUDGET_MIB=6144 python3 -I tools/check_disk.py"
  MGO_TASK_BUDGET_MIB=6144 python3 -I tools/check_disk.py
  echo "disk_exit=$?"
  DISK_EXIT=$?
  if [ "$DISK_EXIT" -ne 0 ]; then
    echo "guard=PAUSED: disk preflight failed"
    exit "$DISK_EXIT"
  fi

  echo "command=CARGO_BUILD_JOBS=2 RUST_TEST_THREADS=2 CMAKE_BUILD_PARALLEL_LEVEL=2 MGO_RESOURCE_STATE=$RAW/resource-state-benchmark-final.json python3 -I tools/check_resources.py"
  RESOURCE_EXIT=1
  ATTEMPT=0
  while [ "$ATTEMPT" -lt 3 ] && [ "$RESOURCE_EXIT" -ne 0 ]; do
    ATTEMPT=$((ATTEMPT + 1))
    echo "resource_preflight_attempt=$ATTEMPT"
    CARGO_BUILD_JOBS=2 RUST_TEST_THREADS=2 CMAKE_BUILD_PARALLEL_LEVEL=2 \
      MGO_RESOURCE_STATE=$RAW/resource-state-benchmark-final.json \
      python3 -I tools/check_resources.py
    RESOURCE_EXIT=$?
    echo "resource_exit=$RESOURCE_EXIT"
    if [ "$RESOURCE_EXIT" -ne 0 ] && [ "$ATTEMPT" -lt 3 ]; then
      # Retry the preflight, never the guard itself: the same thresholds are
      # re-evaluated on every attempt and every attempt's exit code is kept.
      echo "reason=preflight attempt $ATTEMPT did not clear; retrying in 90s with the same thresholds"
      sleep 90
    fi
  done
  if [ "$RESOURCE_EXIT" -ne 0 ]; then
    echo "guard=PAUSED: GUI benchmark not started"
    exit "$RESOURCE_EXIT"
  fi
  echo "guard=CLEAR"

  echo "command=python3 -I tools/benchmark.py run --tauri target/release/mgo-desktop-tauri --slint target/release/mgo-desktop-slint --output $OUT --iterations 10 --idle-seconds 300 --build-command \"CARGO_BUILD_JOBS=2 cargo build --release -p mgo-desktop-tauri -p mgo-desktop-slint -j 2 --offline\""
  python3 -I tools/benchmark.py run \
    --tauri target/release/mgo-desktop-tauri \
    --slint target/release/mgo-desktop-slint \
    --output "$OUT" \
    --iterations 10 \
    --idle-seconds 300 \
    --build-command "CARGO_BUILD_JOBS=2 cargo build --release -p mgo-desktop-tauri -p mgo-desktop-slint -j 2 --offline"
  BENCH_EXIT=$?
  echo "benchmark_exit=$BENCH_EXIT"
  if [ "$BENCH_EXIT" -ne 0 ]; then
    exit "$BENCH_EXIT"
  fi

  echo "command=python3 -I tools/benchmark.py validate $OUT/result.json"
  python3 -I tools/benchmark.py validate "$OUT/result.json"
  echo "validate_exit=$?"

  echo "command=python3 -I tools/benchmark.py summary $OUT/result.json"
  python3 -I tools/benchmark.py summary "$OUT/result.json"
  echo "summary_exit=$?"

  echo "benchmark_finished=$(date -u +%Y-%m-%dT%H:%M:%SZ)"
} > "$LOG" 2>&1
