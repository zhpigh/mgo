# Pattern: one human action under a runtime-issued grant

> **Phase 1 servability.** `human-takeover`, `submit-human` and
> `release-human-grant` are served over `mgo-daemon --backend phone`, but in
> this lane they cannot succeed: Phase 1 ships no phone human credential
> provider, so a takeover that reaches credential verification is refused with
> `broker_unavailable` (earlier prerequisite failures are refused with their own
> codes), no grant is ever issued, and submit-human and release-human-grant are
> then refused with `human_action_not_authorized` once a session is present (with
> no session the code is `stale_session`). The success shape below is
> **unreachable in this lane**; it is what would occur once a phone human
> credential provider exists. `audit-summary` below has **no endpoint** and
> fails closed with `unsupported_capability` and the reason `no WP1 endpoint is
> served`.
>
> **A different entry point exists.** The hosted lane above wires
> `NoHumanCredentialProvider`. The local USB launch lane
> (`mgo-daemon --backend phone --stdio --launch local-usb --usb-pin SERIAL
> TRANSPORT_ID`) is a separate entry that does request a real system biometric
> presence for a takeover and can issue a limited human grant once that
> presence is confirmed. That lane is implemented, verified at fixture and unit
> level, real-device end-to-end NOT verified. The pattern below describes the
> hosted lane only.

- WP1 protocol version: **1.0**
- Daemon-local phone API version: **2**
- Transport: `MGO_PHONE_API_ADDR` (operator-configured)

## Preconditions

- A takeover has been accepted by the daemon and the returned `grant_id` is in
  scope for this operation. This cannot happen in this lane (no takeover is
  accepted), so the success path below is unreachable here.
- The grant is used once and released afterwards.
- The credential is issued by the runtime at takeover time and is passed in
  memory. It is never written to disk by this pattern.

## Exact commands

Takeover (only when the human has asked for control):

```sh
mgo phase1 human-takeover \
  --api-version 2 \
  --actor "{\"actor_class\":\"ai_or_untrusted_same_user\",\"actor_id\":\"$ACTOR_ID\",\"harness\":{\"name\":\"$HARNESS_NAME\",\"run_id\":\"$RUN_ID\"}}" \
  --credential "$MGO_RUNTIME_TAKEOVER_CREDENTIAL"
```

The human action:

```sh
IDEMPOTENCY_KEY="human-${RUN_ID}-step-1"

mgo phase1 submit-human \
  --api-version 2 \
  --operation-id "$IDEMPOTENCY_KEY" \
  --idempotency-key "$IDEMPOTENCY_KEY" \
  --grant-id "$GRANT_ID" \
  --device-id "$DEVICE_ID" \
  --session-id "$SESSION_ID" \
  --claim-id "$CLAIM_ID" \
  --claim-epoch "$CLAIM_EPOCH" \
  --expected-fence-epoch "$FENCE_EPOCH" \
  --action '{"action":"tap","params":{"x":120,"y":240}}'
```

Release the grant:

```sh
mgo phase1 release-human-grant --api-version 2 --grant-id "$GRANT_ID"
```

Audit:

```sh
mgo phase1 audit-summary \
  --version 1.0 \
  --actor "{\"actor_id\":\"$ACTOR_ID\",\"actor_class\":\"ai_or_untrusted_same_user\",\"harness\":{\"name\":\"$HARNESS_NAME\",\"run_id\":\"$RUN_ID\"}}" \
  --operation-id "$IDEMPOTENCY_KEY" \
  --limit 20
```

## Expected JSON shape

**Unreachable in this lane.** The shape below is what would occur once a phone
human credential provider exists.

```json
{
  "surface": "cli",
  "command": "submit-human",
  "api_version": "2",
  "request_id": "human-run-1-step-1",
  "correlation_id": "human-run-1-step-1",
  "delivery": "response_received",
  "outcome": { "outcome": "human_action", "result": {} },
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

With the claim's session and lease in place, in this lane the takeover call
returns `outcome.outcome == "human_takeover"` with
`outcome.decision.decision == "rejected"` and
`outcome.decision.error == "broker_unavailable"` once the credential reaches
verification; the submit-human and release-human-grant calls return
`error.code == "human_action_not_authorized"` once a session is present (with no
session the code is `stale_session`); the audit call fails closed with
`unsupported_capability`. Once a credential provider exists, the release call
would answer with `outcome.outcome == "human_grant_released"`, the takeover call
with `"human_takeover"`, and the audit call still has no endpoint.

## Error-handling rule

| Situation | Exit | Rule |
|---|---|---|
| Grant or human authority refused | `4` | Stop. Do not try another credential, actor, or claim. In this lane no grant exists, so this refusal is the expected outcome. |
| Takeover refused at credential verification, `broker_unavailable` | `0` | The route is served and the daemon refused the credential; earlier prerequisite failures return their own codes instead. No grant exists in this lane. Stop the human path. |
| Missing or malformed grant id | `2` | Fix the parameters; do not resend the same body. |
| Version mismatch | `5` | Terminal. |
| `delivery: "not_sent"` | `6` | Nothing was sent. Retry once with the **same** idempotency key while authority still holds. |
| `delivery: "unknown"` | `1` | **Never retry blindly.** Preserve `$IDEMPOTENCY_KEY` and `$GRANT_ID`, read the audit summary, and reconcile with the daemon before anything else. |
| Held input uncertain | `1` | Held input is cleaned up, not rolled back. Do not guess a reverse gesture; let the daemon cleanup timeout and the audit record settle it. |

The grant id and the credential come from the daemon. The CLI creates no grant,
no counter, and no second human-authority path.
