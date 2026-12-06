---
name: mgo-device-control
description: Control supported phone targets through the MGO Phase 1 MCP tools or CLI, using the daemon-owned phone API and fail-closed delivery, takeover, fence, and reconciliation rules.
---

# MGO device control (Phase 1)

This skill targets the frozen WP1 protocol **1.0** and the daemon-local phone
API **version 1**. It is a **source-only** integration: no production phone API
listener, caller authentication, persistent authority store, or real-device
verification is shipped. Use it only where an authorized daemon transport has
been explicitly configured.

## Authority boundary

- Use **only** the Phase 1 MCP tools or `mgo phase1` CLI commands. Never call
  backend adapters directly, never construct `SessionRuntime` state, and never
  maintain a second claim, session, lease, fence, idempotency, audit, or human
  authority cache.
- `SessionRuntime` behind the daemon is the sole authority. The surface maps
  arguments and reports daemon outcomes; it does not grant authority.
- The legacy `"local"` device identity is invalid on the Phase 1 surface.
- API version is mandatory: `version: 1.0` for WP1 protocol commands and
  `api_version: "1"` for phone API commands.
- Never send a caller wall-clock timestamp for runtime decisions. Monotonic
  deadlines and credential time windows are validated by the daemon's clock.
- Human identity can come only from a runtime-issued grant/credential. Never
  fabricate, persist, echo, or log a pairing secret or human credential.

## Standard workflow

Run the steps in order. Stop at the first failure unless the step explicitly
describes recovery.

1. **Discover capabilities.** Call `mgo_phase1_capabilities` or
   `mgo phase1 capabilities`. Confirm that the surface reports the expected
   protocol/API versions and that the target platform is not blocked.
2. **Negotiate.** Call `mgo_phase1_negotiate` or `mgo phase1 negotiate` with
   `version: 1.0`, `client_version: 1.0`, and a supported window. A version
   failure is terminal; do not downgrade silently.
3. **Discover targets.** Call `mgo_phase1_discover` or `mgo phase1 discover`.
   Use an opaque actor identity; discovery does not grant control authority.
4. **Claim.** Call `mgo_phase1_claim_open` or `mgo phase1 claim-open` with
   `api_version: "1"` and the daemon-issued/validated claim fields. Keep the
   returned claim/session/fence values only for the immediate authorized
   workflow; do not turn them into a second authority store.
5. **Observe.** Read the session with `mgo_phase1_session` / `mgo phase1 session`,
   then read the tree with `mgo_phase1_observe_ui_tree` / `mgo phase1 observe-ui-tree`.
   Confirm the target, session, and current UI revision. Observation never grants authority.
6. **Act.** Submit one action with `mgo_phase1_submit_ai` / `mgo phase1 submit-ai`
   using a stable **idempotency key**, then call `mgo_phase1_dispatch_next` /
   `mgo phase1 dispatch-next`. Never dispatch an action that was not admitted by
   the daemon.
7. **Confirm effect.** Use postconditions, the returned operation result, and a
   fresh UI observation. "Request accepted" is not proof that the intended
   effect occurred.
8. **Audit.** Call `mgo_phase1_audit_summary` / `mgo phase1 audit-summary` and
   retain only the daemon's redacted summary in the workflow record.
9. **Recover a failed session only when required.** If an action's outcome is
   unknown, stop and reconcile it first using its original idempotency key and
   the audit summary for its operation id. If the evidence is inconclusive,
   keep the outcome unknown; do not call recover to clear it. If the daemon
   independently needs recovery (for example, after a restart), an authorized
   operator can call `mgo_phase1_recover` / `mgo phase1 recover --api-version 1`.
   This is a daemon authority transition, not a local reset: the daemon cleans
   up old authority and leaves no active session. A `recovered` reply does not
   report any action's result. Obtain a fresh claim and session before acting.

## Takeover, fence, and release

- On human takeover request, **stop all AI action immediately**. Do not queue
  another AI action behind the takeover.
- Call `mgo_phase1_human_takeover` / `mgo phase1 human-takeover` with a
  runtime-issued credential. A credential is not a capability: it must still
  be accepted by the daemon.
- Human actions use `mgo_phase1_submit_human` / `mgo phase1 submit-human` with
  the runtime-issued grant. The surface does not create grants or counters.
- Use `mgo_phase1_emergency_fence` / `mgo phase1 emergency-fence` when AI action
  must be stopped urgently. Fencing is a daemon authority transition, not a
  local boolean.
- Release with `mgo_phase1_release_human_grant` /
  `mgo phase1 release-human-grant`; never "release" by forgetting local state.
- Held input is **cleaned up, not rolled back**. Follow the daemon result and
  cleanup timeout; do not assume a reverse gesture undoes a held key, pointer,
  gesture, modal, or temporary session.
- If a fenced session requires daemon recovery, keep AI action stopped. Use
  `mgo_phase1_recover` / `mgo phase1 recover` as in the [recovery example](examples/recover.md).
  Do not use recover in place of grant release or resume under the old claim.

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
  separate default mode.
- CLI: use `mgo phase1 <command>`. Stdout is one stable JSON object and always
  includes `request_id`. Exit codes are `0` success, `2` invalid request, `4`
  permission/human authority, `5` protocol version, `6` backend/broker
  unavailable, and `1` any other failure.

The opt-in transport address is `MGO_PHONE_API_ADDR`. There is no listener in
this source tree; without an explicitly provided authorized transport, calls
fail closed with `backend_disconnected` and `not_sent`.
