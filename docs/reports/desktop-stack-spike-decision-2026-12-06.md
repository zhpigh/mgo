# mgo Phase 1 desktop stack spike — decision record

Date: 2026-12-06  
Item: 82 — `mgo 桌面客户端技术选型：小体积、快启动、高性能`  
Task: `task_75a69021c43a`  
Dispatch: `ctx_0d3fef219a10`  
Workspace: `~/orca/workspaces/mgo/mgo-desktop-stack-spike`  
Branch: `zhpigh/mgo-desktop-stack-spike`  
Base: `master` @ `1b10bbe5661cf3290ed180b661acf9483dd52b1a`

This is **Phase 1** work. The earlier item text called this a Phase 0 spike; the owner closed Phase 0 and explicitly directed Phase 1.

## 1. Scope and decision requested

Produce the first evidence-backed comparison of two minimal iPhone-Mirror-like desktop shells:

1. **Tauri 2 + Rust + system WebView**
2. **Slint/native Rust**

Both use the same simple device-list / mirror-placeholder / connection-status UI and the same Rust-owned mock state. The UI shell is kept separate from the Rust media/transport seam (`mgo-desktop-core`), so a later real transport can be swapped in without rewriting either UI.

**Nothing in this spike mirrors, discovers, authenticates with, or controls a real device.** There is no media pipeline, decoder, encoder, compositor, frame transport, device API, account access, network transport, or external side effect. Any real-device or performance claim beyond the measurements below is out of scope.

## 2. Evidence levels

Evidence classes are kept separate, following the convention of the frozen WP1 first-integration report:

| Evidence class | Established by this spike | Not established |
|---|---|---|
| Source/architecture | Two minimal shells compile over one shared `DesktopSnapshot` / `DesktopTransport` seam; UI and mock transport are separated | Production media/transport architecture or real-device capability |
| Compile/test | Release binaries built; workspace tests executed with resource caps; benchmark parser/schema self-checks executed | Production deployment or cross-platform validation |
| Benchmark | Artifact bytes and, if run, app-declared readiness / idle process-tree samples on this macOS host | OS cold cache, compositor presentation, GPU utilization, Windows/Linux results |
| Real device | Nothing | Any mirroring, discovery, pairing, credentials, or control |

## 3. Candidates and what was built

### Shared core — `crates/mgo-desktop-core`

- `DesktopSnapshot` and `Device` are the wire/model shape for both shells.
- `DesktopTransport` is the seam; `MockTransport` is the only implementation.
- Deterministic three-device mock (two iPhone placeholders, one Pixel placeholder), one selected device, connection status explicitly saying "not connected", and mirror status explicitly saying "no video or device mirroring".
- Unit and integration tests pin the snapshot shape, serde round-trip, selection behavior, and fail-closed unknown-device handling.

### Candidate A — Tauri 2 (`apps/tauri`)

- Rust 2021 binary with Tauri 2.
- HTML/CSS minimal shell rendered by the **system WebView** (WKWebView on macOS).
- UI invokes Rust commands (`get_snapshot`, `select_device`) over Tauri IPC; all state remains Rust-owned.
- Window is created hidden and shown from Rust after setup.
- UI-ready marker is written from JavaScript once the DOM has been rendered from the Rust-owned snapshot and the JavaScript-to-Rust IPC round trip has completed. It deliberately does not wait on `requestAnimationFrame`, because an occluded window can suspend animation frames (see §5).
- The production CSP is strict: `default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src 'self' ipc: http://ipc.localhost`. The UI script therefore lives in `apps/tauri/ui/app.js` and is loaded with `<script src="./app.js">`; an inline script is blocked by `script-src 'self'` and never runs.
- `apps/tauri/icons/icon.png` is required by `tauri-build` even with bundling disabled; it is generated deterministically by `tools/make_app_icon.py`.

### Candidate B — Slint (`apps/slint`)

- Rust 2021 binary with Slint 1.19.1.
- `.slint` native UI with the same device list, mirror placeholder, and status footer.
- Rust callback updates the shared `MockTransport`; the model is rebuilt from the resulting `DesktopSnapshot`.
- UI-ready marker is written from Rust 32 ms after `window.show()`.
- The palette is pinned explicitly (light window background, explicit foreground on every text). Slint's default style follows the host appearance, which on this machine is dark; see §6 for the contrast defect the UI capture exposed and §5 for the fix.

### Non-candidates

The selection draft also lists Flutter desktop and Electron as comparisons. Neither is implemented in this first increment; both remain **not validated**. No claim is made about them.

## 4. Build and test evidence

### Toolchain

- Host: Darwin 24.6.0 / macOS 15.8.1, `stable-aarch64-apple-darwin`
- `cargo 1.98.0 (797e8a9bc 2026-08-05)`
- `rustc 1.98.0 (88d9e12ae 2026-08-18)`
- Python 3.11.9

### Release profile

`Cargo.toml` uses the same profile for both candidates:

```toml
[profile.release]
opt-level = "s"
lto = "thin"
codegen-units = 1
panic = "abort"
strip = true
```

### Command sequence and outcomes

| Stage | Command | Exit | Outcome |
|---|---|---:|---|
| Pre-recovery build | `CARGO_BUILD_JOBS=2 cargo build --release -p mgo-desktop-tauri -p mgo-desktop-slint -j 2` | 101 | Failed: Slint 1.19.1 no longer exports `HorizontalLayout`, `VerticalLayout`, or `Text` from `std-widgets.slint` |
| Slint fix check (coordinator) | `CARGO_BUILD_JOBS=2 cargo check -p mgo-desktop-slint -j 2` | 0 | Imports changed to `HorizontalBox`, `VerticalBox`, `ListView`; compile check passed in 1m26s |
| Recovery attempt 1 | same release command | 101 | Failed: `apps/tauri/icons/icon.png` missing; Slint release binary was still produced |
| Recovery attempt 2 | same release command | 0 | **PASS** in 54.37 s; both release binaries produced |
| Post-CSP-fix release rebuild | `CARGO_BUILD_JOBS=2 cargo build --release -p mgo-desktop-tauri -p mgo-desktop-slint -j 2 --offline` | 0 | **PASS** in 42.96 s after the 10-minute quiet wait; both binaries rebuilt from the current sources (`build-release-after-csp-fix.log`) |
| Slint theme-fix rebuild | `CARGO_BUILD_JOBS=2 cargo build --release -p mgo-desktop-slint -j 2 --offline` | 0 | **PASS** in 2m 33s after the UI capture exposed the dark-theme contrast defect (`build-release-slint-theme-fix.log`) |
| Slint layout-fix rebuild | `CARGO_BUILD_JOBS=2 cargo build --release -p mgo-desktop-slint -j 2 --offline` | 0 | **PASS** in 38.26 s after the theme fix exposed a serif fallback and a mis-aligned device column (`build-release-slint-layout-fix.log`) |

The Slint failure is preserved in `build-release.log`; the icon failure is preserved in `build-release-attempt1-icon-missing.*`; the successful compile is `build-release-attempt2.*`. No failed sample was discarded.

### Release artifact sizes (macOS, this host)

| Artifact | Bytes | MiB | SHA-256 |
|---|---:|---:|---|
| `mgo-desktop-tauri` release binary | 4,923,248 | 4.694 | `bbf661c681ee89ce3932fdfe36d4007b0893de1829a36d0060a3c47cbb7b0ca2` |
| `mgo-desktop-slint` release binary | 8,910,912 | 8.496 | `c0f74c0a988d5302987affb5bb3a5ee068bb95be6c3ad4aa5fb5188c24c2574c` |

These are **binary bytes**, not installers, signed/notarized packages, or measured install sizes. The Tauri hash is from the post-CSP-fix rebuild (the earlier hash `f5f249e2…` belonged to a binary that predated `apps/tauri/ui/app.js`); the byte count is unchanged. The Slint hash is from the rebuild after the UI theme/layout fix, which also removed an explicit `font-family`; that binary is **1,205,136 bytes smaller** than the earlier `8e309029…` build (10,116,048 bytes). The earlier size and hash are preserved in `benchmark/result.json` and are not relabeled. Tauri does not bundle a WebView, which is the source of its size advantage on macOS; that advantage must be re-measured per platform (especially Windows WebView2 and Linux WebKitGTK).

### Tests

- `CARGO_BUILD_JOBS=2 RUST_TEST_THREADS=2 cargo test --workspace -j 2 --offline` — **PASS, exit 0** in 3m 41s of compile time. 5 tests passed, 0 failed, 0 ignored:
  - `mgo-desktop-core` unit tests (2): `both_shells_start_from_the_same_mock_snapshot`, `selecting_unknown_device_fails_without_mutation`.
  - `mgo-desktop-core` integration test `shell_contract` (3): `snapshot_serializes_to_the_same_wire_shape_for_both_shells`, `snapshot_round_trips_without_loss`, `selecting_a_known_device_updates_only_the_selection`.
  - The two shell binaries and the doc-tests target ran with 0 tests; nothing was skipped or filtered.
  - Evidence: `test-workspace.log`, `test-workspace.exit-code`, `test-workspace.metadata.txt`.
- **Final re-run against the committed sources:** `CARGO_BUILD_JOBS=2 RUST_TEST_THREADS=2 cargo test --workspace -j 2 --offline` — **PASS, exit 0**. 5 tests passed, 0 failed, 0 ignored; nothing was skipped or filtered. Compile time 4.16 s. This run re-compiled both shell binaries (including the Slint `.slint` file through `apps/slint/build.rs`), so it verifies the theme/layout-fixed UI source compiles. Preflight: disk exit 0 (170,328 MiB free), resource exit 0 (memory free 54%, free swap 1,468.75 MiB, active heavy 0). Evidence: `test-workspace-final.log`.
- `python3 -I tools/test_benchmark.py` — **18 deterministic parser/schema/sampler self-checks passed** (`selfcheck-benchmark-final5.log`, exit 0, 18 tests in 0.007 s): `ps` CPU-time parsing, process-tree descendants, candidate-scoped launch directories, linear percentiles, idle interval CPU, process-tree sampling retry and fail-closed behaviour, schema validation, empty/missing artifact paths, raw-evidence paths, percentile/sample consistency, and deterministic JSON round-trip. Earlier evidence is retained as `selfcheck-benchmark-final.log` (15 checks), `selfcheck-benchmark-final2.log` (15 checks), `selfcheck-benchmark-final3.log` (16 checks) and `selfcheck-benchmark-final4.log` (16 checks).

## 5. Benchmark status

The benchmark harness (`tools/benchmark.py`) records binary/bundle sizes, process-spawn to app-declared UI-ready time, idle process-tree RSS/CPU, process tree, and exact tool versions. It launches a byte-identical executable copy inside a minimal unsigned `.app` bundle so macOS supplies a bundle context.

### Failed smoke sample (preserved)

A 2-iteration / 5 s-idle smoke run (`benchmark-smoke.command.txt`) **failed with exit 1** before any result was written:

```text
benchmarking tauri: target/release/mgo-desktop-tauri
benchmark incomplete: process exited 0 before UI-ready marker
```

Evidence is preserved in `benchmark-smoke/`: `incomplete.json`, `benchmark-smoke.exit-code`, `benchmark-smoke.log`, and `raw/launches/00-process_cold/{command.json,stdout.log,stderr.log}`. No `result.json` exists and the sample is not relabeled as passed.

Diagnosis:

1. The Tauri binary embedded its frontend, but the production CSP (`default-src 'self'` with no inline-script allowance) blocked the inline `<script>`; the UI never ran.
2. The CSP was corrected to allow the Tauri `ipc:` connection and the script was externalized to `app.js`.
3. Even after that rebuild, the marker did not appear. WKWebView helper processes spawned and stderr was empty; the remaining cause is that the marker awaited `requestAnimationFrame`, which can be suspended for an occluded window.
4. The readiness callback was changed to DOM-render + IPC-complete (no rAF), and `get_snapshot` now emits a one-line diagnostic to stderr proving the WebView loaded the UI and IPC completed. **Verified after the rebuild:** the marker landed at 1.519 s and the diagnostic line was emitted (see "Quiet-wait gate" below).

The Slint control launch did write its ready marker (929,710,458 ns after process start in the manual diagnostic), proving the harness and GUI session can observe the marker path.

### Harness failure (preserved): launch-directory collision

After the readiness fix, the full benchmark run reached Slint and then **failed with exit 1**:

```text
benchmarking tauri: target/release/mgo-desktop-tauri
benchmarking slint: target/release/mgo-desktop-slint
benchmark incomplete: [Errno 17] File exists: '.../benchmark/raw/launches/00-process_cold'
```

Cause: `launch_once` constructed `raw/launches/{index}-{label}` without a candidate component. Both candidates restart at index 0, so Slint's first launch collided with Tauri's directory. Tauri had already completed all 10 startup launches and the 300 s idle sample; its partial result remains in `benchmark-failed-launch-dir-collision/tauri-partial.json`. The whole run remains **incomplete** (no `result.json`), and the failed log/raw evidence is preserved under `benchmark-failed-launch-dir-collision.log` and `benchmark-failed-launch-dir-collision/`.

Fix: launch paths are now candidate-scoped (`raw/launches/{candidate}/{index}-{label}`) via the `launch_directory()` helper. A deterministic regression self-check (`test_launch_directories_are_candidate_scoped`) pins the fix; the self-check suite is now **16 tests, all passing** (`selfcheck-benchmark-final3.log`, exit 0).

### Quiet-wait gate

The post-test resource sample paused on swap growth (+619.9 MiB / ≥5 min), and a later preflight also paused (+697.8 MiB). On coordinator decision `msg_d79ee4e81440`, no heavy work ran for a 10-minute quiet window (09:08:53Z → 09:18:53Z). The fresh preflight that followed was **clean** (exit 0): swap delta **−251.31 MiB** (swap shrank), free swap **1,266.81 MiB**, memory free **44%**, Data free **180,420.32 MiB**, no competing heavy process, Orca renderer responsive.

The capped release rebuild then succeeded (exit 0, 42.96 s), and a direct launch of the rebuilt Tauri binary **wrote its ready marker at 1,519,300,667 ns (1.519 s)**, with stderr showing `diagnostic: get_snapshot invoked at 1508 ms after process start`. The CSP/readiness fix is therefore **verified in a rebuilt binary**, not source-only. Evidence: `preflight-after-quiet.txt`, `build-release-after-csp-fix.log`, `build-release-after-csp-fix.resource-after.txt`, `benchmark-smoke/manual-tauri-fix/run.log`.

### Guard-paused benchmark attempt (preserved)

After the harness fix, the full benchmark was re-attempted behind a fresh 180 s cooldown and a fail-closed preflight. The preflight **paused the stage** and the GUI benchmark was **not started** (exit 1 from the resource check, no `benchmark/` output directory was created):

```text
resource preflight: pause: swap grew 354.8 MiB over at least 5 minutes (guard threshold 256 MiB)
resource_exit=1
guard=PAUSED: GUI benchmark not started
```

Exact numbers at that moment: swap delta **+354.8 MiB** over ≥5 min, free swap **914.62 MiB**, memory free **43%**, Data free **179,973.5 MiB**, active heavy processes **0**, Orca renderer responsive (`null` CPU is not a required metric). The other five stop conditions were all clear; only the swap-growth condition tripped.

Evidence is preserved in `benchmark-paused-swap-growth.log` and `benchmark-paused-swap-growth.resource-watchdog.txt`. The measured 5-minute swap window was 09:26:25Z → 09:36:26Z, which **contains the tail of the just-finished failed benchmark run** (the failed run ended at 09:32:16Z and had launched 10 Tauri GUI processes with a 300 s idle sampler). The pause therefore measured this stage's own tail rather than independent host pressure — the same pattern the coordinator already identified in `msg_d79ee4e81440` ("part of that pressure is mine, not yours"). A third attempt was therefore scheduled behind an **11-minute quiet wait** so the preflight's 5-minute swap baseline would fall entirely inside a window in which this worker ran nothing.

### Guard-paused final attempts (preserved): competing heavy job, then a `ps` timeout

The authoritative benchmark stage (quiet window → disk preflight → resource preflight → benchmark → validate → summary, wrapped by `tools/run_benchmark_stage.sh`) was **paused by its own fail-closed resource preflight** on its first execution:

```text
resource preflight: pause: another heavy build/test is active (47353:cargo)
resource_exit=1
guard=PAUSED: GUI benchmark not started
```

The competing job was emo's `cargo test -p emo-testkit -p emo-channel-googlechat`, i.e. another worker on the same machine-wide heavy slot. The GUI benchmark was **not started**, no `result.json` was written, and `benchmark-final/` was never created. The paused attempt is preserved verbatim as `benchmark-final-paused-competing-cargo.log` and `resource-state-benchmark-final-paused-competing-cargo.json`; the stage's own fail-closed behaviour is the intended behaviour, not a defect.

The worker asked the coordinator to reserve the single heavy slot for the ~15-minute measurement window. The initial ask returned with no coordinator worker running to answer, so the decision was made locally: the slot was observed free (no `cargo`/`rustc` processes), and the stage was re-run behind the same 660 s quiet window with the same resource-state file, so the preflight compares swap across the whole quiet window. Immediately afterwards the coordinator confirmed the reservation: mgo has no local heavy stage queued, running, or starting in the next 20 minutes, and it will not run local `cargo`/`rustc`/heavy gate work while this worker holds the slot (`msg_65901fd0e702`). The coordinator also confirmed PID 47353 had exited, and noted that the ~17 load average comes from desktop GUI applications (Orca, ego, magpie), not a Rust build; load is warning-only under the revised guard. If emo reports a queued heavy stage, this worker yields immediately rather than producing a contaminated measurement.

The second execution was **also paused**, this time by a transient metric-collection failure rather than a threshold:

```text
cooldown_start=2026-12-06T10:27:11Z   cooldown_end=2026-12-06T10:38:11Z
disk preflight: 167022 MiB free; 12288 MiB required
disk_exit=0
resource preflight: cannot run ps -axo comm=,pcpu=: Command '['ps', '-axo', 'comm=,pcpu=']' timed out after 5 seconds
resource_exit=2
guard=PAUSED: GUI benchmark not started
```

At 10:38:42Z no `cargo`/`rustc`/`ninja`/`make` was running, `load1` was **38.26**, and the top CPU consumers were macOS `bird`/`swcd`/`linkd`/`siriknowledged`, `WindowServer`, a Virtualization VM, Orca, ego and WorkBuddy; the same `ps` command completed in **0.03 s** immediately afterwards. The guard was **not weakened**: no threshold was changed, and the only change is in this worker's own stage wrapper, which now retries the *preflight* up to three times, 90 s apart, logging every attempt and its exit code. A paused condition still pauses the stage, and no paused attempt is relabeled as a pass. Evidence: `benchmark-final-ps-timeout.log`; the coordinator was notified with the exact numbers (`msg_6841887df966`).

The third execution never reached its preflight: the stage wrapper logged the cooldown header at 10:39:20Z and the worker process ended before the 660 s window expired, so **no measurement was produced and no contamination check was run**. This was a harness-lifecycle failure, not a host or measurement failure. It is preserved as `benchmark-final3.log` (header only) and was not overwritten.

The fourth execution was started from a **detached session** (`start_new_session=True`, no controlling terminal, no inherited stdio) so that it cannot be killed together with the worker process, and it re-uses the same stage script, the same 660 s quiet window and the same guard thresholds.

### Known risk in the sampling code

`tools/benchmark.py` samples the process tree by calling `ps` with a 5 s timeout and raised on any failure, so a host stall in the middle of a run could abort it. This risk was **hardened** in the fourth run: each sample is now retried up to three times, 2 s apart, and a run that still cannot collect a sample is written as `incomplete.json` with all raw samples preserved — reported as an **incomplete run**, never as a failed measurement and never as a result. Two deterministic self-checks pin the retry and the fail-closed behaviour (`selfcheck-benchmark-final5.log`, 18 checks, exit 0).

### Measured benchmark results (authoritative)

The fourth execution completed. Every stage of the wrapper succeeded, with each preflight attempt logging its own exit code:

| Step | Command | Exit |
|---|---|---:|
| Quiet window | `sleep 660` | — (11:02:47Z → 11:13:47Z) |
| Disk preflight | `MGO_TASK_BUDGET_MIB=6144 python3 -I tools/check_disk.py` | 0 (170,602 MiB free vs 12,288 MiB required) |
| Resource preflight (attempt 1) | `python3 -I tools/check_resources.py` | 0 — `swap_delta_5m_mib` **−4,684.94 MiB** (swap shrank), free swap **1,212.75 MiB**, memory free **53%**, Data free **170,602.17 MiB**, active heavy processes **0** |
| Benchmark | `python3 -I tools/benchmark.py run --tauri … --slint … --iterations 10 --idle-seconds 300` | 0 |
| Schema validation | `python3 -I tools/benchmark.py validate benchmark-final/result.json` | 0 (`result schema: PASS`) |
| Summary | `python3 -I tools/benchmark.py summary benchmark-final/result.json` | 0 |

Run window **11:13:48Z → 11:25:14Z**; evidence in `benchmark-final/` and `benchmark-final4.log`.

| Metric | Tauri 2 + WebView | Slint + native Rust |
|---|---:|---:|
| Release binary bytes | 4,923,248 (4.694 MiB) | 8,910,912 (8.496 MiB) |
| SHA-256 of the binary | `bbf661c681ee89ce3932fdfe36d4007b0893de1829a36d0060a3c47cbb7b0ca2` | `c0f74c0a988d5302987affb5bb3a5ee068bb95be6c3ad4aa5fb5188c24c2574c` |
| Harness-assembled minimal `.app` bytes | 4,923,853 (2 files) | 8,911,517 (2 files) |
| Startup p50 (10 launches) | **306.55 ms** | **347.38 ms** |
| Startup p95 (10 launches) | **1,288.51 ms** | **852.07 ms** |
| Process-cold sample (first launch) | 2,061.54 ms | 1,253.49 ms |
| Warm range (9 launches) | 269.33 – 343.70 ms | 329.65 – 361.45 ms |
| Idle RSS median (300 samples) | 64,120 KiB (62.6 MiB) | 59,280 KiB (57.9 MiB) |
| Idle RSS first → last | 87,392 → 62,928 KiB | 72,096 → 59,168 KiB |
| Idle RSS max | 92,544 KiB | 76,560 KiB |
| Idle CPU (interval, % of one core) | 0.281 % | 0.023 % |
| Idle sample count / duration | 300 / 299.0 s | 300 / 299.04 s |
| Max visible process count | 1 | 1 |

All ten raw startup samples per candidate and all 600 idle samples are in `benchmark-final/raw/samples.jsonl` (622 lines: 22 startup + 600 idle); the per-launch command, marker, stdout and stderr files are under `benchmark-final/raw/launches/<candidate>/<index>-<label>/` (11 directories per candidate: 10 startup + 1 idle).

Recorded tool versions: `cargo 1.98.0 (797e8a9bc 2026-08-05)`, `rustc 1.98.0 (88d9e12ae 2026-08-18)`, `Python 3.11.9`, `node v26.5.0`, `npm 12.0.1`, `Xcode 26.3 (17C529)`, `macOS 15.8.1 (24H32)`, `Darwin 24.6.0 arm64`, git HEAD `1b10bbe5661cf3290ed180b661acf9483dd52b1a`. Build profile: `opt-level="s"`, `lto="thin"`, `codegen-units=1`, `panic="abort"`, `strip=true`, `cargo_jobs=2`.

**How to read these numbers:**

- The two readiness definitions are **not identical** (Tauri = DOM rendered from the Rust snapshot + JS→Rust IPC round trip; Slint = a fixed 32 ms timer after `window.show()`). Neither is a compositor or GPU-present timestamp, so these are *not* user-visible latencies.
- "Process-cold" is the first launch in the candidate sequence, **not** a true OS cold cache. True cold cache and GPU utilization remain **blocked**.
- Tauri's p95 (1,288.51 ms) is driven by its single slow process-cold sample (2,061.54 ms); its warm samples cluster in 269–344 ms. Slint's cold sample was lower and its warm band is tighter.
- **The memory numbers understate Tauri.** macOS renders the WebView in system-owned helper processes that are **not descendants of the Tauri binary**: the process tree for every Tauri idle sample contains exactly **one** process, the binary itself. The 64,120 KiB median is therefore the Tauri process only and excludes all WebKit helper memory, while Slint's 59,280 KiB covers its whole tree. The apparent Slint advantage in idle RSS is not a like-for-like comparison, and the ~12 % idle-CPU difference (0.281 % vs 0.023 %) may likewise understate Tauri's real WebView CPU.

Explicitly blocked/unverified fields:

| Field | Status | Reason |
|---|---|---|
| True OS cold-cache startup | **blocked** | No reboot or cache purge performed |
| GPU utilization | **blocked** | `powermetrics` requires privileges not used in this run |
| Windows | **unverified** | Not built or measured on Windows |
| Linux | **unverified** | Not built or measured on Linux |
| Real device / mirroring / frame latency | **not in scope** | No media or device implementation |

**Tauri memory caveat:** macOS WebKit renders the WebView in system-owned helper processes that are not descendants of the Tauri binary. The `ps` process-tree RSS metric therefore **under-counts Tauri's real WebView memory** and is not directly comparable to Slint's process-tree RSS. This limitation is not hidden by a low measured RSS number.

### UI rendering evidence (build machine)

Process metrics do not prove that either shell actually drew the intended UI, so the real window pixels of both shells were captured separately.

```sh
sh tools/ui_capture.sh reports/raw/desktop-stack-spike-2026-12-06/ui-capture-after-slint-layout-fix
```

The script launches each release binary (`target/release/<candidate> --auto-exit-ms 180000`), reads the CoreGraphics window inventory with `swift tools/window_list.swift <display-name>`, waits until the window is actually realized (`onscreen=true` with non-zero `width`/`height`), and captures that window with `screencapture -x -l <window-id>`. It never activates the app, never moves the pointer, and never synthesizes keys.

| Candidate | Window id | Capture command | Exit | Result |
|---|---:|---|---:|---|
| Tauri | 1310 | `screencapture -x -l 1310 …/ui-capture-after-slint-layout-fix/tauri-window.png` | 0 | `capture_status=OK` |
| Slint | 1314 | `screencapture -x -l 1314 …/ui-capture-after-slint-layout-fix/slint-window.png` | 0 | `capture_status=OK` |

Exact commands, window IDs, and exit codes are preserved in `ui-capture-after-slint-layout-fix/tauri-commands.txt` and `slint-commands.txt`; the window inventories are in `tauri-windows.txt` / `slint-windows.txt`.

**Evidence level:** this is a **UI rendering check of deterministic mock state on the build machine**. It is **not** a real-device, real-account, or real-user-session claim, and it does not show any mirroring.

The capture also produced a real prototype defect, which is the main reason it exists: Slint's default style follows the host appearance (dark on this machine) while the card backgrounds were hardcoded light, so device names inherited a near-white foreground and were unreadable. The fix pins the palette explicitly in `apps/slint/ui/main.slint`. Two follow-on visual regressions were found and fixed by re-capturing: an explicit `font-family: "Helvetica"` fell back to a serif-looking face (removed, so Slint uses the host UI font like the WebView shell), and the device column was vertically centred leaving a gap under "Devices" (`alignment: start` + `vertical-stretch: 1`).

`agent-desktop` (v1.3.1, skill content v2.6) was tried first, as authorized. All three attempts are preserved and none succeeded on this host: attempt 1 failed because the display was asleep, attempt 2 because the display slept during capture, and attempt 3 because the console session was locked (`IOConsoleLocked = true`), which prevents accessibility exposure and global window-inventory stabilization. The CoreGraphics/`screencapture -l` fallback needs neither accessibility nor host input and captured the correct app windows. `CGWindowListCreateImage` is unavailable in the installed macOS 26.2 SDK, so it was not used.

## 6. Risks

| Risk | Impact | Disposition |
|---|---|---|
| Real mirroring path is unmeasured | The decision is shell-level only; WebView video latency or Slint video path may fail product gates | Must be measured in the next gate before any lock-in |
| Tauri process-tree RSS excludes WebKit helpers | Inflated apparent Tauri memory advantage | Report as a measurement limitation; next gate must attribute WebKit process-group memory |
| WebView2 / WebKitGTK differences | Linux/Windows size, startup, and packaging can differ materially | Windows/Linux unverified; require per-platform gates |
| Slint binary is ~1.8x Tauri's | Size goal may favor Tauri | Measured on one host/profile only; installer evidence still missing |
| Slint UI marker is a fixed 32 ms timer | Readiness is not compositor presentation | Keep the definition explicit; do not compare as user-visible latency |
| Tauri UI marker is app JS readiness | Still not a GPU present timestamp | Same caveat |
| Ten launches are a small sample | p95 is not a production SLO | Increase samples and add cold-cache control in the next gate |
| Resource pressure on the host | Swap usage high; load driven by macOS daemons | Samples preserved; stages run singly with the revised guard |
| Generated `.app` is unsigned and minimal | Artifact size is not installer size | Do not treat bundle bytes as distribution size |
| Tauri production CSP blocked the first UI implementation | The inline `<script>` and the IPC `fetch` were both refused by `default-src 'self'`; the UI never became ready | CSP widened to `connect-src ipc: http://ipc.localhost` and the script externalized to `apps/tauri/ui/app.js`; keep `script-src 'self'` (no inline script) |
| `requestAnimationFrame` is not a reliable readiness signal | On this host an occluded window suspended animation frames, so the readiness marker never fired and the first smoke run failed | Marker now uses DOM-render + IPC-complete; the rAF stall is preserved as a failed sample in `benchmark-smoke/` |
| The two readiness definitions differ | Tauri measures DOM+IPC readiness; Slint measures a fixed 32 ms timer after `window.show()` | Definitions are stated explicitly and are not presented as user-visible latency or as GPU-present timestamps |
| Slint's default appearance follows the host theme | On a dark host, hardcoded light card backgrounds combined with a near-white default foreground made device names unreadable | Exposed by the first real-window capture; fixed by pinning every text/background color in `main.slint`; final capture is legible |
| First UI-capture script accepted an unrealized window | Slint's window was enumerated at 0×0 / `onscreen=false`, `screencapture` failed, but the script still logged `capture_status=OK` | Preserved as `ui-capture-attempt1-slint-window-not-ready/`; the script now waits for a realized window and fails closed on a non-zero capture exit |

## 7. Recommendation

**Provisional recommendation: keep Tauri 2 as the default desktop-shell candidate for the next gate, with Slint retained as the native fallback.** This is a provisional product/engineering direction, not a locked selection.

Reasons available at this evidence level:

1. It shares Rust and the existing `mgo-desktop-core` seam with the rest of mgo, so the transport/media core can be reused without FFI.
2. On macOS its release binary is materially smaller than Slint's (4,923,248 B vs 8,910,912 B) because the system WebView is not bundled.
3. The minimalist control UI is a natural fit for HTML/CSS and iterates quickly, and its readiness marker waits for a real IPC round trip, which is a stricter signal than Slint's fixed timer.
4. The selection draft's main unresolved concern is the video path, not the control shell. That concern is **not answered by this spike**; it is the next gate's job.

Two measured results do **not** favour Tauri and are recorded as such: its p95 startup (1,288.51 ms) is worse than Slint's (852.07 ms) because of one slow process-cold sample, and its measured idle RSS and CPU look better only because the WebKit helper processes are invisible to the descendant-only metric — the real memory and CPU comparison is still open.

Slint remains the fallback if the next gate shows that WebView frame transport, decode, or input latency cannot meet the product gates at acceptable memory and multi-device cost.

**This record does not claim real device mirroring and does not lock the final desktop stack.**

## 8. Next gate

Run a controlled, authorized slice before locking the stack:

1. Rebuild and measure Tauri and Slint on Windows and Linux; record installer size and packaging dependencies.
2. Implement one mock video source behind the same Rust transport seam and measure frame-to-screen latency p50/p95/p99, input p95, idle and 30-minute RSS, GPU engine use, and multi-stream (1 / 4 / 15) behavior.
3. For Tauri, attribute WebKit helper-process memory by process group, not only binary descendants.
4. Measure true cold-cache startup under a controlled reboot/cache protocol and increase launch samples.
5. Validate HiDPI, IME, accessibility, WebView2 Evergreen/Fixed policy, and WebKitGTK distro dependencies.
6. Only then choose the stack against hard gates, not against this shell-only result.

## 9. Reproduction

See `docs/desktop-benchmark.md` for the full protocol. Core commands:

```sh
MGO_TASK_BUDGET_MIB=6144 python3 -I tools/check_disk.py
CARGO_BUILD_JOBS=2 RUST_TEST_THREADS=2 CMAKE_BUILD_PARALLEL_LEVEL=2 \
  MGO_RESOURCE_STATE=reports/raw/desktop-stack-spike-2026-12-06/resource-state.json \
  python3 -I tools/check_resources.py

python3 -I tools/make_app_icon.py
CARGO_BUILD_JOBS=2 cargo build --release \
  -p mgo-desktop-tauri -p mgo-desktop-slint -j 2
CARGO_BUILD_JOBS=2 RUST_TEST_THREADS=2 cargo test --workspace -j 2 --offline
python3 -I tools/test_benchmark.py
```

## 10. Raw evidence index

All paths are relative to `reports/raw/desktop-stack-spike-2026-12-06/`:

| Evidence | Paths |
|---|---|
| Source hashes | `spike-source-sha256.txt` |
| Fresh recovery preflight | `preflight-recovery.*`, `host-observations-recovery.txt` |
| Attempt-2 preflight | `preflight-attempt2.*` |
| Failed Slint build (pre-recovery) | `build-release.log`, `build-release.exit-code`, `build-release.metadata.txt` |
| Slint fix check (coordinator) | `check-slint-source-fix.*` |
| Failed icon build | `build-release-attempt1-icon-missing.*` |
| Successful release compile | `build-release-attempt2.*` |
| Test stage | `test-workspace.*` (log, exit code, metadata, resource-after) |
| Final test stage against the committed sources | `test-workspace-final.log`, `resource-state-test-final.json` |
| Deterministic self-checks | `selfcheck-benchmark-final.log`, `selfcheck-benchmark-final2.log` (15 checks, exit 0), `selfcheck-benchmark-final3.log` (16 checks, exit 0), `selfcheck-benchmark-final4.log` (16 checks, exit 0), `selfcheck-benchmark-final5.log` (18 checks, exit 0) |
| Coordinator pause decision | `coordinator-pause-decision.txt` (`msg_d79ee4e81440`) |
| Coordinator commit authorization | `commit-authorization.txt` (`msg_4d6b8afb039a`) |
| Quiet-window anchor and gate | `preflight-quiet-anchor.txt`, `preflight-after-quiet.txt` |
| Earlier Tauri rebuild after the CSP fix | `build-release-tauri-fix.command.txt`, `.log`, `.exit-code`, `preflight-build-tauri-fix.log`, `preflight-build-tauri-fix2.txt` |
| Post-quiet release rebuild (both shells) | `build-release-after-csp-fix.log`, `.resource-after.txt` |
| Verified Tauri ready-marker check | `benchmark-smoke/manual-tauri-fix/run.log`, `stdout.log`, `stderr.log`, `ready.txt` |
| Re-run workspace tests | `test-workspace-after-csp-fix.log` |
| Benchmark command and preflight | `benchmark.command.txt`, `benchmark.log` (attempt 3), `benchmark.resource-watchdog.txt` |
| Guard-paused benchmark attempt (preserved) | `benchmark-paused-swap-growth.log` (resource exit 1, benchmark not started), `benchmark-paused-swap-growth.resource-watchdog.txt` |
| Failed benchmark smoke sample (preserved) | `benchmark-smoke.command.txt`, `benchmark-smoke.log`, `benchmark-smoke.exit-code` (1), `benchmark-smoke/incomplete.json`, `benchmark-smoke/manual/` |
| Failed full benchmark run (preserved) | `benchmark-failed-launch-dir-collision.log` (exit 1), `benchmark-failed-launch-dir-collision.resource-watchdog.txt`, `benchmark-failed-launch-dir-collision/` (`incomplete.json`, `tauri-partial.json`, `raw/`) |
| Self-check after the harness fix | `selfcheck-benchmark-final3.log` (16 checks, exit 0) |
| Benchmark before the Slint theme/layout fix (preserved, not authoritative) | `benchmark/` (result, artifacts, raw launches), `benchmark.log`, `benchmark.resource-watchdog.txt` |
| **Authoritative benchmark against the final sources** | `benchmark-final/` (result, artifacts, raw launches), `benchmark-final4.log` |
| Guard-paused final benchmark attempt 1 (preserved) | `benchmark-final-paused-competing-cargo.log` (resource exit 1, benchmark not started), `resource-state-benchmark-final-paused-competing-cargo.json` |
| Guard-paused final benchmark attempt 2 (preserved) | `benchmark-final-ps-timeout.log` (resource exit 2, `ps` timed out after 5 s, benchmark not started) |
| Attempt 3 (harness lifecycle failure, preserved) | `benchmark-final3.log` (cooldown header only; the worker process ended before the quiet window expired) |
| Self-check after the sampler hardening | `selfcheck-benchmark-final5.log` (18 checks, exit 0) |
| Coordinator heavy-slot reservation | `coordinator-slot-reservation-msg_65901fd0e702.txt` |
| Slint theme-fix rebuild | `build-release-slint-theme-fix.log` |
| Slint layout-fix rebuild | `build-release-slint-layout-fix.log` |
| Successful UI capture before the theme fix | `ui-capture/` |
| Failed scripted capture (preserved) | `ui-capture-attempt1-slint-window-not-ready/` (Slint capture exit 1 despite erroneous `capture_status=OK`; 0×0 window) |
| Failed agent-desktop attempts (all preserved) | `ui-capture-agent-desktop-attempt1-display-asleep/`, `ui-capture-agent-desktop-attempt2-display-slept-during-capture/`, `ui-capture-agent-desktop-attempt3-console-session-locked/` |
| UI capture after the theme fix | `ui-capture-after-slint-theme-fix/` |
| **Final UI rendering evidence** | `ui-capture-after-slint-layout-fix/` (both PNGs, commands, window inventories, app stdout/stderr) |
| Agent-desktop authorization and skill reads | `agent-desktop-authorization.txt` |
| Benchmark stage wrapper | `tools/run_benchmark_stage.sh` |
| Source hash generator | `tools/hash_sources.sh` |
| UI capture tooling | `tools/ui_capture.sh`, `tools/window_list.swift` |
| Final deterministic self-check | `selfcheck-benchmark-final5.log` (18 checks, exit 0) |
| Resource history | `resource-state.json`, `resource-state-benchmark-final.json`, `resource-state-ui-capture-final.json` |

## 11. Resource and safety observations

- Every Cargo stage ran with `CARGO_BUILD_JOBS=2` and `-j 2`; the test stage additionally used `RUST_TEST_THREADS=2`.
- Every heavy stage had a fresh disk/resource preflight and a post-stage sample.
- Fresh recovery preflight: memory free **34%**, free swap **925 MiB**, Data free **62,096 MiB**, no competing heavy build process.
- Attempt-2 preflight: memory free **36%**, free swap **624.56 MiB**, Data free **63,531 MiB**, no competing heavy process.
- Post-release-build: memory free **38%**, free swap **1,277.69 MiB** (macOS grew the swapfile), Data free **62,627 MiB**.
- Post-workspace-test sample: memory free **41%**, free swap **1,028.69 MiB**, Data free **59,912 MiB**; this sample **paused** because the debug build grew swap by **619.9 MiB** over ≥5 min (guard threshold 256 MiB). The growth is attributable to this stage's own `target/` debug artifacts (Data free fell ~2.6 GiB across the stage), not to a competing workload.
- Benchmark-stage preflight (after a 180 s cooldown): **exit 0**, swap delta **+17.0 MiB** over ≥5 min, free swap **1,284.69 MiB**, memory free **42%**, Data free **59,974 MiB**, no competing heavy process. Load average was a warning only.
- Post-quiet-window preflight (10 min of quiet after coordinator decision `msg_d79ee4e81440`): **exit 0**, swap delta **−251.31 MiB** over ≥5 min (swap shrank), free swap **1,266.81 MiB**, memory free **44%**, Data free **180,420.32 MiB**, active heavy processes **0**. The Data volume freed ~112 GiB between samples because macOS purged its caches during the quiet window.
- Post-rebuild-and-marker-check sample: **exit 0**, swap delta **−228.69 MiB**, free swap **1,244.19 MiB**, memory free **40%**, Data free **180,413.55 MiB**.
- Benchmark attempt 2 preflight (after a 180 s cooldown, at 09:36:26Z): **exit 1 / paused**, swap delta **+354.8 MiB** over ≥5 min, free swap **914.62 MiB**, memory free **43%**, Data free **179,973.5 MiB**, active heavy processes **0**. The measured window (09:26:25Z → 09:36:26Z) contained the tail of this worker's own failed benchmark run, which had ended at 09:32:16Z. Evidence: `benchmark-paused-swap-growth.log`.
- 1-minute load average was high (**22.52** before the first build, **58.87** after attempt 1). Process inspection attributed it to macOS background daemons (`lsregister`, `siriknowledged`) and user applications, not another build. The revised coordinator guard does not treat load average as a stop condition; it is reported as a warning. See `docs/resource-preflight-provenance.md`.
- Slint theme-fix preflight (`preflight-slint-theme-fix.log`): **exit 0**, swap free **729.75 MiB** (91.09% swap used), memory free **42%**, Data free **178,721.11 MiB**, active heavy processes **0**, `swap_delta_5m_mib` `null` (no prior sample inside the 5-minute window, so the swap-growth condition could not fire), Orca renderer `null`. The disk preflight in the same stage reported **178,746 MiB free** against a 12,288 MiB requirement.
- After the theme-fix build and the UI capture (`resource-state-ui-capture-final.json`): **exit 0**, memory free **43%**, swap free **912 MiB**, Data free **178,989.66 MiB**, active heavy processes **0**.
- Slint layout-fix rebuild: **exit 0** in 38.26 s (incremental, one crate recompiled). The preserved evidence contains **no separate preflight file for this build** — it was run immediately after the theme-fix build and the intervening capture, and the last recorded preflight (`preflight-slint-theme-fix.log`, ~4 minutes earlier) was clean. This is reported as-is rather than back-filled with a later sample.
- The final benchmark stage ran behind its own **660 s quiet window** (`tools/run_benchmark_stage.sh`), with the disk and resource preflights executed inside the wrapper and recorded in the stage logs (see §5 and §12). Three executions were paused or lost before a measurement, and all are preserved: attempt 1 paused for a competing heavy cargo job (emo), attempt 2 paused for a transient `ps` timeout inside the resource checker, attempt 3 lost when the worker process ended mid-cooldown. The **fourth** execution produced the authoritative result.
- Authoritative benchmark preflight (11:13:47Z, after the 660 s quiet window): **exit 0 on the first attempt**, disk **170,602 MiB** free against 12,288 MiB required, swap delta **−4,684.94 MiB** over ≥5 min (swap shrank; the host had reclaimed the swapfile), free swap **1,212.75 MiB**, memory free **53%**, Data free **170,602.17 MiB**, active heavy processes **0**, load1 **5.15**. The benchmark ran 11:13:48Z → 11:25:14Z and finished with exit 0.
- During the authoritative benchmark no `ps` stall occurred: the sampler logged no retry, all 600 idle samples were collected, and no threshold was relaxed.
- No real device, credential, account, message, native API, or external-side-effect test was run.
- No source, Git/worktree, `target`, `.agent`, bytecode, or evidence was deleted. `target/` and all raw evidence are retained.
- The first supplemental watchdog wrote malformed memory columns; it is preserved as `test-workspace.watchdog.tsv` and not relied on. The corrected sampler is `test-workspace.watchdog-v2.tsv`; the authoritative resource records are the preflight/post-stage JSON samples.

## 12. Remaining gaps

1. **The benchmark is now measured** (§5): artifact bytes, startup p50/p95 over 10 launches per candidate, 300 idle samples per candidate, idle RSS/CPU, and process-tree counts, with raw samples and exact tool versions. What it is **not**: a true OS cold-cache startup, a compositor/GPU-present timestamp, or a cross-platform result.
2. Windows and Linux are **unverified**.
3. GPU utilization and true OS cold-cache startup are **blocked**.
4. Tauri's WebKit helper-process memory and CPU are **not attributed** by the descendant-only process-tree metric; the Tauri idle numbers cover only the binary itself.
5. No real media, device, transport, or mirroring capability exists in this spike.
6. No installer/signing/notarization evidence exists; measured artifacts are bare binaries plus a harness-assembled minimal `.app`.
7. Flutter and Electron were not implemented.
8. Ten launches per candidate are a first-run sample, not a production SLO; the p95 values are dominated by a single process-cold sample.
9. The UI rendering evidence is a **build-machine rendering check of deterministic mock state** — not a real-device, real-account, or real-user-session claim.
10. The benchmark stage needed four executions to produce a measurement (two fail-closed pauses, one worker-process lifecycle failure). The preserved logs document this; only the fourth produced a result.
11. Commit/push/PR/release actions are subject to coordinator authorization; this report does not itself authorize them.

## 13. Where the evidence lives

The committed evidence under `experiments/desktop-stack/reports/` is the text form of the measurement, and the full raw sample dumps and the built binaries are preserved locally and identified by SHA-256 below, not in the repository, because they are build artifacts and bulk sample data.

| Preserved local artifact | Bytes | SHA-256 |
|---|---:|---|
| `~/orca/workspaces/mgo/mgo-desktop-stack-spike/target/release/mgo-desktop-tauri` | 4,923,248 | `bbf661c681ee89ce3932fdfe36d4007b0893de1829a36d0060a3c47cbb7b0ca2` |
| `~/orca/workspaces/mgo/mgo-desktop-stack-spike/target/release/mgo-desktop-slint` | 8,910,912 | `c0f74c0a988d5302987affb5bb3a5ee068bb95be6c3ad4aa5fb5188c24c2574c` |
| `~/orca/workspaces/mgo/mgo-desktop-stack-spike/reports/raw/desktop-stack-spike-2026-12-06/benchmark/artifacts/mgo-desktop-tauri.app/Contents/MacOS/mgo-desktop-tauri` | 4,923,248 | `bbf661c681ee89ce3932fdfe36d4007b0893de1829a36d0060a3c47cbb7b0ca2` |
| `~/orca/workspaces/mgo/mgo-desktop-stack-spike/reports/raw/desktop-stack-spike-2026-12-06/benchmark-final/artifacts/mgo-desktop-tauri.app/Contents/MacOS/mgo-desktop-tauri` | 4,923,248 | `bbf661c681ee89ce3932fdfe36d4007b0893de1829a36d0060a3c47cbb7b0ca2` |
| `~/orca/workspaces/mgo/mgo-desktop-stack-spike/reports/raw/desktop-stack-spike-2026-12-06/benchmark-failed-launch-dir-collision/artifacts/mgo-desktop-tauri.app/Contents/MacOS/mgo-desktop-tauri` | 4,923,248 | `bbf661c681ee89ce3932fdfe36d4007b0893de1829a36d0060a3c47cbb7b0ca2` |
| `~/orca/workspaces/mgo/mgo-desktop-stack-spike/reports/raw/desktop-stack-spike-2026-12-06/benchmark-smoke/artifacts/mgo-desktop-tauri.app/Contents/MacOS/mgo-desktop-tauri` | 4,923,248 | `f5f249e251416b7fb96980ead84081fb08f89f9f647719b96a1cf5bc92471d31` |
| `~/orca/workspaces/mgo/mgo-desktop-stack-spike/reports/raw/desktop-stack-spike-2026-12-06/benchmark-final/artifacts/mgo-desktop-slint.app/Contents/MacOS/mgo-desktop-slint` | 8,910,912 | `c0f74c0a988d5302987affb5bb3a5ee068bb95be6c3ad4aa5fb5188c24c2574c` |
| `~/orca/workspaces/mgo/mgo-desktop-stack-spike/reports/raw/desktop-stack-spike-2026-12-06/benchmark/artifacts/mgo-desktop-slint.app/Contents/MacOS/mgo-desktop-slint` | 10,116,048 | `8e30902992951dc1d10a97c2377040d3102c8a13299b1284eb294aa483f4672d` |
| `~/orca/workspaces/mgo/mgo-desktop-stack-spike/reports/raw/desktop-stack-spike-2026-12-06/benchmark-failed-launch-dir-collision/artifacts/mgo-desktop-slint.app/Contents/MacOS/mgo-desktop-slint` | 10,116,048 | `8e30902992951dc1d10a97c2377040d3102c8a13299b1284eb294aa483f4672d` |
| `~/orca/workspaces/mgo/mgo-desktop-stack-spike/reports/raw/desktop-stack-spike-2026-12-06/benchmark-final/raw/samples.jsonl` | 577,868 | `cccbfe0323bb5fda99e4f59115e18e47688f446014cf0d54ff03223218846c3d` |
| `~/orca/workspaces/mgo/mgo-desktop-stack-spike/reports/raw/desktop-stack-spike-2026-12-06/benchmark/raw/samples.jsonl` | 570,137 | `16036b14b4551bea40ed9265daa86ea84160b2c8426cb94997e29ac6883f3e54` |
| `~/orca/workspaces/mgo/mgo-desktop-stack-spike/reports/raw/desktop-stack-spike-2026-12-06/benchmark-failed-launch-dir-collision/raw/samples.jsonl` | 285,364 | `3c983887150a9059a546d7f02bee2d8f0cbbc964f96f6192bfdb44923eae8d74` |
| `~/orca/workspaces/mgo/mgo-desktop-stack-spike/reports/raw/desktop-stack-spike-2026-12-06/benchmark-smoke/raw/samples.jsonl` | 0 | `e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855` |
