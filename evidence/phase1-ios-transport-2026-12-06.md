# Phase 1 iPhone transport evidence (2026-12-06)

## Scope

This lane adds the compiled iPhone transport to `crates/mgo-backend-ios`:

- `usbmux.rs` — a usbmux client over the local usbmuxd socket implementing the
  documented 16-byte little-endian frame and XML plist payload, `ListDevices`
  and `Connect`.
- `lockdown.rs` — the documented `QueryType` / `StartSession` lockdown
  handshake and the trust-state decision.
- `wda.rs` — a WebDriverAgent HTTP client over an injected port-forward seam
  (session creation, tap, drag, keys, hardware buttons).
- `native.rs` — `NativeIosAdapter`, a real `IosAdapter` over the stack above.
- `plist.rs` — an original minimal XML property-list codec for the two control
  channels.
- `transport.rs` — the injected `PortForward` / `Duplex` seam and the loopback
  test implementation.

The implementation is written from public Apple / usbmuxd / WebDriverAgent
documentation. No third-party source (`iproxy`, `idb`, `pymobiledevice3`,
`tidevice`) is copied, translated or adapted.

## Exact revisions and toolchain

- Repository: <https://github.com/zhpigh/mgo>
- Base branch: `zhpigh/phase1-integrated-all`
- Base commit: `c7bfc4bd1f6d4009489b55e1c3f5541b719f2138`
- Code commit: `18648fdb2c533c78088163e18b1cb0813886e714`
- Work branch: `zhpigh/phase1-ios-transport`
- Pull request: <https://github.com/zhpigh/mgo/pull/12> (draft)
- Worktree: the assigned Orca worktree (the tracked tree carries no absolute
  home path)
- Toolchain used for the local targeted checks: `rustc 1.98.0 (88d9e12ae
  2026-08-18)`, `cargo 1.98.0 (797e8a9bc 2026-08-05)`, `rustfmt 1.9.0-stable`.
- The authoritative full `just check` runs on the GitHub-hosted
  `phase1-evidence` and `exact-head-and-merge-candidate` lanes. The hosted lane
  records the exact tested commit in its run summary.

## What is compile-proved and deterministically tested

The local targeted commands below were run only while `scripts/check_resources.py`
permitted a heavy build. The hosted lane is the authoritative workspace gate.

| Command | Outcome |
| --- | --- |
| `cargo check -p mgo-backend-ios --lib` | pass |
| `cargo test -p mgo-backend-ios --lib -- --test-threads=2` | 47 passed, 0 failed, 1 ignored |
| `cargo test -p mgo-backend-ios -- --test-threads=2` | 47 lib passed + 4 existing `ios_end_to_end` passed |
| `cargo clippy -p mgo-backend-ios --all-targets -- -D warnings` | pass |
| `rustfmt --edition 2024 --check` (changed files) | pass |
| `bash scripts/check_privacy.sh` | pass (457 files clean) |
| `python3 scripts/check_docs.py` | pass |
| `python3 scripts/check_source_drop.py` | pass |

## Hosted lane results for the code commit

| Workflow | Event | Run | Conclusion |
| --- | --- | --- | --- |
| `phase1-evidence` | push | 47663278487 | success |
| `exact-head-and-merge-candidate` | push | 47663278564 | success (`head-check`; `merge-candidate` is skipped on push) |
| `exact-head-and-merge-candidate` | pull_request | 47663293699 | success (`head-check` + `merge-candidate`) |

- Main test step: **527 passed, 0 failed, 53 targets**; the `test result:
  FAILED` count is **0**.
- Ignored step: **1 passed, 0 failed** — the opt-in live probe returned
  without touching a device because `MGO_IOS_LIVE` was not set.
- Every stage of `phase1-evidence` was `success`: `fmt`, `clippy`, `test`,
  `ignored-tests`, `policy`, `build`, `integration`.
- Integration contract scripts, all `PASS`: `harness.py`, `daemon_smoke.py`,
  `stdio_contract.py`, `mock_contract.py`, `cli_contract.py`, `mcp_contract.py`,
  `failure_injection.py`, `disk_preflight_test.py`,
  `resource_preflight_test.py`, `skill_package_contract.py`,
  `source_drop_contract.py`.
- Policy gates, all `PASS`: `check_docs.py`, `check_skill_package.py`,
  `check_source_drop.py`, `check_privacy.sh`.
- The hosted lane recorded the tested commit as
  `18648fdb2c533c78088163e18b1cb0813886e714`.

Deterministic regressions, by protocol path:

- **usbmux framing** — exact little-endian header bytes, length includes the
  header, version and message type; a wrong version, a too-short frame, and a
  missing socket all fail closed. `usbmux::tests::frame_header_is_little_endian_and_length_includes_header`,
  `usbmux::tests::bad_version_and_length_fail_closed`,
  `usbmux::tests::a_missing_socket_is_a_disconnected_transport`,
  `usbmux::tests::a_silent_daemon_times_out_instead_of_hanging`.
- **usbmux `ListDevices`** — a fake in-process usbmuxd at an injected socket
  path; the client's `MessageType=ListDevices` request is parsed and the
  documented `DeviceList` shape is returned. `usbmux::tests::list_devices_parses_the_documented_device_list`.
- **usbmux `Connect`** — the fake daemon records `DeviceID` and the
  network-byte-order `PortNumber`; the returned stream is the raw device port
  (the test reads the device bytes after the result frame).
  `usbmux::tests::connect_returns_the_raw_device_port_stream`.
- **usbmux result mapping** — result `1` → `Unsupported`, `2`/`5` →
  `TransportDisconnected`, `3` → `CapabilityUnavailable`, `4` →
  `VersionIncompatible`; a non-zero result is never success.
  `usbmux::tests::result_numbers_map_to_honest_errors`,
  `usbmux::tests::a_non_zero_result_number_is_not_a_success`.
- **lockdown handshake** — `QueryType` must identify
  `com.apple.mobile.lockdown`; `StartSession` with a session id is `Trusted`;
  `InvalidHostID` is `PairingRequired`, or `TrustRevoked` when the caller says
  the host paired before; a pending pairing dialog is `PairingRequired`, a
  denied dialog is `TrustRevoked`; an unknown error, a missing session id and a
  wrong service are never success. The returned handshake has no session-token
  field, and the config `Debug` redacts the BUID.
  `lockdown::tests::*` (10 tests).
- **WDA over a real loopback HTTP server** — a real `TcpListener` fake WDA
  records the exact method, path and body. The tap envelope arrives byte-for-byte
  as `serde_json::to_vec(&json!({"x": 10, "y": 20}))` at
  `/session/{id}/wda/tap`. Swipe, keys and hardware-button calls use the
  documented endpoints. `wda::tests::tap_envelope_arrives_exactly_as_sent`,
  `wda::tests::swipe_keys_and_button_use_the_documented_endpoints`.
- **adapter end-to-end over loopback** — `NativeIosAdapter::discover` →
  `connect` (fake lockdown) → `set_permission(DeviceInput, Grant)` →
  `execute_device_input(Tap)` reaches the fake WDA with the exact envelope.
  Human takeover immediately refuses AI input with `HumanActionNotAuthorized`,
  the matching human grant acts, an unsupported key is `Unsupported`, and
  `shutdown` clears the session.
  `native::tests::native_adapter_end_to_end_over_loopback_lockdown_and_wda`.
- **fail-closed adapter paths** — no trust → `PairingRequired`; previously
  paired invalid host → `TrustRevoked`; no WDA listener →
  `CapabilityUnavailable`; usbmux discovery failure → `TransportDisconnected`;
  revoked input permission → `PermissionDenied`; calls before connect →
  `StaleSession`/`CapabilityUnavailable`. `native::tests::*`.

The live probe is `native::tests::live_probe_reports_transport_state_without_unsolicited_input`.
It is `#[ignore]` and returns immediately unless `MGO_IOS_LIVE=1`. It injects
input only when the operator additionally sets `MGO_IOS_LIVE_INPUT=1` and names
a coordinate in `MGO_IOS_LIVE_TAP=x,y`. It therefore never touches the owner's
device during the ordinary or `--ignored` suite.

## Host observations (measured, not inferred)

These are observations of this host and the owner's device on 2026-12-06. They
are recorded here because they bound what the transport can currently reach;
they are **not** transport verification.

- Device: iPhone 12 Pro (`iPhone13,3`), iOS 18.7.8 (build `22H352`), developer
  mode enabled, paired over Wi-Fi, not on USB.
- `ioreg -p IOUSB` lists no iPhone.
- A usbmux `ListDevices` over the real `/var/run/usbmuxd` socket returns
  `Result Number 5` (no device attached at the USB/usbmux layer).
- `xcrun devicectl` works over Wi-Fi: `device info` details/apps/processes/
  displays/lockState/ddiServices all succeed and acquire a per-command tunnel.
  `ddiServices` reports `contentIsCompatible: true`.
- `devicectl` exposes no port-forward/publish subcommand, and
  `deviceProperties.tunnelState` is `unavailable` outside a transient command
  tunnel.
- CoreDevice input injection is unavailable: `devicectl device orientation set`
  fails with "The capability 'Device Orientation' is not supported by this
  device", and orientation is the only remote-control input primitive it
  exposes.
- WDA is installed (`com.zhanping.wda.runner.xctrunner`, v1.0) and
  `devicectl device process launch` succeeds, but the process does not stay in
  the device process list, its HTTP server never binds (127.0.0.1:8100/8101/8102
  refused), the `.coredevice.local` hostnames do not resolve, and there is no
  local WDA source checkout and no provisioning profile.
- `iproxy`, `idb`, `tidevice`, `ios-deploy`, `pymobiledevice3` and `usbmux` are
  absent from this host; `/var/run/usbmuxd` exists as a unix socket.

## Capability status

`NotRealDeviceVerified` means compile-proved and deterministically tested only.
No capability is marked `RealDeviceVerified`.

| Capability | State | Verification | Basis |
| --- | --- | --- | --- |
| Discovery | Implemented | NotRealDeviceVerified | usbmux `ListDevices`; fake-usbmux regression |
| Trusted local pairing | Blocked | NotRealDeviceVerified | no pair-record provisioning; `PairingRequired`/`TrustRevoked` |
| Screen observation | Blocked | NotRealDeviceVerified | WDA screenshot/source not implemented; fails closed |
| UI tree | Blocked | NotRealDeviceVerified | WDA accessibility source not implemented; fails closed |
| Touch input | Implemented | NotRealDeviceVerified | WDA tap/drag over the port-forward seam; loopback e2e |
| Key input | Implemented | NotRealDeviceVerified | WDA `pressButton` for home/volume only; other keys `Unsupported` |
| Text input | Implemented | NotRealDeviceVerified | WDA `/wda/keys`; loopback regression |
| Clipboard read | Blocked | NotRealDeviceVerified | WDA pasteboard not implemented; fails closed |
| Clipboard write | Blocked | NotRealDeviceVerified | WDA pasteboard not implemented; fails closed |
| Human takeover | Implemented | NotRealDeviceVerified | local grant gate; AI input refused on takeover |

## What is not verified

- No real-device `ListDevices` result from this transport is recorded: the
  owner's usbmux layer returns `Result Number 5`.
- No real-device lockdown `StartSession` success is recorded.
- No real-device WDA HTTP request or input delivery is recorded.
- General third-party app control is **not** claimed. The honest claim is a
  device-scoped transport over usbmux + lockdown + WDA.
- iPhone and HarmonyOS remain unverified. No L2+ capability is claimed.

## Exact remaining blocker to real-device input

The transport is ready for a device reachable at the usbmux layer with a
running WDA HTTP port. On this host the chain stops earlier:

1. usbmuxd sees no device (`Result Number 5`), so there is no usbmux `Connect`
   to port 8100;
2. the Wi-Fi CoreDevice tunnel that `devicectl` uses is per-command and exposes
   neither a port forward nor an input primitive;
3. WDA is installed but cannot be kept running / cannot bind its HTTP server on
   the device, and its local port is unreachable.

Unblocking therefore requires a USB attachment at the usbmux layer (or a
usbmux-visible network device) plus a running WDA listener on the device. The
live probe in `native.rs` is the opt-in way to re-check that without touching
the device during the ordinary suite.

## Limitations

- The `IosAdapter::connect` `pairing_id` is an opaque non-empty handle in the
  native adapter. Trust is decided by the lockdown `StartSession`, not by that
  handle; the adapter never reads or writes a pairing record.
- The adapter is single-device, matching the daemon's `IosInputAdapter` binding.
- Observation, UI tree and clipboard are deliberately blocked in this
  transport rather than emulated.
- No `mgo_core::Backend` wrapper or daemon backend-selection wiring is added by
  this lane; the deliverable is the compiled `IosAdapter` over the real stack.
