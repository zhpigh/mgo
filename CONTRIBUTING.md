# Contributing to mgo

Thank you for contributing to `mgo`! Please read these rules before opening a pull request so reviews and CI pass smoothly on the first try.

---

## 1. Strict Clean-Room Permissive License Red Line

- `mgo` is licensed under **Apache-2.0** ([`LICENSE`](LICENSE)).
- Every workspace crate, vendored asset, script, and transitive Cargo dependency must be under an approved permissive license (**MIT**, **Apache-2.0**, **BSD**, **ISC**, **Zlib**, **Unicode-3.0**, **Unlicense**, **CC0-1.0**, **0BSD**, **BSL-1.0**).
- **Zero GPL / AGPL / copyleft-only code or dependencies**:
  - Never copy, port, or derive code from GPL, AGPL, LGPL-only, MPL-only, SSPL, or proprietary repositories.
  - Dual-licensed crates with a valid permissive `OR` branch (for example, `MIT OR Apache-2.0 OR LGPL-2.1-or-later`) are allowed only because `mgo` complies via the permissive branch.
  - Every PR is automatically gated by [`scripts/check-licenses.py`](scripts/check-licenses.py) across all 3 OSes in CI. Any crate without a permissive disjunctive branch fails closed.

---

## 2. Unified Lowercase Branding (`mgo`)

- Always use strictly lowercase **`mgo`** for all user-facing product names, CLI docs, UI titles, app display names, badges, and governance documentation (never `Mgo` or `MgoApp` as a product name).
- Existing source directory paths or Rust/Swift/Kotlin type identifiers (such as `MgoNode`, `MgoNativeBridge`, `mobile/ios/MgoApp/`) may follow language conventions, while user-visible labels remain `mgo`.

---

## 3. Honest Real-Hardware Evidence Policy

`mgo` strictly separates **Code & 3-OS CI Verified** from **Real Hardware Verified**:

- **Never fake `is_mock: false`** or claim real-hardware verification from `--mock`, emulators, or synthetic smoke tests.
- Never promote a row in [`docs/phase1-matrix.md`](docs/phase1-matrix.md) from `awaiting_hardware` to `verified` without reproducible named-device physical hardware evidence committed under `evidence/`.
- **Zero personal data in git**: never commit personal device screenshots, raw frame dumps, free-text input captures, private credentials, or PII. Only safe, reversible system actions or isolated scratch windows may be used during hardware verification.
- Never use host desktop mouse/keyboard coordinates to click a mirrored phone window; attached phones must always be driven via device-level transport channels routed through `mgo-daemon`.

---

## 4. Mandatory Local Checks & 3-OS CI Gates

Before opening or updating a pull request, run the full local validation suite:

```sh
# 1. Formatting & static analysis (zero warnings)
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings

# 2. Permissive-only Cargo dependency license gate + parser self-test
python3 scripts/check-licenses.py --self-test
python3 scripts/check-licenses.py

# 3. Full workspace unit & integration tests
cargo test --workspace

# 4. Self-contained end-to-end invariant verification (--mock)
cargo run -p mgo-cli -- verify --mock --json

# 5. Read-only host toolchain & backend probe
cargo run -p mgo-cli -- doctor --json

# 6. Native GPU desktop headless smoke & Python AI Harness scripts
cargo run -p mgo-desktop -- --smoke-mock
python3 -m py_compile scripts/check-licenses.py examples/scripts/*.py
MGO_BIN=./target/debug/mgo python3 examples/scripts/multi-phone-mcp-demo.py --mock
```

You can also run `just check` (from [`justfile`](justfile)) for the core Rust checks.

Every PR must pass all 3 required GitHub Actions CI checks in [`.github/workflows/ci.yml`](.github/workflows/ci.yml):
- `check (ubuntu-latest + Xvfb)` — format, license gate, clippy, workspace tests, real Xvfb X11 backend test, desktop smoke, CLI/MCP/doctor/multi-phone mock scripts
- `check (windows-latest)` — license gate, clippy, workspace tests, `verify --mock --json`, `doctor --json`, Python script smoke, desktop smoke
- `check (macos-latest)` — license gate, clippy, workspace tests, `verify --mock --json`, `doctor --json`, Python script smoke, desktop smoke

---

## 5. Pull Request Guidelines

- Keep PRs focused, well-scoped, and rebase/branch cleanly from `master`.
- Add or update deterministic unit/integration tests for every behavioral change or bug fix.
- Preserve fail-closed semantics on ambiguity, missing permissions, unsupported OS sandboxes, and unrecognized inputs.
- Document exact verification commands, target OS/hardware (or `--mock`), and honest limitations in your PR description.
