#!/bin/sh
# Regenerate the SHA-256 manifest of spike source files.
#
# Scope: Cargo.toml, Cargo.lock, apps/, crates/, tools/ (source only).
# Excluded: apps/tauri/gen/ (generated Tauri schemas), tools/__pycache__,
#           target/ and reports/.
#
# Usage: sh tools/hash_sources.sh [output-file]
set -u
ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT" || exit 1

OUT=${1:-reports/raw/desktop-stack-spike-2026-12-06/spike-source-sha256.txt}
mkdir -p "$(dirname "$OUT")"

{
  echo "# SHA-256 of spike source files"
  echo "# scope: Cargo.toml, Cargo.lock, apps/, crates/, tools/ (source only); gen/ schemas, __pycache__, target/ and reports/ excluded"
  find Cargo.toml Cargo.lock apps crates tools \
    -type f \
    ! -path 'apps/tauri/gen/*' \
    ! -path 'tools/__pycache__/*' \
    ! -name '*.pyc' \
    | LC_ALL=C sort \
    | xargs shasum -a 256
} > "$OUT"

echo "wrote $OUT"
