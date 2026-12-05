# RSI / quality evidence

This repository establishes initial exact-SHA checks and deterministic mock tests. It does not establish an RSI outcome, production reliability, or measured performance. Each report must distinguish **confirmed** (reproduced) from **plausible** (unverified) review findings. Never fix flaky results by rerun-pass; identify and deterministically resolve or quarantine with reason.

`just check` runs format, clippy, workspace unit tests, ignored tests, doc consistency checks and privacy checks. CI uses the triggering commit SHA and a merge-candidate job on PR synthetic merge commit. The checks prove only source and mock behavior. Device suite is explicitly opt-in and must never use a real account or cause message/data changes.
