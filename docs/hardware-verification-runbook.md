# mgo v2 — 56-Link Hardware Verification Runbook (7 OSes)

Operator handbook for verifying all **56 links** (`7` local self-control + `7 × 7 = 49` directed cross-device links across **4 Desktop OSes**: `macOS`, `Windows`, `Linux`, `HarmonyOS Desktop` + **3 Mobile OSes**: `iOS`, `Android`, `HarmonyOS Mobile`) the moment target hardware is on the bench.

> **Current Authoritative Baseline** (see [docs/phase1-matrix.md](phase1-matrix.md)):
> - **Verified**: `2/56` (`A1` macOS→macOS, `B2` macOS→iOS; P0: `1/4`, Local: `1/7`, Cross-Device: `1/49`)
> - **Awaiting Hardware / Unverified**: `54/56`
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

- **Local (`A1`–`A4`, `C1`–`C3`) & directly attached USB/hdc targets (`B1`–`B5`, `B7`, `B9`, `B10`, `B12`, and `hdc`-attached `D28`–`D30`)**: `mgo verify` spawns its own **ephemeral in-process loopback daemon** (`127.0.0.1:0`), discovers directly connected targets on that host, and runs the self-contained invariant suite.
- **Paired remote targets (`remote:<PEER_ID>:<TARGET_DEV>`, i.e., `D1`–`D27`, `D31`–`D37`, remote-bridged `B6`/`B8`/`B11`, or peer-mode `D28`–`D30`)**: An ephemeral `mgo verify` daemon has an empty `PeerRegistry` and cannot see paired `remote:*` peers. Always run live-daemon `mgo --daemon-url http://127.0.0.1:17320` commands against the **running paired `mgo-daemon`**:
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

## Hardware Kit Index (All 56 Links — 0 Omissions, 0 Duplicates)

| Kit | Hardware Required | Links Covered | Count | Already Verified |
|---|---|---|---|---|
| **Kit 1** | Mac + iPhone | `A1`, `B2` (P0), `C2`, `D13` | 4 | `A1`, `B2` (2/4) |
| **Kit 2** | Mac + Android | `B1` (P0), `C1`, `D10` | 3 | `0/3` |
| **Kit 3** | Windows Host + Phones | `A2`, `B4` (P0), `B6`, `B7`, `D11`, `D14`, `D17` | 7 | `0/7` |
| **Kit 4** | Linux Host + Phones | `A3`, `B5` (P0), `B8`, `B9`, `D12`, `D15`, `D18` | 7 | `0/7` |
| **Kit 5A** | HarmonyOS Mobile + Mac | `B3`, `C3`, `D16` | 3 | `0/3` |
| **Kit 5B** | HarmonyOS Desktop (`2in1`/PC) + Phones | `A4`, `B10`, `B11`, `B12`, `D35`, `D36`, `D37` | 7 | `0/7` |
| **Kit 6A** | Dual-Host Desktop ↔ Desktop Pairs (4×4) | `D1`–`D9`, `D28`–`D34` | 16 | `0/16` |
| **Kit 6B** | Dual-Phone / Cross-Phone Mesh Pairs (3×3) | `D19`–`D27` | 9 | `0/9` |
| **Total** | | **All 56 links (`#1`–`#56`)** | **56** | **2/56** |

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
| 1 | `A1` | macOS → macOS | P1 | **verified** | `mgo doctor --json && mgo verify --device desktop:macos-local --json` |
| 9 | `B2` | macOS → iOS | **P0** | **verified** | `mgo doctor --json && mgo verify --device "ios:<UDID>" --json` |
| 6 | `C2` | iOS → iOS | P2 | awaiting_hardware | `mgo doctor --json && mgo verify --device mobile-self:ios --json` *(verify fail-closed sandbox rejection)* |
| 39 | `D13` | iOS → macOS | P1 | awaiting_hardware | `mgo --daemon-url http://127.0.0.1:17320 devices --json && mgo --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<MAC_PEER_ID>:desktop:macos-local" --json` *(then run `observe` / `action` / `takeover` / `audit`)* |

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
| 8 | `B1` | macOS → Android | **P0** | awaiting_hardware | `mgo doctor --json && mgo verify --serial "<ANDROID_SERIAL>" --json` |
| 5 | `C1` | Android → Android | P1 | awaiting_hardware | `mgo doctor --json && mgo verify --device mobile-self:android --json` |
| 36 | `D10` | Android → macOS | P1 | awaiting_hardware | `mgo --daemon-url http://127.0.0.1:17320 devices --json && mgo --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<MAC_PEER_ID>:desktop:macos-local" --json` *(then run `observe` / `action` / `takeover` / `audit`)* |

---

## Kit 3: Windows Host + Phones (7 Links: `A2`, `B4` [P0], `B6`, `B7`, `D11`, `D14`, `D17`)

### Prerequisites
- **Windows host (Win10/11 x64)**: Interactive logged-in desktop session (not Session 0 / locked screen) so Win32 `SendInput` and `GetSystemMetrics` succeed; `mgo.exe` and `mgo-desktop.exe` installed via `.\scripts\install.ps1`.
- **For `B4` (P0 Windows → Android)**: Android Platform Tools (`adb.exe` in `PATH` or `ADB_BIN`), `scrcpy-server` (`MGO_SCRCPY_SERVER`), `ffmpeg.exe`, USB driver installed, USB Debugging authorized.
- **For `B6` (Windows → iOS)**: Local USB iOS control uses loopback-only AMDS (`127.0.0.1:27015`) + XCUITest runner and fails closed when absent; cross-device path routes via `RemotePeerBackend` on a running paired Windows `mgo-daemon` to a paired macOS host holding the iPhone (`remote:<MAC_PEER_ID>:ios:<UDID>`).
- **For `B7` (Windows → HarmonyOS Mobile)**: HarmonyOS `hdc.exe` in `PATH` or `HDC_BIN`; device USB Debugging authorized (`hdc list targets` non-empty, `const.product.devicetype=phone`).
- **For `D11`/`D14`/`D17` (Mobile → Windows)**: Windows `mgo-daemon` paired via `mgo pair init/confirm/authorize` with the phone controller node.

### Links & Immediate Commands (PowerShell / Paired Live Daemon)

| # | Link | Pair | Priority | Status | 1-Line Discovery & Verification Command |
|---|---|---|---|---|---|
| 2 | `A2` | Windows → Windows | P1 | awaiting_hardware | `mgo.exe doctor --json; mgo.exe verify --device desktop:windows-local --json` |
| 11 | `B4` | Windows → Android | **P0** | awaiting_hardware | `mgo.exe doctor --json; mgo.exe verify --serial "<ANDROID_SERIAL>" --json` |
| 13 | `B6` | Windows → iOS | P2 | awaiting_hardware | `mgo.exe --daemon-url http://127.0.0.1:17320 devices --json; mgo.exe --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<MAC_PEER_ID>:ios:<UDID>" --json` *(plus local AMDS fail-closed check)* |
| 14 | `B7` | Windows → HarmonyOS Mobile | P1 | awaiting_hardware | `mgo.exe doctor --json; mgo.exe verify --device "harmony:<HDC_TARGET>" --json` |
| 37 | `D11` | Android → Windows | P1 | awaiting_hardware | `mgo --daemon-url http://127.0.0.1:17320 devices --json && mgo --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<WIN_PEER_ID>:desktop:windows-local" --json` *(then `observe` / `action` / `takeover` / `audit`)* |
| 40 | `D14` | iOS → Windows | P1 | awaiting_hardware | `mgo --daemon-url http://127.0.0.1:17320 devices --json && mgo --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<WIN_PEER_ID>:desktop:windows-local" --json` *(then `observe` / `action` / `takeover` / `audit`)* |
| 43 | `D17` | HarmonyOS Mobile → Windows | P1 | awaiting_hardware | `mgo --daemon-url http://127.0.0.1:17320 devices --json && mgo --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<WIN_PEER_ID>:desktop:windows-local" --json` *(then `observe` / `action` / `takeover` / `audit`)* |

---

## Kit 4: Linux Host + Phones (7 Links: `A3`, `B5` [P0], `B8`, `B9`, `D12`, `D15`, `D18`)

### Prerequisites
- **Linux host (x86_64)**:
  - **For `A3` (X11 local desktop)**: Active X11 session (`DISPLAY` set, `WAYLAND_DISPLAY` unset). Also run a negative test under Wayland (`WAYLAND_DISPLAY=wayland-0`) to record fail-closed behavior (`WaylandSessionUnsupported`).
  - **For `B5` (P0 Linux → Android)**: `adb` + `udev` rules for USB vendor ID, `scrcpy-server` (`/usr/share/scrcpy/scrcpy-server` or `MGO_SCRCPY_SERVER`), `ffmpeg`, Android USB Debugging authorized.
  - **For `B8` (Linux → iOS)**: Local USB iOS control fails closed on Linux; cross-device path routes via `RemotePeerBackend` on a running paired Linux `mgo-daemon` through a paired macOS peer.
  - **For `B9` (Linux → HarmonyOS Mobile)**: `hdc` in `PATH` or `HDC_BIN` + USB udev permissions; `hdc list targets` returns target ID (`const.product.devicetype=phone`).
  - **For `D12`/`D15`/`D18` (Mobile → Linux)**: Linux `mgo-daemon` paired via `mgo pair init/confirm/authorize` with the phone controller node.

### Links & Immediate Commands

| # | Link | Pair | Priority | Status | 1-Line Discovery & Verification Command |
|---|---|---|---|---|---|
| 3 | `A3` | Linux → Linux | P1 | awaiting_hardware | `mgo doctor --json && mgo verify --device desktop:linux-local --json` |
| 12 | `B5` | Linux → Android | **P0** | awaiting_hardware | `mgo doctor --json && mgo verify --serial "<ANDROID_SERIAL>" --json` |
| 15 | `B8` | Linux → iOS | P2 | awaiting_hardware | `mgo --daemon-url http://127.0.0.1:17320 devices --json && mgo --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<MAC_PEER_ID>:ios:<UDID>" --json` *(plus local Linux fail-closed check)* |
| 16 | `B9` | Linux → HarmonyOS Mobile | P1 | awaiting_hardware | `mgo doctor --json && mgo verify --device "harmony:<HDC_TARGET>" --json` |
| 38 | `D12` | Android → Linux | P1 | awaiting_hardware | `mgo --daemon-url http://127.0.0.1:17320 devices --json && mgo --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<LINUX_PEER_ID>:desktop:linux-local" --json` *(then `observe` / `action` / `takeover` / `audit`)* |
| 41 | `D15` | iOS → Linux | P1 | awaiting_hardware | `mgo --daemon-url http://127.0.0.1:17320 devices --json && mgo --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<LINUX_PEER_ID>:desktop:linux-local" --json` *(then `observe` / `action` / `takeover` / `audit`)* |
| 44 | `D18` | HarmonyOS Mobile → Linux | P1 | awaiting_hardware | `mgo --daemon-url http://127.0.0.1:17320 devices --json && mgo --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<LINUX_PEER_ID>:desktop:linux-local" --json` *(then `observe` / `action` / `takeover` / `audit`)* |

---

## Kit 5A: HarmonyOS Mobile + Mac (3 Links: `B3`, `C3`, `D16`)

### Prerequisites
- **macOS host**: HarmonyOS SDK `hdc` binary in `PATH` (or `HDC_BIN=/path/to/hdc`).
- **HarmonyOS phone**: Settings → Developer Options → **USB Debugging** enabled; USB host RSA trust confirmed so `hdc list targets` lists `<HDC_TARGET>` (not `[Empty]`); `hdc -t <HDC_TARGET> shell param get const.product.devicetype` returns `phone` (`platform: "harmony_os"`), and `uitest` + `snapshot_display` are available on device shell.
- **HarmonyOS Mobile self (`C3`)**: On-device `uitest` / Accessibility extension contract (`MobileSelfBackend`); fails closed until bridge is active.
- **HarmonyOS Mobile → Mac (`D16`)**: HarmonyOS phone controller paired with running macOS `mgo-daemon` via `RemotePeerBackend`.

### Links & Immediate Commands

| # | Link | Pair | Priority | Status | 1-Line Discovery & Verification Command |
|---|---|---|---|---|---|
| 10 | `B3` | macOS → HarmonyOS Mobile | P1 | awaiting_hardware | `mgo doctor --json && mgo verify --device "harmony:<HDC_TARGET>" --json` |
| 7 | `C3` | HarmonyOS Mobile → HarmonyOS Mobile | P2 | awaiting_hardware | `mgo doctor --json && mgo verify --device mobile-self:harmonyos --json` *(verify fail-closed until bridge active)* |
| 42 | `D16` | HarmonyOS Mobile → macOS | P1 | awaiting_hardware | `mgo --daemon-url http://127.0.0.1:17320 devices --json && mgo --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<MAC_PEER_ID>:desktop:macos-local" --json` *(then `observe` / `action` / `takeover` / `audit`)* |

---

## Kit 5B: HarmonyOS Desktop (`2in1`/PC) + Phones (7 Links: `A4`, `B10`, `B11`, `B12`, `D35`, `D36`, `D37`)

### Prerequisites
- **HarmonyOS Desktop (`2in1`/PC) host**: HarmonyOS Next PC/2-in-1 with `const.product.devicetype` returning `2in1`/`pc`/`desktop` (discovered as `platform: "harmonyos-desktop"` with `pointer: true`), `mgo-daemon` running locally (`127.0.0.1:17320`), and local `MgoSelfBridgeExtension.ets` / `hdc` bridge configured.
- **For `A4` (HarmonyOS Desktop → Self)**: Verify `mobile-self:harmonyos` loopback bridge or local `hdc` `2in1` self-target (fails closed until bridge active).
- **For `B10` (HarmonyOS Desktop → Android)**: `adb` + `scrcpy-server` attached directly, or paired via `RemotePeerBackend` to an Android host.
- **For `B11` (HarmonyOS Desktop → iOS)**: Local USB iOS fails closed on non-macOS; cross-device path routes via `RemotePeerBackend` through a paired macOS peer holding the iPhone.
- **For `B12` (HarmonyOS Desktop → HarmonyOS Mobile)**: `hdc` USB/TCP attached HarmonyOS phone (`const.product.devicetype=phone`) or paired via `RemotePeerBackend`.
- **For `D35`/`D36`/`D37` (Mobile → HarmonyOS Desktop)**: HarmonyOS Desktop `mgo-daemon` paired via `mgo pair init/confirm/authorize` with the mobile controller node.

### Links & Immediate Commands

| # | Link | Pair | Priority | Status | 1-Line Discovery & Verification Command |
|---|---|---|---|---|---|
| 4 | `A4` | HarmonyOS Desktop → HarmonyOS Desktop | P1 | awaiting_hardware | `mgo doctor --json && mgo verify --device mobile-self:harmonyos --json` *(verify `2in1`/desktop bridge or fail-closed until active)* |
| 17 | `B10` | HarmonyOS Desktop → Android | P1 | awaiting_hardware | `mgo doctor --json && mgo verify --serial "<ANDROID_SERIAL>" --json` *(or live paired daemon `remote:<ANDROID_PEER_ID>:android:<SERIAL>`)* |
| 18 | `B11` | HarmonyOS Desktop → iOS | P2 | awaiting_hardware | `mgo --daemon-url http://127.0.0.1:17320 devices --json && mgo --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<MAC_PEER_ID>:ios:<UDID>" --json` *(plus local non-macOS fail-closed check)* |
| 19 | `B12` | HarmonyOS Desktop → HarmonyOS Mobile | P1 | awaiting_hardware | `mgo doctor --json && mgo verify --device "harmony:<HDC_PHONE_TARGET>" --json` *(confirm `devicetype=phone` → `harmony_os`)* |
| 45 | `D35` | Android → HarmonyOS Desktop | P1 | awaiting_hardware | `mgo --daemon-url http://127.0.0.1:17320 devices --json && mgo --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<HARMONY_PC_PEER_ID>:harmony:<HDC_PC_TARGET>" --json` *(then `observe` / `action` / `takeover` / `audit`)* |
| 46 | `D36` | iOS → HarmonyOS Desktop | P1 | awaiting_hardware | `mgo --daemon-url http://127.0.0.1:17320 devices --json && mgo --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<HARMONY_PC_PEER_ID>:harmony:<HDC_PC_TARGET>" --json` *(then `observe` / `action` / `takeover` / `audit`)* |
| 47 | `D37` | HarmonyOS Mobile → HarmonyOS Desktop | P1 | awaiting_hardware | `mgo --daemon-url http://127.0.0.1:17320 devices --json && mgo --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<HARMONY_PC_PEER_ID>:harmony:<HDC_PC_TARGET>" --json` *(then `observe` / `action` / `takeover` / `audit`)* |

---

## Kit 6: Dual-Host Cross-OS Desktop↔Desktop & Mobile↔Mobile Mesh (25 Links: `D1`–`D9`, `D28`–`D34`, `D19`–`D27`)

### Prerequisites (Applies to Both 6A and 6B)
1. **Two real hosts/nodes** running non-mock `mgo daemon` over an authenticated LAN/tunnel (never expose unauthenticated loopback to public interfaces; peer endpoints enforce HMAC-SHA256 + ChaCha20-Poly1305 AEAD).
2. **Pairing & Trust Separation (`pairing != authorization`)** — execute on the controller's live daemon (`--daemon-url http://127.0.0.1:17320`) before opening a remote session (do **not** use ephemeral `mgo verify`, which starts an unpaired daemon with no `PeerRegistry`):
   ```sh
   # 1. Pair (produces paired_unauth — observe-only; confirm mutating action returns PEER_NOT_AUTHORIZED)
   mgo --daemon-url http://127.0.0.1:17320 pair init --peer-name "<TARGET_NODE>" --base-url "http://<TARGET_HOST>:17320" --json
   mgo --daemon-url http://127.0.0.1:17320 pair confirm --pairing-id "<PAIRING_UUID>" --code "<6_DIGIT_CODE>" --json
   # 2. Authorize explicit remote control
   mgo --daemon-url http://127.0.0.1:17320 pair authorize --peer-id "<TARGET_PEER_ID>" --json
   # 3. After observe / action / takeover / release / audit, revoke and confirm PEER_REVOKED:
   mgo --daemon-url http://127.0.0.1:17320 pair revoke --peer-id "<TARGET_PEER_ID>" --json
   ```
3. **Target host prerequisites**: Target node satisfies its own local/attached kit prerequisites (`A1`–`A4` for desktops; `B*`/`C*` for mobile). For `D28`–`D30` (`macOS`/`Windows`/`Linux` → `HarmonyOS Desktop`), direct `hdc` USB/TCP attachment (`const.product.devicetype=2in1` → `platform: "harmonyos-desktop"`) may also be verified directly via `mgo verify --device "harmony:<HDC_PC_TARGET>" --json`.

### Kit 6A: Dual-Host Desktop ↔ Desktop (16 Links: `D1`–`D9`, `D28`–`D34`)

After opening the session with the 1-line command below, run `mgo --daemon-url http://127.0.0.1:17320 observe --session <SID> --json`, `action --session <SID> ... --json`, `takeover --session <SID> --json`, `release --session <SID> --json`, and `audit --session <SID> --json`.

| # | Link | Controller → Target | Priority | Status | 1-Line Discovery & Verification / Session Open Command (on Controller) |
|---|---|---|---|---|---|
| 20 | `D1` | macOS → Windows | P1 | awaiting_hardware | `mgo --daemon-url http://127.0.0.1:17320 devices --json && mgo --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<WIN_PEER_ID>:desktop:windows-local" --json` |
| 21 | `D2` | macOS → Linux | P1 | awaiting_hardware | `mgo --daemon-url http://127.0.0.1:17320 devices --json && mgo --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<LINUX_PEER_ID>:desktop:linux-local" --json` |
| 22 | `D3` | macOS → macOS (remote) | P1 | awaiting_hardware | `mgo --daemon-url http://127.0.0.1:17320 devices --json && mgo --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<MAC2_PEER_ID>:desktop:macos-local" --json` |
| 23 | `D4` | Windows → macOS | P1 | awaiting_hardware | `mgo.exe --daemon-url http://127.0.0.1:17320 devices --json; mgo.exe --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<MAC_PEER_ID>:desktop:macos-local" --json` |
| 24 | `D5` | Windows → Linux | P1 | awaiting_hardware | `mgo.exe --daemon-url http://127.0.0.1:17320 devices --json; mgo.exe --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<LINUX_PEER_ID>:desktop:linux-local" --json` |
| 25 | `D6` | Windows → Windows (remote) | P1 | awaiting_hardware | `mgo.exe --daemon-url http://127.0.0.1:17320 devices --json; mgo.exe --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<WIN2_PEER_ID>:desktop:windows-local" --json` |
| 26 | `D7` | Linux → macOS | P1 | awaiting_hardware | `mgo --daemon-url http://127.0.0.1:17320 devices --json && mgo --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<MAC_PEER_ID>:desktop:macos-local" --json` |
| 27 | `D8` | Linux → Windows | P1 | awaiting_hardware | `mgo --daemon-url http://127.0.0.1:17320 devices --json && mgo --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<WIN_PEER_ID>:desktop:windows-local" --json` |
| 28 | `D9` | Linux → Linux (remote) | P1 | awaiting_hardware | `mgo --daemon-url http://127.0.0.1:17320 devices --json && mgo --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<LINUX2_PEER_ID>:desktop:linux-local" --json` |
| 29 | `D28` | macOS → HarmonyOS Desktop | P1 | awaiting_hardware | `mgo doctor --json && mgo verify --device "harmony:<HDC_PC_TARGET>" --json` *(confirm `platform: "harmonyos-desktop"`; or live paired daemon `remote:<HARMONY_PC_PEER_ID>:harmony:<HDC_PC_TARGET>`)* |
| 30 | `D29` | Windows → HarmonyOS Desktop | P1 | awaiting_hardware | `mgo.exe doctor --json; mgo.exe verify --device "harmony:<HDC_PC_TARGET>" --json` *(confirm `platform: "harmonyos-desktop"`; or live paired daemon `remote:<HARMONY_PC_PEER_ID>:harmony:<HDC_PC_TARGET>`)* |
| 31 | `D30` | Linux → HarmonyOS Desktop | P1 | awaiting_hardware | `mgo doctor --json && mgo verify --device "harmony:<HDC_PC_TARGET>" --json` *(confirm `platform: "harmonyos-desktop"`; or live paired daemon `remote:<HARMONY_PC_PEER_ID>:harmony:<HDC_PC_TARGET>`)* |
| 32 | `D31` | HarmonyOS Desktop → macOS | P1 | awaiting_hardware | `mgo --daemon-url http://127.0.0.1:17320 devices --json && mgo --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<MAC_PEER_ID>:desktop:macos-local" --json` |
| 33 | `D32` | HarmonyOS Desktop → Windows | P1 | awaiting_hardware | `mgo --daemon-url http://127.0.0.1:17320 devices --json && mgo --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<WIN_PEER_ID>:desktop:windows-local" --json` |
| 34 | `D33` | HarmonyOS Desktop → Linux | P1 | awaiting_hardware | `mgo --daemon-url http://127.0.0.1:17320 devices --json && mgo --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<LINUX_PEER_ID>:desktop:linux-local" --json` |
| 35 | `D34` | HarmonyOS Desktop → HarmonyOS Desktop (remote) | P1 | awaiting_hardware | `mgo --daemon-url http://127.0.0.1:17320 devices --json && mgo --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<HARMONY_PC2_PEER_ID>:harmony:<HDC_PC2_TARGET>" --json` |

### Kit 6B: Mobile ↔ Mobile Cross-Device Mesh (9 Links: `D19`–`D27`)

> Note: Remote iOS targets (`D20`, `D23`, `D26`) without an active macOS+XCUITest host fail closed at the iOS sandbox boundary; record either the verified fail-closed rejection or the macOS-bridged real-iPhone verification explicitly. After opening the session below, follow with `observe`, safe reversible `action`, `takeover`, `release`, and `audit` against `--daemon-url http://127.0.0.1:17320`.

| # | Link | Controller → Target | Priority | Status | 1-Line Live-Daemon Discovery & Session Open Command (on Controller) |
|---|---|---|---|---|---|
| 48 | `D19` | Android → Android (remote) | P2 | awaiting_hardware | `mgo --daemon-url http://127.0.0.1:17320 devices --json && mgo --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<PEER_ID>:android:<SERIAL_2>" --json` |
| 49 | `D20` | Android → iOS | P2 | awaiting_hardware | `mgo --daemon-url http://127.0.0.1:17320 devices --json && mgo --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<PEER_ID>:ios:<UDID>" --json` |
| 50 | `D21` | Android → HarmonyOS Mobile | P2 | awaiting_hardware | `mgo --daemon-url http://127.0.0.1:17320 devices --json && mgo --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<PEER_ID>:harmony:<HDC_TARGET>" --json` |
| 51 | `D22` | iOS → Android | P2 | awaiting_hardware | `mgo --daemon-url http://127.0.0.1:17320 devices --json && mgo --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<PEER_ID>:android:<SERIAL>" --json` |
| 52 | `D23` | iOS → iOS (remote) | P2 | awaiting_hardware | `mgo --daemon-url http://127.0.0.1:17320 devices --json && mgo --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<PEER_ID>:ios:<UDID_2>" --json` |
| 53 | `D24` | iOS → HarmonyOS Mobile | P2 | awaiting_hardware | `mgo --daemon-url http://127.0.0.1:17320 devices --json && mgo --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<PEER_ID>:harmony:<HDC_TARGET>" --json` |
| 54 | `D25` | HarmonyOS Mobile → Android | P2 | awaiting_hardware | `mgo --daemon-url http://127.0.0.1:17320 devices --json && mgo --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<PEER_ID>:android:<SERIAL>" --json` |
| 55 | `D26` | HarmonyOS Mobile → iOS | P2 | awaiting_hardware | `mgo --daemon-url http://127.0.0.1:17320 devices --json && mgo --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<PEER_ID>:ios:<UDID>" --json` |
| 56 | `D27` | HarmonyOS Mobile → HarmonyOS Mobile (remote) | P2 | awaiting_hardware | `mgo --daemon-url http://127.0.0.1:17320 devices --json && mgo --daemon-url http://127.0.0.1:17320 sessions open --device "remote:<PEER_ID>:harmony:<HDC_TARGET_2>" --json` |

---

## Required Evidence Fields to Flip a Row (`awaiting_hardware` → `verified`)

To promote any row in [docs/phase1-matrix.md](phase1-matrix.md) from `unverified` / `awaiting_hardware` to `verified`, create a committed report at `evidence/<link-id>-<platform>-YYYY-MM-DD.md` (see existing [evidence/a1-macos-local-2026-12-10.md](../evidence/a1-macos-local-2026-12-10.md) and [evidence/b2-mac-iphone-2026-12-10.md](../evidence/b2-mac-iphone-2026-12-10.md) as templates) containing **all** of the following fields:

### 1. Provenance & Named-Hardware Identity
- `date`: ISO date (`YYYY-MM-DD`)
- `link_id` & `direction`: exact link ID (e.g. `B1`, `B4`, `D1`, `D28`) and direction (`A`/`B`/`C`/`D`)
- `commit_sha`: exact `git rev-parse HEAD` verified
- `host_os` & `host_arch`: exact OS version/build and CPU arch (e.g. `Windows 11 24H2 x86_64`, `Ubuntu 24.04 LTS x86_64`, `HarmonyOS Next 2in1`)
- `toolchains`: exact `rustc --version`, `cargo --version`, plus backend tools (`adb --version`, `scrcpy-server` version, `hdc -v`, Xcode build)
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
  - **Direction D Extra (required for `D1`–`D37`)**: `paired_unauth` blocks mutating control (`PEER_NOT_AUTHORIZED`), `authorize` enables control, remote human takeover preempts immediately, and `revoke` blocks immediately (`PEER_REVOKED`)

### 3. Safety, Privacy & Cleanup Attestation
- Confirm zero raw screenshots or free-text content persisted to disk.
- Confirm zero messaging, payment, email, or account-mutating apps touched.
- Confirm zero leftover background processes (`mgo-daemon`, `scrcpy-server`, `xcodebuild`, scratch windows) after teardown.
- List exact limitations and unverified platforms honestly.

### 4. Matrix Update Checklist
1. Commit `evidence/<link-id>-<platform>-YYYY-MM-DD.md`.
2. In `docs/phase1-matrix.md`, update only that link's `Real Hardware Verified` cell to `verified ([evidence/<file>.md](../evidence/<file>.md))`.
3. Recompute the header summary and `## Totals` counts (`Local`, `Cross-Device`, `P0`, and `Grand total: N/56`) and verify arithmetic adds up to `56`.
4. Run `just check` and record the result in the PR.
