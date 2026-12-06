# Pattern: reconcile an uncertain operation without blind retry

> **Phase 1 servability.** `submit-ai` is served over `mgo-daemon --backend
> phone`. `audit-summary`, `session` and `observe-ui-tree` below have **no
> endpoint** and fail closed with `unsupported_capability` and the reason
> `no WP1 endpoint is served`; when they are unavailable, keep the outcome
> unknown and do not resend under a new idempotency key.

- WP1 protocol version: **1.0**
- Daemon-local phone API version: **1**

This pattern starts from an uncertain `submit-ai` result. The request may or may
not have reached the daemon. The correct next action is **reconciliation**, not
resending the action with a new operation id or a new idempotency key.

## Exact commands

Submit once and preserve the identity:

```sh
IDEMPOTENCY_KEY="op-${RUN_ID}-step-1"

mgo phase1 submit-ai \
  --api-version 1 \
  --operation-id "$IDEMPOTENCY_KEY" \
  --device-id "$DEVICE_ID" \
  --authority-scope "{\"target_lineage_id\":\"$TARGET_LINEAGE_ID\",\"target_id\":\"$DEVICE_ID\",\"target_kind\":\"connected_phone\",\"deployment_mode\":\"mobile_embedded\",\"control_direction\":\"connected_phone\",\"device_id\":\"$DEVICE_ID\"}" \
  --target-id "$DEVICE_ID" \
  --session-id "$SESSION_ID" \
  --claim-id "$CLAIM_ID" \
  --claim-epoch "$CLAIM_EPOCH" \
  --fence-epoch "$FENCE_EPOCH" \
  --actor "{\"actor_class\":\"ai_or_untrusted_same_user\",\"actor_id\":\"$ACTOR_ID\",\"harness\":{\"name\":\"$HARNESS_NAME\",\"run_id\":\"$RUN_ID\"}}" \
  --action '{"action":"tap","params":{"x":120,"y":240}}' \
  --preconditions '[{"predicate":{"predicate":"target_available"}}]' \
  --postconditions '[{"predicate":{"predicate":"surface_focused","surface_id":"surface-abc"}}]' \
  --held-inputs '[]' \
  --deadline '{"clock_id":"daemon-monotonic","millis":5000}' \
  --timeout-ms 3000 \
  --idempotency-key "$IDEMPOTENCY_KEY" \
  --request-id "$IDEMPOTENCY_KEY" \
  --correlation-id "$IDEMPOTENCY_KEY"
```

If `delivery` is `unknown`, do **not** call `dispatch-next`, do not create a new
idempotency key, and do not resubmit the same tap. Instead:

```sh
mgo phase1 audit-summary \
  --version 1.0 \
  --actor "{\"actor_id\":\"$ACTOR_ID\",\"actor_class\":\"ai_or_untrusted_same_user\",\"harness\":{\"name\":\"$HARNESS_NAME\",\"run_id\":\"$RUN_ID\"}}" \
  --operation-id "$IDEMPOTENCY_KEY" \
  --limit 20

mgo phase1 session --version 1.0 --device-id "$DEVICE_ID"

mgo phase1 observe-ui-tree \
  --version 1.0 \
  --device-id "$DEVICE_ID" \
  --session-id "$SESSION_ID" \
  --cache-policy '{"maximum_ttl_ms":5000,"maximum_snapshots":2,"persist_node_text":false}'
```

Only a subsequent `submit-ai` call that explicitly reuses the **same**
idempotency key and the **same** operation id is permitted, and only when the
daemon operator's reconciliation procedure says to ask the daemon idempotency
boundary for the existing result. That is reconciliation with the daemon's
state, not a fresh action. Never use a new key to "see whether it works".

## Expected JSON shape

The uncertain result looks like this and exits `1`:

```json
{
  "surface": "cli",
  "command": "submit-ai",
  "api_version": "1",
  "request_id": "op-run-1-step-1",
  "correlation_id": "op-run-1-step-1",
  "delivery": "unknown",
  "outcome": null,
  "error": {
    "code": "outcome_unknown",
    "retryable": false,
    "message": "The side-effect outcome cannot be proven.",
    "detail": "..."
  },
  "reconciliation_hint": "Outcome is unknown. Do not retry blindly; reconcile by idempotency key or operation id and read the audit summary before issuing a new request."
}
```

The audit result has `delivery: "response_received"` and the daemon's redacted
summary in `outcome`.

## Error-handling rule

1. `unknown` → exit `1`. Stop action. Preserve the idempotency key and operation
   id. Audit and observe only.
2. `not_sent` → exit `6`. No request was sent. Retry is permitted only while
   authority still holds and with the same idempotency key.
3. `response_received` + a daemon error → apply the shared exit map. A daemon
   denial is a decision, not permission to reinterpret or retry.
4. If the audit summary shows a terminal result, use that result. If the fresh
   observation cannot confirm the effect, record the operation as
   **unverified**, not successful.
5. If a held input is involved, clean it up according to the daemon result;
   do not roll it back with a guessed reverse gesture.
