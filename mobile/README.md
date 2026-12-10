# mgo Direction C — On-Device Mobile Self-Control Bridges

Clean-room MIT / Apache-2.0 on-device bridge contracts & reference services allowing an `mgo` node running directly on a phone (`Android`, `iOS`, `HarmonyOS`) to observe and control local apps through the exact same `ControlBackend`, `SessionManager`, 0ms human preemption, 3-state idempotency, high-risk approval gate, MCP (all 12 tools), CLI `--json`, and redacted JSONL audit trail.

## Security & Architecture Invariants

1. **Loopback-Only Binding**: Every bridge binds strictly to `127.0.0.1` (or Linux/Android Unix abstract socket `@mgo_android_self`). `mgo-backends::mobile_self` fails closed on any non-loopback address or URL.
2. **Human-First 0ms Preemption**: Touch/hardware input from the human owner immediately sets `human_active = true`, returning `{"ok":false,"code":"HUMAN_CONTROL_ACTIVE"}` for any incoming AI action in 0ms.
3. **Privacy**: Screenshots and typed text are streamed in memory only — never written to disk or logged in plaintext.
4. **Honest Platform Boundaries**:
   - **Android (`C1`)**: `mobile/android/MgoSelfBridgeService.kt` (`AccessibilityService` + optional `app_process` uid 2000 bridge) on `127.0.0.1:17331` (`MGO_ANDROID_SELF_ADDR`).
   - **iOS (`C2`)**: `mobile/ios/README.md` — reuses the MIT `MgoRunnerServer` XCUITest loopback bridge (`ios-runner/MgoRunnerUITests/MgoRunnerServer.swift`) on `http://127.0.0.1:8187` (`MGO_IOS_SELF_URL`). Strictly requires Developer Mode / non-App-Store XCUITest runner; strictly fail-closed in standard App Store sandboxes.
   - **HarmonyOS (`C3`)**: `mobile/harmonyos/MgoSelfBridgeExtension.ets` (`AccessibilityExtensionAbility` / `uitest` IPC bridge) on `127.0.0.1:17333` (`MGO_HARMONY_SELF_ADDR`); strictly fail-closed when absent.

## JSON-Line Loopback Protocol (`Android` & `HarmonyOS`)

Each request is a single UTF-8 JSON line terminated by `\n` (bounded to 16 MiB):

- `{"op":"health"}\n` -> `{"ok":true,"width":1080,"height":2400,"human_active":false,"bridge":"...","version":"2.0"}\n`
- `{"op":"screenshot"}\n` -> `{"ok":true,"width":1080,"height":2400,"captured_at_ms":1700000000000,"png_base64":"..."}\n`
- `{"op":"ui_tree"}\n` -> `{"ok":true,"nodes":[{"id":"...","text":"...","class_name":"...","bounds":[l,t,r,b],"clickable":true}]}\n`
- `{"op":"action","action":{"kind":"tap","x":540,"y":1200}}\n` -> `{"ok":true,"detail":"ok"}\n` (or `{"ok":false,"code":"HUMAN_CONTROL_ACTIVE","error":"..."}\n`)
- `{"op":"human_input","event":{"type":"pointer_down","x":540,"y":1200}}\n` -> `{"ok":true,"detail":"human_active"}\n`
