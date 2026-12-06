export CARGO_BUILD_JOBS := "2"
export RUST_TEST_THREADS := "2"
export CMAKE_BUILD_PARALLEL_LEVEL := "2"
export MAKEFLAGS := "-j2"

check:
  python3 scripts/check_disk.py
  python3 scripts/check_resources.py
  cargo fmt --all -- --check
  cargo clippy --workspace --all-targets -- -D warnings
  cargo test --workspace -- --test-threads=2
  cargo test --workspace -- --ignored --test-threads=2
  python3 scripts/check_docs.py
  bash scripts/check_privacy.sh
  cargo build -p mgo-daemon -p mgo-cli -p mgo-mcp
  python3 tests/integration/daemon_smoke.py
  python3 tests/integration/stdio_contract.py
  python3 tests/integration/mock_contract.py
  python3 tests/integration/cli_contract.py
  python3 tests/integration/mcp_contract.py
  python3 tests/integration/failure_injection.py
  python3 tests/integration/disk_preflight_test.py
  python3 tests/integration/resource_preflight_test.py
