# Human takeover, fence, release

Version-matched example for WP1 protocol **1.0** and phone API **version 2**.

This sequence is the fail-closed path. It is used when a human must take over
control of a target, or when AI action must stop immediately.

> **Phase 1 reachability.** The three human routes are served in this lane but
> cannot succeed. Phase 1 ships no phone human credential provider, so
> `human-takeover` is refused with `broker_unavailable` once it reaches
> credential verification (earlier prerequisite failures get their own codes),
> and no grant is ever issued. With no grant in existence, `submit-human` and
> `release-human-grant` are refused with `human_action_not_authorized` once a
> session is present (with no session the code is `stale_session`). Step 3
> (`emergency-fence`) does work. The success shapes in steps 1, 2 and 4 are
> therefore marked **unreachable in this lane**: each is the shape that would
> occur once a phone human credential provider exists. The actual responses in
> this lane are shown next to them.

## Rules that apply before any command

1. **Stop AI action first.** When a takeover is requested, no further AI
   action is submitted or dispatched. Do not queue an AI action behind the
   takeover.
2. **Human identity comes only from a runtime-issued grant or credential.**
   Never fabricate one, never mint a counter, never reuse an old one, and never
   write one to disk. The credential is passed in memory and is not echoed by
   the surface. This lane issues none, so no human identity is available here.
3. **The daemon is the only authority.** The surface creates no grant, no
   counter, and no second human-authority path. A credential is not a
   capability: the daemon still has to accept it.
4. **Held input is cleaned up, not rolled back.** After a takeover or fence,
   follow the daemon's cleanup timeout and outcome. Do not assume a reverse
   gesture undoes a held key, pointer, gesture, modal, or temporary session.

## 1 — Request takeover

The credential below would be issued by the runtime at the moment of takeover.
No such credential is issued in this lane. This document does not contain, and
must never be filled with, a real credential.

```sh
# The credential is provided by the runtime, in memory, at takeover time.
CREDENTIAL_JSON="${MGO_RUNTIME_TAKEOVER_CREDENTIAL}"

mgo phase1 human-takeover \
  --api-version 2 \
  --actor '{"actor_class":"ai_or_untrusted_same_user","actor_id":"actor-run-42","harness":{"name":"example-harness","run_id":"run-42"}}' \
  --credential "$CREDENTIAL_JSON"
```

The credential DTO carries `credential_id`, `issuer`, `subject_actor_id`,
`nonce`, `device_id`, `session_id`, `claim_id`, `claim_epoch`, `os_user_id`,
`os_session_id`, `issued_at_ms`, `expires_at_ms`, `scope`, and `proof`. The
`issued_at_ms` / `expires_at_ms` values are credential claims that the daemon
validates against **its own** clock. The surface never substitutes the
caller's wall clock for them.

Actual response in this lane once the request reaches credential verification
(the route is served; the daemon refuses the takeover; earlier prerequisite
failures are refused with their own codes):

```json
{
  "surface": "cli",
  "command": "human-takeover",
  "api_version": "2",
  "request_id": "req-...",
  "correlation_id": "req-...",
  "delivery": "response_received",
  "outcome": {
    "outcome": "human_takeover",
    "decision": {
      "decision": "rejected",
      "error": "broker_unavailable",
      "...": "remaining daemon decision fields"
    }
  },
  "error": null
}
```

This is not a transport failure: the request reached the daemon and the refusal
is a daemon authority decision. No grant is created, so do not continue to
step 2. The call exits `0` with `delivery: "response_received"`; the refusal is
inside `outcome.decision`, not in a top-level `error`.

**Unreachable in this lane — success shape once a credential provider exists:**

```json
{
  "surface": "cli",
  "command": "human-takeover",
  "api_version": "2",
  "request_id": "req-...",
  "correlation_id": "req-...",
  "delivery": "response_received",
  "outcome": {
    "outcome": "human_takeover",
    "decision": { "...": "daemon takeover decision" }
  },
  "error": null
}
```

An exit code of `4` is a human-authority refusal (`permission_denied` or
`human_action_not_authorized`), not the `broker_unavailable` refusal above.
Escalate to the operator instead of trying another credential.

## 2 — Submit one human action under the issued grant

**Unreachable in this lane.** No takeover succeeds, so no grant exists to use
here; with a session present this call is refused with
`human_action_not_authorized` (exit `4`; with no session the code is
`stale_session`). The success shape below is what would occur once a credential
provider exists.

```sh
mgo phase1 submit-human \
  --api-version 2 \
  --operation-id op-run-42-human-1 \
  --idempotency-key op-run-42-human-1 \
  --grant-id grant-abc \
  --device-id device-abc \
  --session-id session-abc \
  --claim-id claim-abc \
  --claim-epoch 1 \
  --expected-fence-epoch 1 \
  --action '{"action":"tap","params":{"x":120,"y":240}}'
```

`--idempotency-key` is the same stable, caller-owned key rule as for AI
actions. The grant id comes from the daemon's takeover decision, not from a
local counter.

```json
{
  "surface": "cli",
  "command": "submit-human",
  "api_version": "2",
  "request_id": "req-...",
  "correlation_id": "req-...",
  "delivery": "response_received",
  "outcome": {
    "outcome": "human_action",
    "result": { "...": "daemon action result" }
  },
  "error": null
}
```

Actual response in this lane once a session is present (with no session the code
is `stale_session`):

```json
{
  "surface": "cli",
  "command": "submit-human",
  "api_version": "2",
  "request_id": "req-...",
  "correlation_id": "req-...",
  "delivery": "response_received",
  "outcome": null,
  "error": {
    "code": "human_action_not_authorized",
    "retryable": false,
    "message": "Human action authority was not granted."
  }
}
```

This is a daemon authority refusal (exit `4`), not a transport failure: the
request reached the authority, which found no grant. Do not try another grant
id; none exists in this lane.

## 3 — Emergency fence (stop AI action now)

Use this when AI action must stop urgently and a takeover handshake is not
enough. Fencing is a daemon authority transition, not a local boolean. This
step does work in this lane.

```sh
mgo phase1 emergency-fence \
  --api-version 2 \
  --actor '{"actor_class":"ai_or_untrusted_same_user","actor_id":"actor-run-42","harness":{"name":"example-harness","run_id":"run-42"}}' \
  --device-id device-abc \
  --session-id session-abc \
  --claim-id claim-abc \
  --claim-epoch 1
```

```json
{
  "surface": "cli",
  "command": "emergency-fence",
  "api_version": "2",
  "request_id": "req-...",
  "correlation_id": "req-...",
  "delivery": "response_received",
  "outcome": {
    "outcome": "emergency_fence",
    "decision": { "...": "daemon fence decision" }
  },
  "error": null
}
```

After a fence, do not submit another action under the fenced claim. The fence
epoch is daemon-owned; the surface does not track it locally.

## 4 — Release the human grant

**Unreachable in this lane.** No grant is ever issued here, so there is nothing
to release; with a session present the call is refused with
`human_action_not_authorized` (exit `4`; with no session the code is
`stale_session`). The success shape below is what would occur once a credential
provider exists.

```sh
mgo phase1 release-human-grant --api-version 2 --grant-id grant-abc
```

```json
{
  "surface": "cli",
  "command": "release-human-grant",
  "api_version": "2",
  "request_id": "req-...",
  "correlation_id": "req-...",
  "delivery": "response_received",
  "outcome": {
    "outcome": "human_grant_released",
    "grant": { "...": "daemon grant state" }
  },
  "error": null
}
```

Actual response in this lane once a session is present (with no session the code
is `stale_session`):

```json
{
  "surface": "cli",
  "command": "release-human-grant",
  "api_version": "2",
  "request_id": "req-...",
  "correlation_id": "req-...",
  "delivery": "response_received",
  "outcome": null,
  "error": {
    "code": "human_action_not_authorized",
    "retryable": false,
    "message": "Human action authority was not granted."
  }
}
```

Release is a daemon call. In this lane there is no grant to release, so the
call is refused. Once a grant exists, never "release" by forgetting local state,
and never assume that a local cleanup ends the grant.

## Error-handling rules for this sequence

- `delivery: "unknown"` (exit `1`, with `reconciliation_hint`): the daemon may
  not have received the takeover, fence, or release. **Do not resend.** A
  repeated fence is a new daemon authority transition, not a retry of an
  uncertain one. Read the audit summary and reconcile first.
- `delivery: "not_sent"` (exit `6`): nothing was sent. It is safe to send the
  same call once authority is confirmed.
- `outcome.decision.error: "broker_unavailable"` (takeover; exit `0`): the route
  is served and the daemon refused the credential once it reached credential
  verification, because this lane has no phone human credential provider.
  Earlier prerequisite failures return their own codes instead. Stop; no grant
  exists.
- Exit `4`: human authority was denied (for example `submit-human` or
  `release-human-grant` with no grant). Stop; do not attempt a different
  credential, actor, or claim.
- Exit `5`: the phone API version is unsupported. Terminal.
- Exit `2`: the request shape is invalid (for example a missing grant id).
  Fix the parameters; do not resend the same body.
- Never include a credential, a nonce, a pairing secret, or node text in a
  script, a log, a workflow record, or an error message. The surface's error
  `detail` field carries only static diagnostics.
