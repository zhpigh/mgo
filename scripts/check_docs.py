from pathlib import Path

root = Path(__file__).resolve().parents[1]
readme = (root / "README.md").read_text()
assert all(f"L{i}" in readme for i in range(5)), "README must state L0-L4"
assert "experimental/unverified" in readme
assert "targets, not current claims" in readme
assert "MGO_RESOURCE_MODE=ci" in readme
assert "at most one heavy build/test" in readme.lower()

matrix = (root / "docs/device-capabilities.md").read_text()
assert all(f"L{i}" in matrix for i in range(5))
assert "iPhone" in matrix and "HarmonyOS" in matrix

rsi = (root / "docs/rsi.md").read_text()
for required in (
    "Machine performance red line (2026-12-06)",
    "no numeric agent cap",
    "at most **1 heavy build/test**",
    "CARGO_BUILD_JOBS=2",
    "RUST_TEST_THREADS=2",
    ">8 on two consecutive checks",
    "memory free **<10%**",
    "Swap used **>75%**",
    ">=256 MiB over at least 5 minutes",
    "free space **<20 GiB**",
    ">80% of one core while build fan-out remains",
    "MGO_RESOURCE_MODE=ci",
    "**2–5 minutes**",
):
    assert required in rsi, f"RSI performance policy missing: {required}"
assert "scripts/check_resources.py" in rsi

justfile = (root / "justfile").read_text()
for required in (
    'export CARGO_BUILD_JOBS := "2"',
    'export RUST_TEST_THREADS := "2"',
    'export CMAKE_BUILD_PARALLEL_LEVEL := "2"',
    'export MAKEFLAGS := "-j2"',
    "python3 scripts/check_resources.py",
    "cargo test --workspace -- --test-threads=2",
    "python3 tests/integration/resource_preflight_test.py",
):
    assert required in justfile, f"justfile resource enforcement missing: {required}"

workflow = (root / ".github/workflows/check.yml").read_text()
for required in (
    'CARGO_BUILD_JOBS: "2"',
    'RUST_TEST_THREADS: "2"',
    'CMAKE_BUILD_PARALLEL_LEVEL: "2"',
    'MAKEFLAGS: "-j2"',
    "MGO_RESOURCE_MODE: ci",
):
    assert required in workflow, f"CI resource enforcement missing: {required}"
assert "needs: head-check" in workflow, "merge-candidate must serialize after head-check"

results = (root / "evidence/phase0-results.md").read_text()
for required in (
    "2026-12-06 00:49 CST",
    "01:22 CST",
    "01:26:58 CST",
    "active heavy processes `0`",
):
    assert required in results, f"resource evidence missing: {required}"

print("docs: capability levels, platform caveats, performance red line and enforcement present")
