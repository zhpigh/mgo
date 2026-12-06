# Evidence: mobile native bridge and external SDK (item 149)

Date: 2026-12-06
Branch: `zhpigh/phase1-mobile-native-and-sdk`
Pull request: <https://github.com/zhpigh/mgo/pull/13> (draft, not merged)
Base: `zhpigh/phase1-integrated-all` at `c7bfc4bd1f6d4009489b55e1c3f5541b719f2138`

## Tested commit

```
tested_sha = 889cef9bf51cb89429f0e2936312a28a7b18d85d
```

This is the commit the hosted lane tested. The commit after it only adds this
evidence file.

## Toolchain

```
rustc 1.100.1 (20ddd0171 2026-11-25)
cargo 1.100.1 (3acc79c0c 2026-11-05)
runner: ubuntu-latest (GitHub-hosted)
MGO_RESOURCE_MODE=ci, CARGO_BUILD_JOBS=2, RUST_TEST_THREADS=2
```

## Hosted runs

| Workflow | Run ID | Event | Conclusion |
|---|---|---|---|
| `exact-head-and-merge-candidate` | 47663591400 | push | success |
| `phase1-evidence` | 47663591436 | push | success |
| `exact-head-and-merge-candidate` | 47663606086 | pull_request | success (head-check and merge-candidate) |

### Stage outcomes (`phase1-evidence`, run 47663591436)

| Stage | Outcome |
|---|---|
| fmt | success |
| clippy | success |
| test | success |
| ignored-tests | success |
| policy | success |
| build | success |
| integration | success |
| verdict | success |

## Test totals

Summed from the lane log over every `test result: ok. N passed` line:

```
summed passed = 501
grep -c "test result: FAILED" = 0
```

The integration-head floor is 482 passed; this head reports 501. The delta is
the 39 `mgo-phone-runtime` tests (including the real-bridge and authenticator
tests) and the 5 `mgo-sdk` tests.

## Integration contract scripts

Every script the lane ran, with its concrete result line:

```
integration-result: PASS harness.py
integration-result: PASS daemon_smoke.py
integration-result: PASS stdio_contract.py
integration-result: PASS mock_contract.py
integration-result: PASS cli_contract.py
integration-result: PASS mcp_contract.py
integration-result: PASS failure_injection.py
integration-result: PASS disk_preflight_test.py
integration-result: PASS resource_preflight_test.py
integration-result: PASS skill_package_contract.py
integration-result: PASS sdk_contract.py
integration-result: PASS source_drop_contract.py
```

`grep -c "integration-result: FAIL"` over the concrete result lines is 0.

## Commands run locally (before push)

The local resource guard permitted a targeted check (`ok: true`, no active
heavy process at that moment). A later guard check reported another worker's
cargo/rustc, so the full workspace test was left to the hosted lane.

```
cargo fmt --all -- --check
cargo check -p mgo-phone-runtime -p mgo-sdk --all-targets
cargo clippy -p mgo-phone-runtime -p mgo-sdk --all-targets -- -D warnings
cargo test -p mgo-phone-runtime -p mgo-sdk -- --test-threads=2
python3 tests/integration/sdk_contract.py
python3 scripts/check_docs.py
python3 scripts/check_source_drop.py
python3 scripts/check_skill_package.py
bash scripts/check_privacy.sh
```

Outcomes: fmt clean; check clean; clippy clean with `-D warnings`; 39 + 5
tests passed; `sdk contract: PASS`; all four light policy gates passed.

## What is real

* The Android bridge is a genuine local-IPC client: it connects to an `AF_UNIX`
  socket, reads the kernel peer uid (`SO_PEERCRED` / `getpeereid`), writes a
  closed typed request, reads the service's reply, and maps the explicit effect
  classification onto `NativeExecution`. The tests run it against a real
  in-process socket service.
* `BrokeredLocalIpcAuthenticator` derives `ActorClass` from broker evidence.
  `PeerCredentialBroker` reads the uid from the kernel. A real `UnixStream`
  pair test proves the evidence path.
* The end-to-end tests drive the real bridge through the real
  `EmbeddedRuntime`, assert the exact operation id and action payload at the
  device seam, and prove a human takeover sends a native cancel, invalidates
  the lease, and fences further dispatch.
* The SDK is a separate package with its own manifest, versioning policy, and
  public surface. `sdk_contract.py` builds and runs a consumer in a temporary
  crate outside the repository.

## Limitations (not verified)

* **No device was contacted.** No phone, emulator, or simulator was connected.
  No capability row is device-verified.
* The Android `AccessibilityService` half is a documented contract, not code
  compiled in this repository. The Rust half is the production client; the
  Android half is the host app's responsibility.
* The Android `BiometricPrompt` / `PackageManager` broker is documented, not
  compiled here. The authenticator derivation and the Unix peer-credential
  broker are compiled and tested.
* The SDK is not published to a registry. A consumer pins a path or git
  dependency at the audited commit.
* The hosted lane is the compile/test channel; local cargo was used only when
  the resource guard permitted it.
