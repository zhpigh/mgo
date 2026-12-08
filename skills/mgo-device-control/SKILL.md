---
name: mgo-device-control
description: Control supported phone targets or the local desktop direction through the MGO Phase 1 MCP tools or CLI, using the daemon-owned phone and desktop APIs with fail-closed delivery, takeover, fence, and reconciliation rules.
---

# MGO device control (Phase 1)

This skill targets the frozen WP1 protocol **1.0**, the daemon-local phone API
**version 2**, and the daemon-local desktop API **version 1**.

The daemon now ships a **loopback-only phone API listener** (`mgo-daemon
--backend phone`, default `127.0.0.1:8791`, overridable with `--phone-api`). It
serves the eight closed phone routes through the existing
`PhoneApiDispatcher` and one `SessionRuntime`. The lane is deterministic and
device-free: the effect path is the compiled Android adapter over the mock
transport. It is **not** real-device verification, it provides **no caller
authentication**, and its claim ledger is **in-memory and non-durable**.

The phone direction and the desktop direction are **separate**: separate
backends, listeners, request envelopes, tool namespaces, and CLI families.
Never send a desktop request through the phone surface or a phone request
through the desktop surface, and never fall back between them.

## Tool availability (Phase 1)

The 14 `mgo_phase1_*` tools are a closed inventory, but not all are served by
this source drop. Read this before using a tool.

| Tool | Status |
|---|---|
| `mgo_phase1_capabilities` | Live. Local inventory; no I/O. |
| `mgo_phase1_claim_open`, `mgo_phase1_submit_ai`, `mgo_phase1_dispatch_next`, `mgo_phase1_human_takeover`, `mgo_phase1_submit_human`, `mgo_phase1_release_human_grant`, `mgo_phase1_emergency_fence`, `mgo_phase1_recover` | Served over `mgo-daemon --backend phone` on a loopback address (`MGO_PHONE_API_ADDR`). The three human routes are reachable but cannot succeed in this lane; see the note below. |
| `mgo_phase1_negotiate`, `mgo_phase1_discover`, `mgo_phase1_session`, `mgo_phase1_observe_ui_tree`, `mgo_phase1_audit_summary` | **Not served.** No WP1 endpoint exists. They fail closed with `unsupported_capability` and the reason `no WP1 endpoint is served`. Do not retry them or present them as usable. |

**The three human routes are served but cannot succeed in this lane.** Phase 1
ships no phone human credential provider. Every `mgo_phase1_human_takeover`
that reaches credential verification is refused by the daemon with
`broker_unavailable` (the reply carries `outcome: "human_takeover"` with
`decision: "rejected"`); earlier prerequisite failures—a stale session or
lease, an expired or mismatched claim (`stale_claim`), wrong credential scope,
or audit or fence unavailability—are refused with their own codes. **No grant
is ever issued**. Because no grant can exist,
`mgo_phase1_submit_human` and `mgo_phase1_release_human_grant` are refused with
`human_action_not_authorized` once a session is present (with no session the
code is `stale_session`). They stay listed as served because the routes
are reachable and the refusal is a daemon authority decision, not a transport
failure; a human workflow cannot succeed here until a phone human credential
provider exists. Use `mgo_phase1_emergency_fence` to stop AI action.

**The hosted phone lane and the local USB launch lane are different entry
points.** The statement above is about the hosted lane only
(`mgo-daemon --backend phone --phone-api <loopback>`), which wires
`NoHumanCredentialProvider` and therefore never issues a grant. The local USB
launch lane (`mgo-daemon --backend phone --stdio --launch local-usb --usb-pin
SERIAL TRANSPORT_ID`) is a different entry point: it does request a real system
biometric presence check for a takeover, and it can issue a limited human grant
when that presence is confirmed. That lane is **implemented, verified at fixture
and unit level, real-device end-to-end NOT verified**. It is not reachable
through the `mgo_phase1_*` surface above, which only speaks to the hosted lane.

`mgo_phase1_capabilities` reports the same split at runtime
(`transport.listener_shipped: true`, `transport.wp1_endpoint_served: false`).

## Authority boundary

- Use **only** the Phase 1 MCP tools or `mgo phase1` CLI commands. Never call
  backend adapters directly, never construct `SessionRuntime` state, and never
  maintain a second claim, session, lease, fence, idempotency, audit, or human
  authority cache.
- `SessionRuntime` behind the daemon is the sole authority. The surface maps
  arguments and reports daemon outcomes; it does not grant authority.
- The legacy `"local"` device identity is invalid on the Phase 1 surface.
- API version is mandatory: `version: 1.0` for WP1 protocol commands and
  `api_version: "2"` for phone API commands.
- Never send a caller wall-clock timestamp for runtime decisions. Monotonic
  deadlines and credential time windows are validated by the daemon's clock.
- Human identity can come only from a runtime-issued grant/credential; this
  lane issues none (see [Takeover, fence, and release](#takeover-fence-and-release)).
  Never fabricate, persist, echo, or log a pairing secret or human credential.

## Phone workflow (served routes)

Run the served steps in order. Stop at the first failure unless the step
explicitly describes recovery. The five WP1 tools are not part of this
workflow because this source drop serves no WP1 endpoint (see
[Tool availability](#tool-availability-phase-1)).

1. **Discover capabilities.** Call `mgo_phase1_capabilities` or
   `mgo phase1 capabilities`. Confirm that the surface reports the expected
   protocol/API versions and that the target platform is not blocked.
2. **Recover only when the daemon needs it.** If the daemon independently needs
   recovery (for example, after a restart), an authorized operator can call
   `mgo_phase1_recover` / `mgo phase1 recover --api-version 2`. This is a daemon
   authority transition, not a local reset: the daemon cleans up old authority
   and leaves no active session. A `recovered` reply does not report any
   action's result.
3. **Claim.** Call `mgo_phase1_claim_open` / `mgo phase1 claim-open` with
   `api_version: "2"` and the daemon-issued/validated claim fields. Keep the
   returned claim/session/fence values only for the immediate authorized
   workflow; do not turn them into a second authority store.
4. **Act.** Submit one action with `mgo_phase1_submit_ai` / `mgo phase1 submit-ai`
   using a stable **idempotency key**, then call `mgo_phase1_dispatch_next` /
   `mgo phase1 dispatch-next`. Never dispatch an action that was not admitted by
   the daemon.
5. **Confirm effect.** Use postconditions and the returned operation result.
   "Request accepted" is not proof that the intended effect occurred. This
   source drop serves no UI-tree observation or audit-summary endpoint, so do
   not substitute `mgo_phase1_observe_ui_tree` or `mgo_phase1_audit_summary`
   here; they fail closed as unserved.
6. **Recover a failed session only when required.** If an action's outcome is
   unknown, keep it unknown and reconcile through the daemon using the original
   idempotency key and operation id. Do not call recover to clear an unknown
   action result. Use `mgo_phase1_recover` only for a daemon authority
   transition, then obtain a fresh claim before acting.

## Takeover, fence, and release

**Human takeover cannot succeed in this lane.** Phase 1 ships no phone human
credential provider, so `mgo_phase1_human_takeover` / `mgo phase1 human-takeover`
is refused with `broker_unavailable` once it reaches credential verification.
Do not call it expecting a credential or a grant: no grant is ever issued, and
`mgo_phase1_submit_human` / `mgo_phase1_release_human_grant` can only be
refused. To stop AI action, use `mgo_phase1_emergency_fence`.

The local USB launch lane (`--launch local-usb --stdio`) is a different entry
point and does request a system biometric presence for a takeover. It is
implemented, verified at fixture and unit level, real-device end-to-end NOT
verified. The `mgo_phase1_*` tools above do not reach it.

- On human takeover request, **stop all AI action immediately**. Do not queue
  another AI action behind the takeover.
- Human takeover needs a runtime-issued credential that the daemon accepts.
  This lane issues none, so the call is refused. A credential is not a
  capability: even where a provider exists, the daemon must still accept it.
- Human actions need the runtime-issued grant that a successful takeover would
  return. No takeover succeeds here, so `mgo_phase1_submit_human` /
  `mgo phase1 submit-human` has no grant to use and cannot succeed. The surface
  does not create grants or counters.
- Use `mgo_phase1_emergency_fence` / `mgo phase1 emergency-fence` when AI action
  must be stopped urgently. Fencing is a daemon authority transition, not a
  local boolean.
- Release with `mgo_phase1_release_human_grant` /
  `mgo phase1 release-human-grant` only after a daemon-issued grant exists;
  there is none in this lane. Never "release" by forgetting local state.
- Held input is **cleaned up, not rolled back**. Follow the daemon result and
  cleanup timeout; do not assume a reverse gesture undoes a held key, pointer,
  gesture, modal, or temporary session.
- If a fenced session requires daemon recovery, keep AI action stopped. Use
  `mgo_phase1_recover` / `mgo phase1 recover` as in the [recovery example](examples/recover.md).
  Do not use recover in place of grant release or resume under the old claim.

## Desktop direction (Direction A)

The desktop direction is a **separate** surface from the phone workflow. Start
the daemon with `--backend desktop`; it starts no phone controller. Use
`mgo-mcp --desktop` or `mgo desktop <command>`, with the loopback-only
transport address `MGO_DESKTOP_API_ADDR`. Without an explicitly configured
transport, calls fail closed with `backend_disconnected` and `not_sent`.

- **Twelve `mgo_desktop_*` tools** mirror the twelve `mgo desktop` commands:
  `capabilities`, `status`, `audit-summary`, `connect`, `activate`, `lease`,
  `submit`, `heartbeat`, `fence`, `human-takeover`, `release`, `recover`.
- The daemon's single `DesktopAuthorityRuntime` owns claim, session, lease,
  fence, idempotency, audit, and takeover. The surface keeps no authority
  state and derives the target-action envelope and hashes.
- Desktop screen coordinates are valid **only** on this direction. They are
  never sent to the phone direction, and a `device_id` is rejected here.
- **No desktop human takeover.** Phase 1 has no desktop human credential.
  `mgo_desktop_human_takeover` / `mgo desktop human-takeover` always returns
  `human_action_not_authorized` with the stable reason
  `desktop_human_takeover_not_available` and `retryable: false`. Do not retry
  it or send a credential.
- **Fence only with `emergency_fence`.** Every other trigger is refused per
  trigger with `permission_denied` and
  `desktop_fence_trigger_<trigger>_not_available`; the refusal is recorded in
  the API refusal log, not as an authority fence event.
- **Read `capabilities` before acting.** It states at runtime that the
  authority store is **in-memory and non-durable**, that there is no desktop
  human credential, that accessibility-tree observation and `ui_reference` are
  not implemented, that screen capture is not implemented, and that
  connected-computer (Direction D) authority is not reachable.
- A `submitted` disposition is not proof of the intended screen effect.

See the [desktop direction example](examples/desktop-direction.md) for the full
connect/activate/lease/submit/fence sequence.

## Unknown or uncertain outcome

The result envelope reports `delivery` as one of:

- `response_received`: the daemon replied. Inspect `outcome` or `error`.
- `not_sent`: no request was sent. A retry is permitted only when the error is
  marked retryable and the caller still holds authority.
- `unknown`: the result is uncertain. **Never retry blindly.** Preserve the
  idempotency key/operation id, read the audit summary, and reconcile through
  the daemon before issuing any new request. The CLI exits `1` and includes a
  `reconciliation_hint` for this case.

## Platform boundaries

| Platform | What the Harness may expect today | Blocked / not verified |
|---|---|---|
| Android | An ADB transport implementation exists for discovery, observation, UI tree, touch/key/text, power/window, and human-takeover seams. | All ADB capabilities are **not real-device verified**. Clipboard read/write are blocked because shell clipboard behavior is version/permission dependent. |
| iOS | The source models the adapter boundary and a mock. | Every real capability is **platform blocked**: user-mediated discovery only, no production host control transport, no arbitrary cross-app capture/accessibility, no public touch/key/text injection, no general host clipboard access, and no real takeover signaling. |
| HarmonyOS | A real `hdc` transport exists for discovery, screen observation, touch/key/text input and the device-authorization check. | Every capability is **not real-device verified**. Trusted pairing, accessibility tree, clipboard and takeover cancellation are **platform blocked**; no documented device-side cancellation primitive exists, so the transport refuses instead of claiming one. |

Do not describe any platform as real-device capable based on this source tree.

## Choosing MCP or CLI

- MCP: start `mgo-mcp --phase1`, initialize JSON-RPC, list the fourteen
  `mgo_phase1_*` tools, and call them by name. The legacy mock server remains a
  separate default mode. The five WP1 tools fail closed as unserved; the eight
  phone tools reach the daemon only when `MGO_PHONE_API_ADDR` is set.
- CLI: use `mgo phase1 <command>` or, for the desktop direction,
  `mgo desktop <command>`. Stdout is one stable JSON object and always includes
  `request_id`. Exit codes are `0` success, `2` invalid request, `4`
  permission/human authority, `5` protocol version, `6` backend/broker
  unavailable, and `1` any other failure.

Start the phone listener with `mgo-daemon --backend phone` (default
`--phone-api 127.0.0.1:8791`), then point the client at it with
`MGO_PHONE_API_ADDR`. Both the daemon and the client refuse a non-loopback
address. When `MGO_PHONE_API_ADDR` is absent, phone calls fail closed with
`backend_disconnected` and `not_sent`. The desktop direction uses
`MGO_DESKTOP_API_ADDR` instead and never reads the phone address.
