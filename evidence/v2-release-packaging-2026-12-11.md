# Evidence: 3-OS Release Packaging, Install-to-Auto-Discover Scripts & 42-Link Hardware Runbook

- **Date**: 2026-12-11
- **Branch**: `feat/v2-release-packaging-and-runbook`
- **Base Commit SHA**: `a5e4838ac7672d5765724c91badd63c1a9468139` (`origin/master`)
- **Host Environment**:
  - OS: `macOS 15.8.1` (`arm64`)
  - Toolchains: `rustc 1.98.0 (88d9e12ae 2026-08-18)`, `cargo 1.98.0 (797e8a9bc 2026-08-05)`, `just` (`/opt/homebrew/bin/just`), `bash`, `python3` (PyYAML)
- **Scope Isolation**: Brand-new packaging/script/doc files only (`scripts/install.sh`, `scripts/install.ps1`, `.github/workflows/release.yml`, `docs/hardware-verification-runbook.md`, and this evidence report). Zero overlap with any Rust crate, `.github/workflows/ci.yml`, or `docs/phase1-matrix.md`.

## Validation Commands & Observed Outcomes

| # | Command | Outcome | Notes |
|---|---|---|---|
| 1 | `bash -n scripts/install.sh` | **PASS** (`exit 0`) | Syntax clean |
| 2 | `./scripts/install.sh --help` | **PASS** (`exit 0`) | Clean help text and exit `0` |
| 3 | `./scripts/install.sh --dry-run --from-local target/release --install-skill ...` & `--version v2.0.0-alpha.1 --no-doctor` | **PASS** (`exit 0`) | Verified target triple (`aarch64-apple-darwin`), optional tool detection, MCP JSON snippet, and no-mutation dry run |
| 4 | End-to-end `scripts/install.sh` smoke (`--from-local target/debug`, `--tarball` + `--checksum`, and bad-checksum fail-closed test in `/tmp`) | **PASS** (`exit 0`) | Installed `mgo` + `mgo-desktop` + `SKILL.md`, executed `mgo doctor --json` cleanly, verified SHA-256 pass and fail-closed rejection on mismatch |
| 5 | `python3` PyYAML parse + trigger & 3-OS matrix assertions on `.github/workflows/release.yml` | **PASS** (`exit 0`) | Verified `workflow_dispatch` + `push.tags: ['v*']`, no `pull_request` trigger, and all 3 targets (`macos-14`/`aarch64-apple-darwin`, `ubuntu-latest`/`x86_64-unknown-linux-gnu`, `windows-latest`/`x86_64-pc-windows-msvc`) |
| 6 | `python3` 42-link coverage check on `docs/hardware-verification-runbook.md` | **PASS** (`exit 0`) | Verified exact bijection of all 42 unique links (`#1`–`#42`: `A1–A3`, `C1–C3`, `B1–B9`, `D1–D27`) |
| 7 | `cargo fmt --all -- --check` | **PASS** (`exit 0`) | Formatting clean |
| 8 | `just check` (`fmt`, `clippy -D warnings`, `cargo test --workspace`, `verify --mock --json`, `mgo-desktop --smoke-mock`) | **PASS** (`exit 0`) | All 8 mock verification checks passed (`is_mock: true`, `ws_active_p95_ms: 1`, `audit_coverage_complete: true`); `mgo-desktop --smoke-mock` passed (`frames_decoded: 11`, `preemption_verified: true`, `isolation_verified: true`) |
| 9 | Post-review hardening re-validation (`scripts/install.sh`, `scripts/install.ps1`, `.github/workflows/release.yml`, `docs/hardware-verification-runbook.md`) | **PASS** (`exit 0`) | Verified fail-closed missing-checksum rejection, `--allow-unverified` opt-in, mismatch rejection even with `--allow-unverified`, `Test-ArchiveSha256` outside `try/catch`, `GH_REPO` + `--repo "$GH_REPO"` on all 3 `gh release` commands, and zero invalid `mgo verify --device remote:*` commands across all 42 links |

## Honest Limitations

- `scripts/install.ps1` was statically audited for PowerShell 5.1 / 7+ `Set-StrictMode -Version Latest` compatibility, but was not executed on a live Windows host because `pwsh` is not installed on this macOS machine.
- `.github/workflows/release.yml` is intentionally scoped to `workflow_dispatch` and `v*` tag pushes (never PRs), so live 3-OS release builds execute when triggered by an owner dispatch or version tag.
- No new real-device matrix rows were claimed in this packaging/documentation PR; `docs/phase1-matrix.md` remains untouched at `2/42` verified (`A1`, `B2`).
