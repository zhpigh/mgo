#!/bin/bash
set -euo pipefail
cargo test -p mgo-protocol text_never_persisted
if grep -R --exclude-dir=target --exclude='*.lock' -nE 'println!.*(InputText|text)' crates; then
  echo 'possible raw text log path' >&2
  exit 1
fi
echo 'privacy checks: redaction unit test passed; no obvious raw text println path'
