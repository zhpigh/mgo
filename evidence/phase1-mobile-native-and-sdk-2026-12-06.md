# Evidence: mobile native bridge and external SDK (item 149)

Date: 2026-12-06
Branch: `zhpigh/phase1-mobile-native-and-sdk`
Pull request: <https://github.com/zhpigh/mgo/pull/13> (draft, not merged)
Base: `zhpigh/phase1-integrated-all` (branch point
`c7bfc4bd1f6d4009489b55e1c3f5541b719f2138`; merged forward to
`34e0168610dce5f1f88433acb2fe736097ef6c68` before the final gate, resolving only
`Cargo.lock` by regenerating it with cargo)

## Tested commit

```
tested_sha = e25daffc4a14be54a45bfcececb8e47f4ca5c502
```

This is the merge commit (`dcc50d5` + base `34e0168`) the hosted lane tested.
The commit after it only updates this evidence file and the report's base line.
The earlier `889cef9` measurement (501 passed) is superseded; the delta comes
from the base the branch was merged forward to.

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
| `exact-head-and-merge-candidate` | 47664842176 | push | success |
| `phase1-evidence` | 47664842158 | push | success |
| `exact-head-and-merge-candidate` | 47664847941 | pull_request | success (head-check and merge-candidate) |

### Stage outcomes (`phase1-evidence`, run 47664842158)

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
summed passed = 626
grep -c "test result: FAILED" = 0
```

The integration-head floor is 482 passed; this head reports 626. The delta
includes the 39 `mgo-phone-runtime` tests (including the real-bridge and
authenticator tests), the 5 `mgo-sdk` tests, and the base the branch was merged
forward to (`34e0168` added the HarmonyOS hdc, iOS transport and desktop
native tests).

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

## Commands run locally (merged head `e25daff`)

The resource guard permitted the run (`ok: true`, no active heavy process).

```
MGO_TASK_BUDGET_MIB=2048 just check
```

Outcome: **exit 101**. `preflight`, `fmt` and `clippy` (workspace,
`-D warnings`) passed. `cargo test --workspace --no-fail-fast` reported
622 passed and 2 failed; both failures are in base-owned crates this branch
does not touch and are environment-dependent:

* `an_unbounded_child_stream_is_cut_off_at_the_output_bound`
  (`mgo-backend-harmonyos`) expected `BackendFailed` but the loaded host
  (load15 ~9) hit the 2 s deadline first and returned `Timeout`. Re-run alone,
  it passed in 1.69 s.
* `native_macos_geometry_is_live_and_valid` (`mgo-backend-macos`) panicked with
  "this Mac has an active main display: NotConnected" — the headless session
  had no active display. The test is `#[cfg(target_os = "macos")]` and does not
  run on the Linux hosted lane.

The remaining stages were run separately and passed:

```
just policy        # check_docs, check_skill_package, check_source_drop, check_privacy: PASS
just build-daemon  # mgo-daemon, mgo-cli, mgo-mcp built
just integration   # 10/10 scripts PASS, including sdk_contract.py
```

The hosted lane is the authoritative compile/test channel because the two
local failures are host-display and host-load artifacts, not code paths this
branch changed. The branch does not modify any backend crate or any frozen
Phase 1 contract path.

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
