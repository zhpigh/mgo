# Human takeover, fence, release

Version-matched example for WP1 protocol **1.0** and phone API **version 1**.

This sequence is the fail-closed path. It is used when a human must take over
control of a target, or when AI action must stop immediately.

## Rules that apply before any command

1. **Stop AI action first.** When a takeover is requested, no further AI
   action is submitted or dispatched. Do not queue an AI action behind the
   takeover.
2. **Human identity comes only from a runtime-issued grant or credential.**
   Never fabricate one, never mint a counter, never reuse an old one, and never
   write one to disk. The credential is passed in memory and is not echoed by
   the surface.
3. **The daemon is the only authority.** The surface creates no grant, no
   counter, and no second human-authority path. A credential is not a
   capability: the daemon still has to accept it.
4. **Held input is cleaned up, not rolled back.** After a takeover or fence,
   follow the daemon's cleanup timeout and outcome. Do not assume a reverse
   gesture undoes a held key, pointer, gesture, modal, or temporary session.

## 1 — Request takeover

The credential below is issued by the runtime at the moment of takeover. This
document does not contain, and must never be filled with, a real credential.

```sh
# The credential is provided by the runtime, in memory, at takeover time.
CREDENTIAL_JSON="${MGO_RUNTIME_TAKEOVER_CREDENTIAL}"

mgo phase1 human-takeover \
  --api-version 1 \
  --actor '{"actor_class":"ai_or_untrusted_same_user","actor_id":"actor-run-42","harness":{"name":"example-harness","run_id":"run-42"}}' \
  --credential "$CREDENTIAL_JSON"
```

The credential DTO carries `credential_id`, `issuer`, `subject_actor_id`,
`nonce`, `device_id`, `session_id`, `claim_id`, `claim_epoch`, `os_user_id`,
`os_session_id`, `issued_at_ms`, `expires_at_ms`, `scope`, and `proof`. The
`issued_at_ms` / `expires_at_ms` values are credential claims that the daemon
validates against **its own** clock. The surface never substitutes the
caller's wall clock for them.

Expected shape:

```json
{
  "surface": "cli",
  "command": "human-takeover",
  "api_version": "1",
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

An exit code of `4` means the daemon refused the takeover. Human action is not
permitted in that case; escalate to the operator instead of trying another
credential.

## 2 — Submit one human action under the issued grant

```sh
mgo phase1 submit-human \
  --api-version 1 \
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
  "api_version": "1",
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

## 3 — Emergency fence (stop AI action now)

Use this when AI action must stop urgently and a takeover handshake is not
enough. Fencing is a daemon authority transition, not a local boolean.

```sh
mgo phase1 emergency-fence \
  --api-version 1 \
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
  "api_version": "1",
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

```sh
mgo phase1 release-human-grant --api-version 1 --grant-id grant-abc
```

```json
{
  "surface": "cli",
  "command": "release-human-grant",
  "api_version": "1",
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

Release is a daemon call. Never "release" by forgetting local state, and never
assume that a local cleanup ends the grant.

## Error-handling rules for this sequence

- `delivery: "unknown"` (exit `1`, with `reconciliation_hint`): the daemon may
  not have received the takeover, fence, or release. **Do not resend.** A
  repeated fence is a new daemon authority transition, not a retry of an
  uncertain one. Read the audit summary and reconcile first.
- `delivery: "not_sent"` (exit `6`): nothing was sent. It is safe to send the
  same call once authority is confirmed.
- Exit `4`: human authority was denied. Stop; do not attempt a different
  credential, actor, or claim.
- Exit `5`: the phone API version is not `1`. Terminal.
- Exit `2`: the request shape is invalid (for example a missing grant id).
  Fix the parameters; do not resend the same body.
- Never include a credential, a nonce, a pairing secret, or node text in a
  script, a log, a workflow record, or an error message. The surface's error
  `detail` field carries only static diagnostics.
