# USB package launch v1 — local source candidate, not a device claim

Base `fbc04c77088912141470e498a9bab72b9f06b0b1` (`HEAD` and locally available `origin/master`), uncommitted. This supersedes the earlier freeze-boundary stop: under e3219, check contract paths and compatibility and request independent review, **do not refresh historical hashes**. No manifests, freeze records, dependencies, workflows, or mock-phone API versions changed. No real ADB, hardware, biometric prompt, account, app, service, image or message was used in validation. No commit, push or merge.

## What this candidate does

`mgo-cli launch-app USB_SERIAL TRANSPORT_ID PACKAGE` on macOS starts the sibling daemon in `usb-launch-v1` mode. It must be invoked deliberately for exactly one package on exactly one authorized USB device; missing arguments are not filled in from discovery. The client/daemon must come from the same candidate. There is no generic intent, direct CLI-to-ADB dispatch, retry, pair, LAN or mock fallback. There is no global listener. The legacy `--backend android` startup probe is unchanged.

- The launch-only socket protocol discriminator is `mgo.usb-launch.v1`. The internal domain action is `launch_app`, with a validated, bounded ASCII package and a **separate** human action grant. Legacy grant sets do not acquire it. WP1 wire protocol remains 1.0 and the hosted phone API remains 1: old inputs keep their meanings; old consumers cannot decode the new variant, and Rust consumers with exhaustive matches need an explicit arm. The older mock phone, legacy, iOS, Harmony and desktop routes do not gain launch. Only the new one-shot client/daemon contract is supported for this action.
- The macOS daemon verifies the kernel's Unix peer UID/PID and POSIX session against the non-root invoking parent, not a wire identity. A fixed OS file lock allows only one participating launch daemon at a time. It is not a claim that third-party ADB clients are excluded. In production the executable must be provisioned at `/Library/Android/sdk/platform-tools/adb`, root-owned with non-writable ancestry (group/other), no symlinks. No PATH or ADB environment override is accepted by this lane. Admin provisioning, if needed, is outside the task. It never changes ownership or permissions on an installation.
- Only the authorized `device` row with the selected serial, positive USB marker and matching numeric transport id is accepted. Package lookup is restricted to MAIN/LAUNCHER and Android user 0. Only a single strictly validated same-package component can pass. Non-owner users are not switched. The dispatch boundary rechecks target, launcher and current user before one `am start -W` with a fixed argument list. Absence of positive USB metadata (including on some otherwise valid adb versions) is a refusal. The Android platform/host adb installation and existing local adb server are trusted components. This is not device attestation.
- Socket identity permits a claim, **not** human input. New requests go through `HostClaimAuthority`, `SessionRuntime::open_claimed_session`, a one-shot native biometrics broker scoped to the selected target/package, `SessionRuntime::human_takeover`, and finally `submit_human` with the grant, current claim/fence, idempotency reservation and audit. AI dispatch is denied. The macOS OS prompt names the requested action; no biometrics available, refusal, timeout, stale grant or changed binding is not permission. A fresh CLI call requires fresh authorization. Test presence injection exists only in the unit-test binary with its own created fake executable; it is not a production feature or environment switch. No GUI automation is used.
- Positive structured `am -W` output at most means `delivered_unverified`, not foreground or physical-device success. Inconclusive post-dispatch output/errors have an unknown result; no retry or no-effect assertion. Temporary stdin/argv expose the requested selection to the local user/OS; debug and audit redact the package; no frames, stdout payload, or package list are saved. Audit, fence journal and idempotency state are in-process for the one-shot invocation, not crash-durable or exportable. No cross-process exactly-once claim; starting over is a new explicit, human-approved attempt.

## Reproducible scope

The 17 changed/new source files under `crates/` have aggregate fingerprint `1d707140123a616273cea7f4b83557ac731b700c1de3ede3c27045bd78c60cfa`: SHA-256 of lexically sorted `SHA256  repo-relative-path\n` rows (two spaces, UTF-8), generated from the union of `git diff --name-only` and `git ls-files --others --exclude-standard`, limited to `crates/`. This fingerprints working-tree bytes, not a new commit. Excludes both evidence reports. Verify with:

```sh
{ git diff --name-only; git ls-files --others --exclude-standard; } | LC_ALL=C sort -u | grep '^crates/' | xargs shasum -a 256 | shasum -a 256
```

The established path check `git diff --name-only HEAD -- crates/mgo-core/src/phase1 crates/mgo-protocol/src/phase1 crates/mgo-protocol/test-vectors crates/mgo-core/tests crates/mgo-protocol/tests crates/mgo-core/src/peer_ports.rs` returns **only** `crates/mgo-core/src/phase1/action.rs` and `crates/mgo-core/src/phase1/human.rs`. The peer seam, legacy action payload and retained vectors are unchanged. `git diff --exit-code -- docs/reviews crates/mgo-conformance/reports .github/workflows Cargo.lock` exited 0. This is a reported additive contract change, not a matching-historical-hashes claim.

## Executed vs. pending

Host macOS 15.8.1 arm64; Rust 1.98.0 (88d9e12ae), Cargo 1.98.0 (797e8a9bc), just 1.59.0, Python 3.11.9. Offline, no installs.

| Check | Observed outcome |
| --- | --- |
| `cargo fmt --all -- --check`; `git diff --check` | Pass on formatted candidate |
| `cargo metadata --offline --locked --no-deps --format-version 1` | Pass; 21 workspace packages, daemon build target includes the local native broker build script. Not compilation. |
| `/usr/bin/xcrun --sdk macosx clang -fobjc-arc -fblocks -Wall -Werror -fsyntax-only crates/mgo-daemon/src/launch_presence.m` | Pass, compile syntax only; did not invoke system authentication |
| Parent/child `socketpair` probe using Python stdlib on macOS | Kernel peer UID equals current UID; peer PID equals parent PID; POSIX sessions equal. Not a launch. |
| `python3 crates/mgo-protocol/test-vectors/phase1/check_vectors.py` | 18 existing vectors passed |
| `python3 crates/mgo-conformance/tools/check_vectors.py` | 976 cases, 15 vector files, 0 violations, mock-only |
| `python3 scripts/check_docs.py`, `check_source_drop.py`, `check_skill_package.py`, `check_integration_scripts.py`; `bash scripts/check_privacy.sh` | Pass; privacy scanned 518 files before this report |
| `MGO_TASK_BUDGET_MIB=2048 CARGO_NET_OFFLINE=true MGO_ADB_PATH=/nonexistent/mgo-unit-only just preflight` guarding the minimal Rust test | **Exit 1**: disk passed, machine-wide heavy cap occupied by 4 other `just`/`cargo` processes. Earlier resource sample also saw swap growth. No build started; did not override the guard. |

**Not yet verified:** Rust compilation/linking and the new `launch_mac::tests::fake_adb_launch_through_daemon` test. Its parent passes a real Unix socket to a subprocess running the test binary with a synthetic ADB asserting argv boundaries; cases cover exactly one accepted start, unknown output after one start, no broker, declined biometrics, emergency fence after takeover, unauthorized/wrong selection, foreign/multiple launchers and wrong/invalid packages. No result from this authored test is claimed here. After the host's heavy slot clears, first run (one command at a time):

```sh
CARGO_BUILD_JOBS=2 RUST_TEST_THREADS=2 MGO_ADB_PATH=/nonexistent/mgo-unit-only cargo test --offline --locked -p mgo-daemon --bin mgo-daemon launch_mac::tests::fake_adb_launch_through_daemon -- --exact --test-threads=1
CARGO_BUILD_JOBS=2 RUST_TEST_THREADS=2 cargo test --offline --locked -p mgo-core --lib launch_app
CARGO_NET_OFFLINE=true MGO_TASK_BUDGET_MIB=2048 MGO_ADB_PATH=/nonexistent/mgo-unit-only just check
```

At **14:28:57 UTC, 2026-12-07**, the coordinator confirmed the heavy slot remained occupied. The candidate source fingerprint above is unchanged. Validation is parked: no polling, second Cargo process, or resource-guard override. Wait for the coordinator's slot-clear signal, then run a fresh `MGO_TASK_BUDGET_MIB=2048 just preflight`; only on success run the minimal fake-ADB command above before the remaining stages.

The full gate was not run for these candidate bytes. Independent contract/security review remains required before considering any real-device test; nothing here establishes L2+, working biometrics or actual foreground delivery.
