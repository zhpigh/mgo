from pathlib import Path
root = Path(__file__).resolve().parents[1]
readme = (root / "README.md").read_text()
assert all(f"L{i}" in readme for i in range(5)), "README must state L0-L4"
assert "experimental/unverified" in readme
assert "targets, not current claims" in readme
matrix = (root / "docs/device-capabilities.md").read_text()
assert all(f"L{i}" in matrix for i in range(5))
assert "iPhone" in matrix and "HarmonyOS" in matrix
print("docs: capability levels/platform caveats present")
