check:
  python3 scripts/check_disk.py
  cargo fmt --all -- --check
  cargo clippy --workspace --all-targets -- -D warnings
  cargo test --workspace
  cargo test --workspace -- --ignored
  python3 scripts/check_docs.py
  bash scripts/check_privacy.sh
  cargo build -p mgo-daemon
  python3 tests/integration/daemon_smoke.py
  python3 tests/integration/disk_preflight_test.py
