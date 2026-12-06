# Windows and Linux native desktop input — item 147 evidence

Date: 2026-12-06

Scope: item 147 — give the Windows and Linux desktop backends a real native
input path, behind the existing shared desktop authority seam.

Branch: `zhpigh/phase1-windows-linux-native`

Base: `zhpigh/phase1-integrated-all` at
`c7bfc4bd1f6d4009489b55e1c3f5541b719f2138`, then merged forward to
`2104ef7dc103856ea29d69000c6e88e9be7ce22a` (the macOS native transport stage,
PR #8).

## What this change is

* `crates/mgo-backend-windows/src/native.rs` is the orchestration and validation
  seam. It maps a target-relative action to a virtual-desktop point, checks the
  declared permission and integrity gates, validates coordinates, text length
  and key names, and only then calls an injected `EventInjector`.
* `crates/mgo-backend-windows/src/native/native_windows.rs` is the real Windows
  implementation, compiled only under `target_os = "windows"`. It drives the
  public `SendInput` UI-input path, reads live virtual-screen geometry with
  `GetSystemMetrics`, and performs a read-only permission probe using the
  process window station, the input desktop name and the token integrity level.
  It never elevates, never calls `SetThreadDesktop` or `SwitchDesktop`, and
  refuses before any event when the input desktop is not the interactive
  `Default` desktop.
* `crates/mgo-backend-linux/src/native.rs` is the equivalent orchestration seam
  for Linux, with `X11`-specific display geometry and a closed keysym table.
* `crates/mgo-backend-linux/src/native/native_linux.rs` is the real Linux
  implementation, compiled only under `target_os = "linux"`. It loads
  `libX11.so.6` and `libXtst.so.6` at runtime with `dlopen` / `dlsym` and drives
  `XTestFakeMotionEvent`, `XTestFakeButtonEvent` and `XTestFakeKeyEvent`. It
  refuses a Wayland session with `PlatformBlocked` before opening an X11
  connection. Observation (portal session, PipeWire, AT-SPI) is not part of
  this path and is not touched.
* Both backends keep zero third-party dependencies. No workspace dependency was
  added to the root `Cargo.toml`.

## Fail-closed behaviour

Every declared permission gate is checked before any event is constructed. A
gate that is not `Granted` returns a specific error and produces no injector
call:

| Condition | Windows | Linux |
|---|---|---|
| No interactive session / no display | `NotConnected` | `NotConnected` |
| Gate not determined | `PermissionRequired` | `PermissionRequired` |
| Gate denied | `PermissionDenied` | `PermissionDenied` |
| Integrity boundary | `IntegrityLevelBlocked` | — |
| Secure / non-default input desktop | `PlatformBlocked` | — |
| Wayland session | — | `PlatformBlocked` |
| XTest extension absent | — | `Unsupported` |
| Unknown key name | `InvalidInput` | `InvalidInput` |
| Out-of-bounds coordinate | `InvalidInput` | `InvalidInput` |
| Oversized text | `InvalidInput` | `InvalidInput` |
| Injector returns an error | `TransportFailure` (never a no-effect claim) | `TransportFailure` (never a no-effect claim) |

A known pre-dispatch rejection is committed as `NotAccepted` /
`FailedNoEffect` with `was_dispatched == False`. An ambiguous injector failure
is returned as `ErrorCode::OutcomeUnknown` so the shared runtime enters
`BackendUncertain`. Cancellation releases only a button or key this backend
holds; when nothing is held it reports a truthful confirmation and never claims
that a completed event was undone.

## Deterministic regressions

All of these are driven by injected fakes (`PermissionProber`,
`DisplayProvider`, `EventInjector`) modelled on the macOS reference. No test
injects into a real session. The live probes are `#[ignore]` and opt-in.

Windows (`crates/mgo-backend-windows/src/tests.rs`):

`native_fallback_fails_closed_off_windows`,
`native_not_connected_fails_closed_before_any_event`,
`native_undetermined_permission_fails_closed_before_any_event`,
`native_denied_permission_fails_closed_before_any_event`,
`native_restricted_integrity_maps_to_the_integrity_boundary`,
`native_out_of_bounds_coordinates_are_refused_not_clamped`,
`native_oversized_text_is_refused_not_truncated`,
`native_unknown_key_is_refused`,
`native_key_table_is_closed_and_normalizes_names`,
`native_valid_actions_reach_the_injector_with_mapped_points`,
`native_origin_offset_is_applied_to_the_mapped_point`,
`native_ambiguous_injector_failure_is_not_a_no_effect_claim`,
`native_known_no_effect_rejection_is_committed`,
`native_cancel_reports_an_unconfirmed_release`,
`native_windows_live_probe` (`#[ignore]`, opt-in).

Linux (`crates/mgo-backend-linux/src/tests.rs`):

`native_fallback_fails_closed_off_linux`,
`native_linux_backend_fails_closed_without_an_x11_session`,
`native_not_connected_fails_closed_before_any_event`,
`native_undetermined_permission_fails_closed_before_any_event`,
`native_denied_permission_fails_closed_before_any_event`,
`native_missing_xtest_maps_to_unsupported`,
`native_wayland_display_is_platform_blocked`,
`native_out_of_bounds_coordinates_are_refused_not_clamped`,
`native_oversized_text_is_refused_not_truncated`,
`native_unknown_key_is_refused`,
`native_key_table_is_closed_and_normalizes_names`,
`native_valid_actions_reach_the_injector_with_mapped_points`,
`native_ambiguous_injector_failure_is_not_a_no_effect_claim`,
`native_known_no_effect_rejection_is_committed`,
`native_cancel_reports_an_unconfirmed_release`,
`native_linux_live_probe` (`#[ignore]`, opt-in).

## Cross-target compile proof

The Windows and Linux modules are compiled only on their own targets, so a host
`cargo check` on macOS proves only the fallback set. The real modules are
proved by cross-target checks.

The exact commands and their results, run on this host against the merged
integration head:

```sh
cargo check -p mgo-backend-windows --target x86_64-pc-windows-msvc
cargo check -p mgo-backend-linux  --target x86_64-unknown-linux-gnu
cargo clippy -p mgo-backend-windows --all-targets --target x86_64-pc-windows-msvc -- -D warnings
cargo clippy -p mgo-backend-windows -p mgo-backend-linux --all-targets -- -D warnings
```

| Command | Result |
|---|---|
| `cargo check -p mgo-backend-windows --target x86_64-pc-windows-msvc` | pass, exit 0 |
| `cargo check -p mgo-backend-linux --target x86_64-unknown-linux-gnu` | pass, exit 0 |
| `cargo clippy -p mgo-backend-windows --all-targets --target x86_64-pc-windows-msvc -- -D warnings` | pass, 0 errors |
| `cargo clippy -p mgo-backend-windows -p mgo-backend-linux --all-targets -- -D warnings` (host) | pass, 0 errors |

**These are compiles and lints, not runs.** No Windows binary was produced and
no Windows or Linux program was executed. `cargo check` for a foreign target
needs only that target's standard library, never a linker or a Windows host, so
these commands are available to any macOS or Linux developer. They prove the
target-gated modules type-check and lint clean for their own platforms. They
prove nothing about behaviour on a running Windows or Linux machine, and they
are not the reason no row here says `VerifiedOnNamedHost`.

**These commands are now part of the gate.** `scripts/check_cross_target.py`
runs the cross-target compile for the target-gated crates on every hosted lane,
and both strict-gate workflows install the foreign targets first so the check
covers them instead of reporting a skip. A target whose toolchain is absent is
reported as a **skip, not a pass**.

## Capability honesty

There is **no Windows host and no Linux host** available to this project.

* Windows and Linux capability rows may say `NativeImplemented`.
* No Windows or Linux row says `VerifiedOnNamedHost`.
* No observation on a running Windows or Linux host exists, and none is
  recorded here.
* The native code is compile-proved and its fail-closed paths are
  deterministically tested; it is not behaviour-verified on real Windows or
  Linux hardware.

The macOS rows and `evidence/phase1-macos-native-transport.md` belong to the
macOS stage and are unchanged by this item.

## Limitations

* Input injection is bounded by the platform's own permission model. On Windows
  it cannot cross an integrity boundary or reach the secure desktop; on Linux
  it cannot reach a Wayland session. Those capabilities remain `Blocked`.
* Windows discovery, screen capture and UI Automation have no native
  implementation in this tree and remain `NotRealDeviceVerified`.
* Linux window discovery, portal/PipeWire capture and AT-SPI have no native
  implementation in this tree and remain `NotRealDeviceVerified`.
* Text on Linux is delivered by temporarily remapping a spare keycode, then
  restoring the mapping; this is the standard X11 mechanism, but it is not
  behaviour-verified on a running host here.
* The macOS evidence file still contains a sentence saying Windows and Linux
  remain "scaffolds" at the host level. That sentence was true when the macOS
  stage landed and is superseded by this item; the macOS crate and its evidence
  file were not edited.
