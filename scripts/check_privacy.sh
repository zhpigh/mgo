#!/bin/bash
# Strict Phase 1 privacy scan for tracked repository files.
#
# Ported from the Phase 0 gate (commit 14e8aa515576ec56b869f790c0e5b23d538f0f1f)
# and extended for the Phase 1 tree.
#
# The Phase 0 script ran `cargo test -p mgo-protocol text_never_persisted`.
# That is a heavy Rust command, so this Phase 1 version keeps the privacy gate
# *light*: it only uses git, grep and the filesystem, and it statically checks
# that the redaction regression still exists in the protocol crate. The
# redaction regression itself is executed by the heavy gate
# (`just test` -> `cargo test --workspace`).
#
# The scan fails on:
#   * real message bodies / raw text reaching a log or print path,
#   * credentials, tokens, API keys and private keys,
#   * tracked `.env` files,
#   * local absolute home-directory paths.
#
# Scope: every git-tracked file plus every untracked, non-ignored file in the
# working tree. The Phase 1 surfaces named below are inside that scope and are
# additionally reported per scope so a reviewer can confirm they were scanned:
#   crates/mgo-daemon/src/phone_api
#   crates/mgo-desktop-runtime (authority runtime, desktop API, audit sink)
#   crates/mgo-backend-*   (platform backend crates)
#   docs/
#
# Exit codes: 0 when the scan is clean, 1 when any finding is reported.

set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT" || exit 1

FAILURES=0
SCANNED=0

PHASE1_SCOPES=(
  "crates/mgo-daemon/src/phone_api"
  "crates/mgo-daemon/src/phone_api_server.rs"
  "crates/mgo-desktop-runtime"
  "crates/mgo-backend-android"
  "crates/mgo-backend-macos"
  "crates/mgo-backend-windows"
  "crates/mgo-backend-linux"
  "crates/mgo-desktop-host"
  "docs"
)

report() {
  printf 'privacy: %s\n' "$1" >&2
  FAILURES=$((FAILURES + 1))
}

# Portable across BSD and GNU mktemp. GNU mktemp treats `-t` as a prefix and
# requires at least three X's; the BSD form fails there and leaves the list
# empty, which used to turn this gate into a silent no-op. A template with an
# explicit X run works on both.
if ! LIST="$(mktemp "${TMPDIR:-/tmp}/mgo-privacy-files.XXXXXX")"; then
  printf 'privacy: could not create the temporary file list\n' >&2
  exit 1
fi
if [ -z "$LIST" ] || [ ! -f "$LIST" ]; then
  printf 'privacy: temporary file list was not created; refusing to report a result\n' >&2
  exit 1
fi
trap 'rm -f "$LIST"' EXIT

# Tracked files plus untracked, non-ignored files.
git ls-files -z >> "$LIST"
git ls-files -o --exclude-standard -z >> "$LIST"

if [ ! -s "$LIST" ]; then
  report "no repository files were found to scan"
  exit 1
fi

echo "privacy: scanning tracked and untracked (non-ignored) repository files" >&2

while IFS= read -r -d '' file; do
  if [ -f "$file" ] && [ -r "$file" ] && [ -s "$file" ]; then
    SCANNED=$((SCANNED + 1))
  fi
done < "$LIST"

# A privacy gate that scans zero files must never look like a pass. State the
# count unconditionally and fail when it is zero.
printf 'privacy: %s repository files in scan scope\n' "$SCANNED" >&2
if [ "$SCANNED" -eq 0 ]; then
  report "no repository files were found to scan"
  exit 1
fi

# Scan one regular expression over every file in scope.
scan() {
  local label="$1"
  local pattern="$2"
  local file hits
  local found=0
  while IFS= read -r -d '' file; do
    [ -f "$file" ] || continue
    [ -r "$file" ] || continue
    [ -s "$file" ] || continue
    hits="$(grep -aInE -- "$pattern" "$file" 2>/dev/null)"
    if [ -n "$hits" ]; then
      printf 'privacy: %s :: %s\n' "$label" "$file" >&2
      printf '%s\n' "$hits" | sed 's/^/privacy:   /' >&2
      found=1
    fi
  done < "$LIST"
  if [ "$found" -ne 0 ]; then
    FAILURES=$((FAILURES + 1))
  fi
}

# 1. Local absolute home-directory paths in tracked files.
scan "absolute home directory path" '/(Users|home)/[A-Za-z0-9._-]+/'

# 2. Credentials, tokens, keys and private keys.
scan "private key material" '-----BEGIN (RSA |EC |DSA |OPENSSH |PGP )?PRIVATE KEY-----'
scan "aws access key id" '(AKIA|ASIA)[0-9A-Z]{16}'
scan "github token" '(gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,})'
scan "slack token" 'xox[baprs]-[A-Za-z0-9-]{10,}'
scan "google api key" 'AIza[0-9A-Za-z_-]{35}'
scan "json web token" 'eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}'
scan "assigned credential" '(secret|password|passwd|api[_-]?key|access[_-]?key|auth[_-]?token)[[:space:]]*[:=][[:space:]]*.?[A-Za-z0-9/+_.-]{16,}'

# 3. Tracked .env files.
while IFS= read -r -d '' file; do
  case "$(basename "$file")" in
    .env|.env.*)
      report "tracked environment file: $file"
      ;;
  esac
done < "$LIST"

# 4. Raw message bodies / text reaching a print or log path in Rust sources.
while IFS= read -r -d '' file; do
  case "$file" in
    *.rs) ;;
    *) continue ;;
  esac
  [ -f "$file" ] || continue
  hits="$(grep -aInE -- '(println!|eprintln!|dbg!|trace!|debug!|info!|warn!|error!).*(InputText|input_text|\btext\b)' "$file" 2>/dev/null)"
  if [ -n "$hits" ]; then
    printf 'privacy: possible raw text log path :: %s\n' "$file" >&2
    printf '%s\n' "$hits" | sed 's/^/privacy:   /' >&2
    FAILURES=$((FAILURES + 1))
  fi
done < "$LIST"

# 5. The protocol redaction regression must still exist in source; it is
#    executed by the heavy gate (just test).
if ! grep -aq "text_never_persisted" crates/mgo-protocol/src/lib.rs; then
  report "protocol redaction regression text_never_persisted is missing from crates/mgo-protocol/src/lib.rs"
fi

# 6. Report the Phase 1 scope coverage explicitly.
for scope in "${PHASE1_SCOPES[@]}"; do
  if [ -d "$scope" ]; then
    count="$(find "$scope" -type f 2>/dev/null | wc -l | tr -d ' ')"
    printf 'privacy: scope scanned: %s (%s files)\n' "$scope" "$count" >&2
  elif [ -f "$scope" ]; then
    printf 'privacy: scope scanned: %s (1 file)\n' "$scope" >&2
  else
    printf 'privacy: scope absent (not present in this tree): %s\n' "$scope" >&2
  fi
done

if [ "$FAILURES" -ne 0 ]; then
  printf 'privacy: %s finding group(s) reported; the tree is not privacy-clean\n' "$FAILURES" >&2
  exit 1
fi

printf 'privacy: %s file scans clean; redaction regression present in source; no tracked .env files\n' "$SCANNED"
