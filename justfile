# mgo Phase 1 quality gate.
#
# Ported from the Phase 0 gate (commit 14e8aa515576ec56b869f790c0e5b23d538f0f1f)
# and adapted to the Phase 1 integration tree. See docs/quality-gate-phase1.md.
#
# Machine-wide policy: at most **1 heavy build/test** on this host. Every heavy
# stage below is a separate recipe so a single stage can be run while holding
# the machine-wide heavy slot. The four export caps are the only parallelism
# the gate is allowed to use.
export CARGO_BUILD_JOBS := "2"
export RUST_TEST_THREADS := "2"
export CMAKE_BUILD_PARALLEL_LEVEL := "2"
export MAKEFLAGS := "-j2"

# Phase 1 workspace crates that exist in this tree and own a runnable surface.
# Only these are selected for the binary build stage; the workspace-wide
# lint/test stages select every existing workspace member on their own.
DAEMON_CRATE := "mgo-daemon"
CLI_CRATE := "mgo-cli"
MCP_CRATE := "mgo-mcp"

# Default goal: the full gate, in the Phase 0 recipe order.
default: check

# Light preflight: free space and machine resource guard. No Rust toolchain.
preflight:
    python3 scripts/check_disk.py
    python3 scripts/check_resources.py

# Light policy gate: gate documentation, skill-package drift, source-drop
# declarations, and privacy scan.
policy:
    python3 scripts/check_docs.py
    python3 scripts/check_integration_scripts.py
    python3 scripts/check_skill_package.py
    python3 scripts/check_source_drop.py
    bash scripts/check_privacy.sh

# Light checks only: preflight + policy. Safe to run without the heavy slot.
check-fast: preflight policy

# Heavy stage 1: Rust static analysis for every existing workspace member.
lint:
    cargo fmt --all -- --check
    cargo clippy --workspace --all-targets -- -D warnings

# Heavy stage 1b: compile the target-gated crates for the platforms this host
# does not build. The lint and test stages above compile only the host's own
# target, so a `cfg(target_os = "windows")` or `cfg(target_os = "macos")`
# module is never compiled by them. This stage closes that gap. It proves
# compilation for another target; it proves nothing about behaviour there.
cross-target:
    python3 scripts/check_cross_target.py

# Heavy stage 2: Rust unit tests, then the ignored suite.
test:
    cargo test --workspace --no-fail-fast -- --test-threads=2
    cargo test --workspace -- --ignored --test-threads=2

# Heavy stage 3: build the Phase 1 runnable surfaces used by the contract tests.
build-daemon:
    cargo build -p {{DAEMON_CRATE}} -p {{CLI_CRATE}} -p {{MCP_CRATE}}

# Heavy stage 4: mock-only integration contracts. Requires build-daemon output.
integration:
    python3 tests/integration/daemon_smoke.py
    python3 tests/integration/stdio_contract.py
    python3 tests/integration/mock_contract.py
    python3 tests/integration/phone_api_contract.py
    python3 tests/integration/hosted_lane_lease_contract.py
    python3 tests/integration/desktop_api_contract.py
    python3 tests/integration/cli_contract.py
    python3 tests/integration/mcp_contract.py
    python3 tests/integration/failure_injection.py
    python3 tests/integration/disk_preflight_test.py
    python3 tests/integration/resource_preflight_test.py
    python3 tests/integration/skill_package_contract.py
    python3 tests/integration/sdk_contract.py
    python3 tests/integration/sdk_phone_socket_contract.py
    python3 tests/integration/sdk_desktop_socket_contract.py

# Full gate. The order below is the Phase 0 order and is preserved exactly:
#   disk -> resources -> fmt -> clippy -> test -> ignored test -> docs ->
#   privacy -> build -> integration contracts.
check:
    @just preflight
    @just lint
    @just test
    @just cross-target
    @just policy
    @just build-daemon
    @just integration
    @echo "quality gate: all Phase 1 stages passed"
