# Pattern: one human action under a runtime-issued grant

> **Phase 1 servability.** `human-takeover`, `submit-human` and
> `release-human-grant` are served over `mgo-daemon --backend phone`.
> `audit-summary` below has **no endpoint** and fails closed with
> `unsupported_capability` and the reason `no WP1 endpoint is served`.

- WP1 protocol version: **1.0**
- Daemon-local phone API version: **1**
- Transport: `MGO_PHONE_API_ADDR` (operator-configured)

## Preconditions

- A takeover has been accepted by the daemon and the returned `grant_id` is in
  scope for this operation.
- The grant is used once and released afterwards.
- The credential is issued by the runtime at takeover time and is passed in
  memory. It is never written to disk by this pattern.

## Exact commands

Takeover (only when the human has asked for control):

```sh
mgo phase1 human-takeover \
  --api-version 1 \
  --actor "{\"actor_class\":\"ai_or_untrusted_same_user\",\"actor_id\":\"$ACTOR_ID\",\"harness\":{\"name\":\"$HARNESS_NAME\",\"run_id\":\"$RUN_ID\"}}" \
  --credential "$MGO_RUNTIME_TAKEOVER_CREDENTIAL"
```

The human action:

```sh
IDEMPOTENCY_KEY="human-${RUN_ID}-step-1"

mgo phase1 submit-human \
  --api-version 1 \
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
mgo phase1 release-human-grant --api-version 1 --grant-id "$GRANT_ID"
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

```json
{
  "surface": "cli",
  "command": "submit-human",
  "api_version": "1",
  "request_id": "human-run-1-step-1",
  "correlation_id": "human-run-1-step-1",
  "delivery": "response_received",
  "outcome": { "outcome": "human_action", "result": {} },
  "error": null
}
```

The release call answers with `outcome.outcome == "human_grant_released"`; the
takeover call answers with `"human_takeover"`; the audit call answers with the
daemon's redacted summary.

## Error-handling rule

| Situation | Exit | Rule |
|---|---|---|
| Grant or human authority refused | `4` | Stop. Do not try another credential, actor, or claim. |
| Missing or malformed grant id | `2` | Fix the parameters; do not resend the same body. |
| Version mismatch | `5` | Terminal. |
| `delivery: "not_sent"` | `6` | Nothing was sent. Retry once with the **same** idempotency key while authority still holds. |
| `delivery: "unknown"` | `1` | **Never retry blindly.** Preserve `$IDEMPOTENCY_KEY` and `$GRANT_ID`, read the audit summary, and reconcile with the daemon before anything else. |
| Held input uncertain | `1` | Held input is cleaned up, not rolled back. Do not guess a reverse gesture; let the daemon cleanup timeout and the audit record settle it. |

The grant id and the credential come from the daemon. The CLI creates no grant,
no counter, and no second human-authority path.
