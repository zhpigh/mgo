# Phase 1 goals and acceptance checklist

All **42 directions** below are Phase 1 goals. The historical split of 24 directions plus 18 later directions no longer applies. This is the only checklist to update; the [README](../README.md) describes what runs today and the [product goal](product.md#product-goal) explains the control model.

Read each arrow as **controller → target**. A and C use one device. B, D, E and F require two distinct devices, even when both run the same OS. For example, A1 targets the controller Mac itself; E1 targets a second Mac. The cross-device lists run in controller-first, row-major order.

## First release candidate: four equal-priority desktop-to-phone directions

**B1, B2, B4 and B5 have equal highest priority (P0).** For each pair, demonstrate the following in one explicitly authorized daemon session on the specified real computer and selected physical phone:

1. Show a live mirror of the selected phone on the computer. A human operates a safe test surface through the mirror; a visible change on the phone is reflected back in the mirror. A screenshot, a passive stream or a device listing alone cannot pass.
2. Give the AI a scoped lease. Show an AI action reaching that same phone at device level through the same daemon session and observe its effect. The AI must not click the mirror, move the host pointer or type through the host keyboard.
3. The human takes over from the mirror without the AI's cooperation. Show that the daemon fences the old lease, rejects a subsequent AI action before delivery and leaves the human able to operate the phone. Match the takeover and refusal to that session in the redacted audit. AI control can resume only after an explicit new grant.

When **all four** pass, Phase 1 is **more than halfway complete in value for common use cases** and the tested revision is the **first release candidate**. This is not a claim that more than half of the 42 rows passed, that Phase 1 is complete, or that a release has shipped.

## Recording acceptance

Check a row only when its own evidence shows human and authorized AI control of the intended target, an observable effect, and independent human takeover with subsequent AI input refused and audited. For each passing row link a redacted report with the controller and target OS versions, named test hardware and selected target, safe actions and observed effects, takeover/refusal and audit outcome, exact tested revision (and fingerprint if dirty), and steps a reviewer can repeat. For the four P0 rows, fill in the fields under that row and include the live-mirror observations. Do not retain frames, free text or personal identifiers. This checklist does not authorize a hardware test.

An unchecked row means the evidence does not close that direction. A compile, mock, API receipt, one application launch, or a pass on a different pair cannot check it. Partial reports below explain what remains unproven.

### A — Desktop controls itself

- [ ] A1 macOS → macOS (same computer) — [Scratch AppKit input observed on macOS 15.8.1](../evidence/phase1-macos-native-transport.md); no end-to-end takeover and refusal on that host.
- [ ] A2 Windows → Windows (same computer) — [Native input compile and deterministic tests](../evidence/windows-linux-native-input-2026-12-06.md); no named-host acceptance.
- [ ] A3 Linux → Linux (same computer) — [Native input compile and deterministic tests](../evidence/windows-linux-native-input-2026-12-06.md); no named-host acceptance.

### B — Desktop controls a connected phone

- [ ] B1 macOS → Android **(P0)** — [real daemon frame preflight](../evidence/android-b1-real-frame-preflight-2026-12-08.md); no accepted physical pair.
  - The named macOS host and one authorized Android target reached the same-session `bridge_open` and one in-memory `frame_next`; grant-less `frame_input` was refused with zero device writes. A UI-agnostic mirror surface, accepted human input after a valid grant, AI device-level effect, independent takeover, post-fence AI refusal and redacted audit remain unverified. OS versions / selected target details and an accepted revision report are not yet recorded. [Historical USB launch candidate][launch].
- [ ] B2 macOS → iOS (iPhone) **(P0)** — [iOS transport tests](../evidence/phase1-ios-transport-2026-12-06.md); no accepted physical pair.
  - OS versions / selected target: not recorded for a physical run. Human mirror and AI actions / observed effects: not demonstrated. Takeover / post-fence refusal / audit: not demonstrated on hardware. Accepted revision / report: none.
- [ ] B3 macOS → HarmonyOS — [HDC transport tests](../evidence/phase1-harmonyos-hdc-transport-2026-12-06.md); no accepted physical pair.
- [ ] B4 Windows → Android **(P0)** — [The USB launch candidate is macOS-only][launch]; no accepted Windows pair.
  - OS versions / selected target: not recorded for a physical run. Human mirror and AI actions / observed effects: not demonstrated. Takeover / post-fence refusal / audit: not demonstrated on hardware. Accepted revision / report: none.
- [ ] B5 Windows → iOS (iPhone) **(P0)** — [No Windows-to-iPhone launch path in the candidate][launch]; no accepted physical pair.
  - OS versions / selected target: not recorded for a physical run. Human mirror and AI actions / observed effects: not demonstrated. Takeover / post-fence refusal / audit: not demonstrated on hardware. Accepted revision / report: none.
- [ ] B6 Windows → HarmonyOS — No accepted physical pair.
- [ ] B7 Linux → Android — No accepted physical pair.
- [ ] B8 Linux → iOS (iPhone) — No accepted physical pair.
- [ ] B9 Linux → HarmonyOS — No accepted physical pair.

### C — Phone controls itself

- [ ] C1 Android → Android (same phone) — [On-device bridge and SDK](../evidence/phase1-mobile-native-and-sdk-2026-12-06.md); no accepted on-device session.
- [ ] C2 iOS (iPhone) → iOS (iPhone) (same phone) — No accepted on-device session.
- [ ] C3 HarmonyOS → HarmonyOS (same phone) — No accepted on-device session.

### D — Phone controls a paired desktop

The [Direction D report](../evidence/phase1-direction-d.md) covers the peer path, not acceptance on the following physical pairs.

- [ ] D1 Android → macOS — No accepted physical pair.
- [ ] D2 Android → Windows — No accepted physical pair.
- [ ] D3 Android → Linux — No accepted physical pair.
- [ ] D4 iOS (iPhone) → macOS — No accepted physical pair.
- [ ] D5 iOS (iPhone) → Windows — No accepted physical pair.
- [ ] D6 iOS (iPhone) → Linux — No accepted physical pair.
- [ ] D7 HarmonyOS → macOS — No accepted physical pair.
- [ ] D8 HarmonyOS → Windows — No accepted physical pair.
- [ ] D9 HarmonyOS → Linux — No accepted physical pair.

### E — One computer controls another computer

The [loopback peer transport report](../evidence/phase1-peer-real-transport-2026-12-06.md) is not an off-host run.

- [ ] E1 macOS → macOS (second computer) — No accepted physical pair.
- [ ] E2 macOS → Windows — No accepted physical pair.
- [ ] E3 macOS → Linux — No accepted physical pair.
- [ ] E4 Windows → macOS — No accepted physical pair.
- [ ] E5 Windows → Windows (second computer) — No accepted physical pair.
- [ ] E6 Windows → Linux — No accepted physical pair.
- [ ] E7 Linux → macOS — No accepted physical pair.
- [ ] E8 Linux → Windows — No accepted physical pair.
- [ ] E9 Linux → Linux (second computer) — No accepted physical pair.

### F — One phone controls another phone

- [ ] F1 Android → Android (second phone) — No accepted physical pair.
- [ ] F2 Android → iOS (iPhone) — No accepted physical pair.
- [ ] F3 Android → HarmonyOS — No accepted physical pair.
- [ ] F4 iOS (iPhone) → Android — No accepted physical pair.
- [ ] F5 iOS (iPhone) → iOS (iPhone) (second phone) — No accepted physical pair.
- [ ] F6 iOS (iPhone) → HarmonyOS — No accepted physical pair.
- [ ] F7 HarmonyOS → Android — No accepted physical pair.
- [ ] F8 HarmonyOS → iOS (iPhone) — No accepted physical pair.
- [ ] F9 HarmonyOS → HarmonyOS (second phone) — No accepted physical pair.

[launch]: ../evidence/phone-api-launch-integration-2026-12-08.md
