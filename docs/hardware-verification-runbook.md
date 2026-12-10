# mgo v2 — 42-Link Hardware Verification Runbook

Operator handbook for verifying all **42 links** (Directions A/B/C/D across `macOS`, `Windows`, `Linux`, `Android`, `iOS`, and `HarmonyOS`) the moment target hardware is on the bench.

> **Current Authoritative Baseline** (see [docs/phase1-matrix.md](phase1-matrix.md)):
> - **Verified**: `2/42` (`A1` macOS→macOS, `B2` macOS→iOS; P0: `1/4`)
> - **Awaiting Hardware / Unverified**: `40/42`
> - **Hard Rule**: Never claim L2+ or mark any row `verified` without recorded named-device evidence with `is_mock: false`. `--mock` runs verify protocol invariants only.

---

## Global Safety & Hygiene Rules (Apply to Every Kit)

1. **Read-Only Probe First**: Always run `mgo doctor --json` and read-only `mgo devices --json` / `mgo observe` before executing any mutating action.
2. **Safe Reversible Actions Only**: Never open messaging, banking, payment, email, or account-settings apps on real devices. Use isolated scratch windows (desktop) or strictly reversible system actions (`home`, `volume_up` → `volume_down` restore, or an isolated test screen).
3. **Zero Desktop-Coordinate Cheating**: Never use host desktop pointer/keyboard APIs to drive an attached phone mirror window; always target the phone's own `device_id` (`android:<serial>`, `ios:<udid>`, `harmony:<target>`).
4. **Privacy & Redaction**: Never persist raw screenshot frames or free-text user content to disk or git. Redact personal identifiers/tokens in logs.
5. **Daemon Lease & Fencing**: Every action flows through `mgo-daemon` lease/fencing. Any unexpected state or missing prerequisite must **fail closed** (verify the exact fail-closed error code where a platform boundary prohibits control).

---

## Ephemeral `mgo verify` vs. Live Paired `mgo-daemon`

- **Local (`A*`, `C*`) & directly attached USB (`B1`–`B5`, `B7`, `B9`) targets**: `mgo verify` spawns its own **ephemeral in-process loopback daemon** (`127.0.0.1:0`), discovers directly connected targets on that host, and runs the self-contained invariant suite.
- **Paired remote targets (`remote:<PEER_ID>:<TARGET_DEV>`, i.e., `D1`–`D27` and remote-bridged `B6`/`B8`)**: An ephemeral `mgo verify` daemon has an empty `PeerRegistry` and cannot see paired peers. Always run live-daemon `mgo --daemon-url http://127.0.0.1:17320` commands against the **running paired `mgo-daemon`**:
  ```sh
  # 1. Start non-mock daemon on controller (and target host):
  mgo daemon --bind 127.0.0.1:17320 --node-name "<CONTROLLER_NODE>"

  # 2. Pair (pairing != authorization: paired_unauth is observe-only), then authorize:
  mgo --daemon-url http://127.0.0.1:17320 pair init --peer-name "<TARGET_NODE>" --base-url "http://<TARGET_HOST>:17320" --json
  mgo --daemon-url http://127.0.0.1:17320 pair confirm --pairing-id "<PAIRING_UUID>" --code "<6_DIGIT_CODE>" --json
  mgo --daemon-url http://127.0.0.1:17320 pair authorize --peer-id "<PEER_ID>" --json

  # 3. Discover, open session, observe, execute safe reversible action, verify 0ms takeover & audit:
  mgo --daemon-url http://127.0.0.1:17320 devices --json
  mgo --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<PEER_ID>:<TARGET_DEV>" --json
  mgo --daemon-url http://127.0.0.1:17320 observe --session "<SESSION_UUID>" --json
  mgo --daemon-url http://127.0.0.1:17320 action --session "<SESSION_UUID>" home --json
  mgo --daemon-url http://127.0.0.1:17320 takeover --session "<SESSION_UUID>" --json
  # Confirm subsequent AI action fails closed with 409 HUMAN_CONTROL_ACTIVE, then release & inspect audit:
  mgo --daemon-url http://127.0.0.1:17320 release --session "<SESSION_UUID>" --json
  mgo --daemon-url http://127.0.0.1:17320 audit --session "<SESSION_UUID>" --json

  # 4. Revoke peer and confirm subsequent remote action fails closed with PEER_REVOKED:
  mgo --daemon-url http://127.0.0.1:17320 pair revoke --peer-id "<PEER_ID>" --json
  ```

---

## Hardware Kit Index (All 42 Links — 0 Omissions, 0 Duplicates)

| Kit | Hardware Required | Links Covered | Count | Already Verified |
|---|---|---|---|---|
| **Kit 1** | Mac + iPhone | `A1`, `B2` (P0), `C2`, `D13` | 4 | `A1`, `B2` (2/4) |
| **Kit 2** | Mac + Android | `B1` (P0), `C1`, `D10` | 3 | `0/3` |
| **Kit 3** | Windows Host + Phones | `A2`, `B4` (P0), `B6`, `B7`, `D11`, `D14`, `D17` | 7 | `0/7` |
| **Kit 4** | Linux Host + Phones | `A3`, `B5` (P0), `B8`, `B9`, `D12`, `D15`, `D18` | 7 | `0/7` |
| **Kit 5** | HarmonyOS Device + Mac | `B3`, `C3`, `D16` | 3 | `0/3` |
| **Kit 6A** | Dual-Host Desktop ↔ Desktop Pairs | `D1`–`D9` | 9 | `0/9` |
| **Kit 6B** | Dual-Phone / Cross-Phone Mesh Pairs | `D19`–`D27` | 9 | `0/9` |
| **Total** | | **All 42 links (`#1`–`#42`)** | **42** | **2/42** |

---

## Kit 1: Mac + iPhone (4 Links: `A1`, `B2`, `C2`, `D13`)

### Prerequisites
- **macOS host**: TCC Accessibility (`AXIsProcessTrusted() == true`) and Screen Recording granted to the terminal/runner; Xcode Command Line Tools (`xcrun --find xcdevice`).
- **iPhone (for `B2`)**: Wired USB cable, device unlocked & trusted (`pairingState: paired`), iOS **Developer Mode** enabled, and locally signed `ios-runner` XCUITest server running over `/var/run/usbmuxd` (loopback `127.0.0.1:8187`).
- **iOS sandbox boundary (`C2`)**: iOS App Sandbox prohibits background cross-app touch injection; verification records the honest fail-closed boundary.
- **Phone → Mac (`D13`)**: iOS controller daemon/harness paired via `mgo pair init/confirm/authorize` to macOS `mgo-daemon` (live daemon required; do not use ephemeral `mgo verify`).

### Links & Immediate Commands

| # | Link | Pair | Priority | Status | 1-Line Discovery & Verification Command |
|---|---|---|---|---|---|
| 1 | `A1` | macOS → macOS | P1 | **verified** | `mgo doctor --json && mgo verify --device macos-local --json` |
| 8 | `B2` | macOS → iOS | **P0** | **verified** | `mgo doctor --json && mgo verify --device "ios:<UDID>" --json` |
| 5 | `C2` | iOS → iOS | P2 | awaiting_hardware | `mgo doctor --json && mgo verify --device mobile-self:ios --json` *(verify fail-closed sandbox rejection)* |
| 28 | `D13` | iOS → macOS | P1 | awaiting_hardware | `mgo --daemon-url http://127.0.0.1:17320 devices --json && mgo --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<MAC_PEER_ID>:desktop:macos-local" --json` *(then run `observe` / `action` / `takeover` / `audit`)* |

---

## Kit 2: Mac + Android (3 Links: `B1` [P0], `C1`, `D10`)

### Prerequisites
- **macOS host tools**:
  - `adb` in `PATH` (or set `ADB_BIN=/path/to/adb`)
  - Apache-2.0 `scrcpy-server` v5.0.1 jar at `/opt/homebrew/share/scrcpy/scrcpy-server` (or set `MGO_SCRCPY_SERVER=/path/to/scrcpy-server`)
  - `ffmpeg` in `PATH` (for H.264 RGBA snapshot decoding)
- **Android phone**: Developer Options → **USB Debugging** enabled; USB RSA fingerprint trusted (`adb devices` shows `<SERIAL> device`, not `unauthorized`).
- **Safety gate**: Start with read-only `mgo doctor --json` and `mgo devices --json`. Only run `mgo verify --serial <SERIAL> --json` on a dedicated test screen with zero messaging/account/payment apps open.
- **Android self (`C1`)**: On-device `app_process` (uid 2000) or AccessibilityService bridge running the `MobileSelfBackend` contract.
- **Android → Mac (`D10`)**: Android controller paired to running macOS `mgo-daemon` via `mgo pair init/confirm/authorize`.

### Links & Immediate Commands

| # | Link | Pair | Priority | Status | 1-Line Discovery & Verification Command |
|---|---|---|---|---|---|
| 7 | `B1` | macOS → Android | **P0** | awaiting_hardware | `mgo doctor --json && mgo verify --serial "<ANDROID_SERIAL>" --json` |
| 4 | `C1` | Android → Android | P1 | awaiting_hardware | `mgo doctor --json && mgo verify --device mobile-self:android --json` |
| 25 | `D10` | Android → macOS | P1 | awaiting_hardware | `mgo --daemon-url http://127.0.0.1:17320 devices --json && mgo --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<MAC_PEER_ID>:desktop:macos-local" --json` *(then run `observe` / `action` / `takeover` / `audit`)* |

---

## Kit 3: Windows Host + Phones (7 Links: `A2`, `B4` [P0], `B6`, `B7`, `D11`, `D14`, `D17`)

### Prerequisites
- **Windows host (Win10/11 x64)**: Interactive logged-in desktop session (not Session 0 / locked screen) so Win32 `SendInput` and `GetSystemMetrics` succeed; `mgo.exe` and `mgo-desktop.exe` installed via `.\scripts\install.ps1`.
- **For `B4` (P0 Windows → Android)**: Android Platform Tools (`adb.exe` in `PATH` or `ADB_BIN`), `scrcpy-server` (`MGO_SCRCPY_SERVER`), `ffmpeg.exe`, USB driver installed, USB Debugging authorized.
- **For `B6` (Windows → iOS)**: Local USB iOS control fails closed on non-macOS (`IosBackend`); cross-device path routes via `RemotePeerBackend` on a running paired Windows `mgo-daemon` to a paired macOS host holding the iPhone (`remote:<MAC_PEER_ID>:ios:<UDID>`).
- **For `B7` (Windows → HarmonyOS)**: HarmonyOS `hdc.exe` in `PATH` or `HDC_BIN`; device USB Debugging authorized (`hdc list targets` non-empty).
- **For `D11`/`D14`/`D17` (Phone → Windows)**: Windows `mgo-daemon` paired via `mgo pair init/confirm/authorize` with the phone controller node.

### Links & Immediate Commands (PowerShell / Paired Live Daemon)

| # | Link | Pair | Priority | Status | 1-Line Discovery & Verification Command |
|---|---|---|---|---|---|
| 2 | `A2` | Windows → Windows | P1 | awaiting_hardware | `mgo.exe doctor --json; mgo.exe verify --device desktop:windows-local --json` |
| 10 | `B4` | Windows → Android | **P0** | awaiting_hardware | `mgo.exe doctor --json; mgo.exe verify --serial "<ANDROID_SERIAL>" --json` |
| 12 | `B6` | Windows → iOS | P2 | awaiting_hardware | `mgo.exe --daemon-url http://127.0.0.1:17320 devices --json; mgo.exe --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<MAC_PEER_ID>:ios:<UDID>" --json` *(plus local non-macOS fail-closed check)* |
| 13 | `B7` | Windows → HarmonyOS | P1 | awaiting_hardware | `mgo.exe doctor --json; mgo.exe verify --device "harmony:<HDC_TARGET>" --json` |
| 26 | `D11` | Android → Windows | P1 | awaiting_hardware | `mgo --daemon-url http://127.0.0.1:17320 devices --json && mgo --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<WIN_PEER_ID>:desktop:windows-local" --json` *(then `observe` / `action` / `takeover` / `audit`)* |
| 29 | `D14` | iOS → Windows | P1 | awaiting_hardware | `mgo --daemon-url http://127.0.0.1:17320 devices --json && mgo --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<WIN_PEER_ID>:desktop:windows-local" --json` *(then `observe` / `action` / `takeover` / `audit`)* |
| 32 | `D17` | HarmonyOS → Windows | P1 | awaiting_hardware | `mgo --daemon-url http://127.0.0.1:17320 devices --json && mgo --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<WIN_PEER_ID>:desktop:windows-local" --json` *(then `observe` / `action` / `takeover` / `audit`)* |

---

## Kit 4: Linux Host + Phones (7 Links: `A3`, `B5` [P0], `B8`, `B9`, `D12`, `D15`, `D18`)

### Prerequisites
- **Linux host (x86_64)**:
  - **For `A3` (X11 local desktop)**: Active X11 session (`DISPLAY` set, `WAYLAND_DISPLAY` unset) with `xdotool` installed. Also run a negative test under Wayland (`WAYLAND_DISPLAY=wayland-0`) to record fail-closed behavior (`Unavailable`).
  - **For `B5` (P0 Linux → Android)**: `adb` + `udev` rules for USB vendor ID, `scrcpy-server` (`/usr/share/scrcpy/scrcpy-server` or `MGO_SCRCPY_SERVER`), `ffmpeg`, Android USB Debugging authorized.
  - **For `B8` (Linux → iOS)**: Local USB iOS control fails closed on non-macOS; cross-device path routes via `RemotePeerBackend` on a running paired Linux `mgo-daemon` through a paired macOS peer.
  - **For `B9` (Linux → HarmonyOS)**: `hdc` in `PATH` or `HDC_BIN` + USB udev permissions; `hdc list targets` returns target ID.
  - **For `D12`/`D15`/`D18` (Phone → Linux)**: Linux `mgo-daemon` paired via `mgo pair init/confirm/authorize` with the phone controller node.

### Links & Immediate Commands

| # | Link | Pair | Priority | Status | 1-Line Discovery & Verification Command |
|---|---|---|---|---|---|
| 3 | `A3` | Linux → Linux | P1 | awaiting_hardware | `mgo doctor --json && mgo verify --device desktop:linux-local --json` |
| 11 | `B5` | Linux → Android | **P0** | awaiting_hardware | `mgo doctor --json && mgo verify --serial "<ANDROID_SERIAL>" --json` |
| 14 | `B8` | Linux → iOS | P2 | awaiting_hardware | `mgo --daemon-url http://127.0.0.1:17320 devices --json && mgo --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<MAC_PEER_ID>:ios:<UDID>" --json` *(plus local non-macOS fail-closed check)* |
| 15 | `B9` | Linux → HarmonyOS | P1 | awaiting_hardware | `mgo doctor --json && mgo verify --device "harmony:<HDC_TARGET>" --json` |
| 27 | `D12` | Android → Linux | P1 | awaiting_hardware | `mgo --daemon-url http://127.0.0.1:17320 devices --json && mgo --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<LINUX_PEER_ID>:desktop:linux-local" --json` *(then `observe` / `action` / `takeover` / `audit`)* |
| 30 | `D15` | iOS → Linux | P1 | awaiting_hardware | `mgo --daemon-url http://127.0.0.1:17320 devices --json && mgo --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<LINUX_PEER_ID>:desktop:linux-local" --json` *(then `observe` / `action` / `takeover` / `audit`)* |
| 33 | `D18` | HarmonyOS → Linux | P1 | awaiting_hardware | `mgo --daemon-url http://127.0.0.1:17320 devices --json && mgo --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<LINUX_PEER_ID>:desktop:linux-local" --json` *(then `observe` / `action` / `takeover` / `audit`)* |

---

## Kit 5: HarmonyOS Device + Mac (3 Links: `B3`, `C3`, `D16`)

### Prerequisites
- **macOS host**: HarmonyOS SDK `hdc` binary in `PATH` (or `HDC_BIN=/path/to/hdc`).
- **HarmonyOS phone**: Settings → Developer Options → **USB Debugging** enabled; USB host RSA trust confirmed so `hdc list targets` lists `<HDC_TARGET>` (not `[Empty]`); `uitest` and `snapshot_display` available on device shell.
- **HarmonyOS self (`C3`)**: On-device `uitest` / Accessibility extension contract (`MobileSelfBackend`); fails closed until bridge is active.
- **HarmonyOS → Mac (`D16`)**: HarmonyOS controller paired with running macOS `mgo-daemon` via `RemotePeerBackend`.

### Links & Immediate Commands

| # | Link | Pair | Priority | Status | 1-Line Discovery & Verification Command |
|---|---|---|---|---|---|
| 9 | `B3` | macOS → HarmonyOS | P1 | awaiting_hardware | `mgo doctor --json && mgo verify --device "harmony:<HDC_TARGET>" --json` |
| 6 | `C3` | HarmonyOS → HarmonyOS | P2 | awaiting_hardware | `mgo doctor --json && mgo verify --device mobile-self:harmonyos --json` *(verify fail-closed until bridge active)* |
| 31 | `D16` | HarmonyOS → macOS | P1 | awaiting_hardware | `mgo --daemon-url http://127.0.0.1:17320 devices --json && mgo --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<MAC_PEER_ID>:desktop:macos-local" --json` *(then `observe` / `action` / `takeover` / `audit`)* |

---

## Kit 6: Dual-Host Cross-OS Desktop↔Desktop & Phone↔Phone Mesh (18 Links: `D1`–`D9`, `D19`–`D27`)

### Prerequisites (Applies to Both 6A and 6B)
1. **Two real hosts/nodes** running non-mock `mgo daemon` over an authenticated LAN/tunnel (never expose unauthenticated loopback to public interfaces; peer endpoints enforce HMAC-SHA256 + ChaCha20-Poly1305 AEAD).
2. **Pairing & Trust Separation (`pairing != authorization`)** — execute on the controller's live daemon (`--daemon-url http://127.0.0.1:17320`) before opening a remote session (do **not** use `mgo verify`, which starts an unpaired ephemeral daemon):
   ```sh
   # 1. Pair (produces paired_unauth — observe-only; confirm mutating action returns PEER_NOT_AUTHORIZED)
   mgo --daemon-url http://127.0.0.1:17320 pair init --peer-name "<TARGET_NODE>" --base-url "http://<TARGET_HOST>:17320" --json
   mgo --daemon-url http://127.0.0.1:17320 pair confirm --pairing-id "<PAIRING_UUID>" --code "<6_DIGIT_CODE>" --json
   # 2. Authorize explicit remote control
   mgo --daemon-url http://127.0.0.1:17320 pair authorize --peer-id "<TARGET_PEER_ID>" --json
   # 3. After observe / action / takeover / release / audit, revoke and confirm PEER_REVOKED:
   mgo --daemon-url http://127.0.0.1:17320 pair revoke --peer-id "<TARGET_PEER_ID>" --json
   ```
3. **Target host prerequisites**: Target node satisfies its own local/attached kit prerequisites (`A1`/`A2`/`A3` for desktops; `B*`/`C*` for phones).

### Kit 6A: Dual-Host Desktop ↔ Desktop (9 Links: `D1`–`D9`)

After opening the session with the 1-line command below, run `mgo --daemon-url http://127.0.0.1:17320 observe --session <SID> --json`, `action --session <SID> ... --json`, `takeover --session <SID> --json`, `release --session <SID> --json`, and `audit --session <SID> --json`.

| # | Link | Controller → Target | Priority | Status | 1-Line Live-Daemon Discovery & Session Open Command (on Controller) |
|---|---|---|---|---|---|
| 16 | `D1` | macOS → Windows | P1 | awaiting_hardware | `mgo --daemon-url http://127.0.0.1:17320 devices --json && mgo --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<WIN_PEER_ID>:desktop:windows-local" --json` |
| 17 | `D2` | macOS → Linux | P1 | awaiting_hardware | `mgo --daemon-url http://127.0.0.1:17320 devices --json && mgo --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<LINUX_PEER_ID>:desktop:linux-local" --json` |
| 18 | `D3` | macOS → macOS (remote) | P1 | awaiting_hardware | `mgo --daemon-url http://127.0.0.1:17320 devices --json && mgo --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<MAC2_PEER_ID>:desktop:macos-local" --json` |
| 19 | `D4` | Windows → macOS | P1 | awaiting_hardware | `mgo.exe --daemon-url http://127.0.0.1:17320 devices --json; mgo.exe --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<MAC_PEER_ID>:desktop:macos-local" --json` |
| 20 | `D5` | Windows → Linux | P1 | awaiting_hardware | `mgo.exe --daemon-url http://127.0.0.1:17320 devices --json; mgo.exe --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<LINUX_PEER_ID>:desktop:linux-local" --json` |
| 21 | `D6` | Windows → Windows (remote) | P1 | awaiting_hardware | `mgo.exe --daemon-url http://127.0.0.1:17320 devices --json; mgo.exe --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<WIN2_PEER_ID>:desktop:windows-local" --json` |
| 22 | `D7` | Linux → macOS | P1 | awaiting_hardware | `mgo --daemon-url http://127.0.0.1:17320 devices --json && mgo --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<MAC_PEER_ID>:desktop:macos-local" --json` |
| 23 | `D8` | Linux → Windows | P1 | awaiting_hardware | `mgo --daemon-url http://127.0.0.1:17320 devices --json && mgo --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<WIN_PEER_ID>:desktop:windows-local" --json` |
| 24 | `D9` | Linux → Linux (remote) | P1 | awaiting_hardware | `mgo --daemon-url http://127.0.0.1:17320 devices --json && mgo --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<LINUX2_PEER_ID>:desktop:linux-local" --json` |

### Kit 6B: Phone ↔ Phone Cross-Device Mesh (9 Links: `D19`–`D27`)

> Note: Remote iOS targets (`D20`, `D23`, `D26`) without an active macOS+XCUITest host fail closed at the iOS sandbox boundary; record either the verified fail-closed rejection or the macOS-bridged real-iPhone verification explicitly. After opening the session below, follow with `observe`, safe reversible `action`, `takeover`, `release`, and `audit` against `--daemon-url http://127.0.0.1:17320`.

| # | Link | Controller → Target | Priority | Status | 1-Line Live-Daemon Discovery & Session Open Command (on Controller) |
|---|---|---|---|---|---|
| 34 | `D19` | Android → Android (remote) | P2 | awaiting_hardware | `mgo --daemon-url http://127.0.0.1:17320 devices --json && mgo --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<PEER_ID>:android:<SERIAL_2>" --json` |
| 35 | `D20` | Android → iOS | P2 | awaiting_hardware | `mgo --daemon-url http://127.0.0.1:17320 devices --json && mgo --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<PEER_ID>:ios:<UDID>" --json` |
| 36 | `D21` | Android → HarmonyOS | P2 | awaiting_hardware | `mgo --daemon-url http://127.0.0.1:17320 devices --json && mgo --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<PEER_ID>:harmony:<HDC_TARGET>" --json` |
| 37 | `D22` | iOS → Android | P2 | awaiting_hardware | `mgo --daemon-url http://127.0.0.1:17320 devices --json && mgo --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<PEER_ID>:android:<SERIAL>" --json` |
| 38 | `D23` | iOS → iOS (remote) | P2 | awaiting_hardware | `mgo --daemon-url http://127.0.0.1:17320 devices --json && mgo --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<PEER_ID>:ios:<UDID_2>" --json` |
| 39 | `D24` | iOS → HarmonyOS | P2 | awaiting_hardware | `mgo --daemon-url http://127.0.0.1:17320 devices --json && mgo --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<PEER_ID>:harmony:<HDC_TARGET>" --json` |
| 40 | `D25` | HarmonyOS → Android | P2 | awaiting_hardware | `mgo --daemon-url http://127.0.0.1:17320 devices --json && mgo --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<PEER_ID>:android:<SERIAL>" --json` |
| 41 | `D26` | HarmonyOS → iOS | P2 | awaiting_hardware | `mgo --daemon-url http://127.0.0.1:17320 devices --json && mgo --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<PEER_ID>:ios:<UDID>" --json` |
| 42 | `D27` | HarmonyOS → HarmonyOS (remote) | P2 | awaiting_hardware | `mgo --daemon-url http://127.0.0.1:17320 devices --json && mgo --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<PEER_ID>:harmony:<HDC_TARGET_2>" --json` |

---

## Required Evidence Fields to Flip a Row (`awaiting_hardware` → `verified`)

To promote any row in [docs/phase1-matrix.md](phase1-matrix.md) from `unverified` / `awaiting_hardware` to `verified`, create a committed report at `evidence/<link-id>-<platform>-YYYY-MM-DD.md` (see existing [evidence/a1-macos-local-2026-12-10.md](../evidence/a1-macos-local-2026-12-10.md) and [evidence/b2-mac-iphone-2026-12-10.md](../evidence/b2-mac-iphone-2026-12-10.md) as templates) containing **all** of the following fields:

### 1. Provenance & Named-Hardware Identity
- `date`: ISO date (`YYYY-MM-DD`)
- `link_id` & `direction`: exact link ID (e.g. `B1`, `B4`, `D1`) and direction (`A`/`B`/`C`/`D`)
- `commit_sha`: exact `git rev-parse HEAD` verified
- `host_os` & `host_arch`: exact OS version/build and CPU arch (e.g. `Windows 11 24H2 x86_64`, `Ubuntu 24.04 LTS x86_64`)
- `toolchains`: exact `rustc --version`, `cargo --version`, plus backend tools (`adb --version`, `scrcpy-server` version, `hdc -v`, `xdotool --version`, Xcode build)
- `target_device`: named physical model, OS version/build, connection medium (USB / LAN peer), and scoped device identifier (redacted if sensitive)

### 2. Raw Non-Mock Verification Outputs (`is_mock: false`)
- Exact commands executed verbatim.
- `mgo doctor --json` output showing detected host tools and ready target counts.
- `mgo verify ... --json` (for local/attached targets) or live `mgo --daemon-url ...` CLI/MCP session output (for paired remote targets) proving:
  - `is_mock: false` across discovery, session, mirror, observe, action, and audit
  - `passed: true` and `duration_ms`
  - `ws_frames_received >= 2` and `ws_active_p95_ms` (for streaming targets) or explicit documented fail-closed reason (for non-streaming / sandboxed boundaries)
  - `verified_effect: "confirmed"` on at least one safe reversible action + `deduplicated: true` on duplicate `operation_id` replay
  - High-risk content-bound approval gate: rejected (`APPROVAL_REQUIRED`) without daemon-signed token and on forged/replayed token; accepted once with valid token
  - `OutcomeUnknown` permanent sealing verified (`retry_sealed_dedup: true`)
  - **0ms Human Preemption**: human input/takeover bumps `fence_epoch`, subsequent stale AI action returns `HTTP 409 / HUMAN_CONTROL_ACTIVE`, and human release returns to `idle`
  - **Redacted Audit Completeness**: `audit_coverage_complete: true`, `gaps: []`, `all_is_mock_false: true`
  - **Direction D Extra (required for `D1`–`D27`)**: `paired_unauth` blocks mutating control (`PEER_NOT_AUTHORIZED`), `authorize` enables control, remote human takeover preempts immediately, and `revoke` blocks immediately (`PEER_REVOKED`)

### 3. Safety, Privacy & Cleanup Attestation
- Confirm zero raw screenshots or free-text content persisted to disk.
- Confirm zero messaging, payment, email, or account-mutating apps touched.
- Confirm zero leftover background processes (`mgo-daemon`, `scrcpy-server`, `xcodebuild`, scratch windows) after teardown.
- List exact limitations and unverified platforms honestly.

### 4. Matrix Update Checklist
1. Commit `evidence/<link-id>-<platform>-YYYY-MM-DD.md`.
2. In `docs/phase1-matrix.md`, update only that link's `Hardware Status` cell to `verified ([evidence/<file>.md](../evidence/<file>.md))`.
3. Recompute the header summary and `## Totals` counts (`Local`, `Cross-Device`, `P0`, and `Grand total: N/42`) and verify arithmetic adds up to `42`.
4. Run `just check` and record the result in the PR.
