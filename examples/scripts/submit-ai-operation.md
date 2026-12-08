# Pattern: submit one admitted AI operation

> **Phase 1 servability.** `submit-ai` and `dispatch-next` are served over
> `mgo-daemon --backend phone`. `observe-ui-tree` and `audit-summary` below have
> **no endpoint** and fail closed with `unsupported_capability` and the reason
> `no WP1 endpoint is served`.

- WP1 protocol version: **1.0**
- Daemon-local phone API version: **2**
- Transport: `MGO_PHONE_API_ADDR` (operator-configured)

## Preconditions

- A claim is already open for the target (`claim-open` succeeded).
- The caller holds authority for that claim.
- The idempotency key below is stable for exactly one logical operation.

## Exact commands

```sh
IDEMPOTENCY_KEY="op-${RUN_ID}-step-1"

mgo phase1 submit-ai \
  --api-version 2 \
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

Only after an admitted outcome:

```sh
mgo phase1 dispatch-next --api-version 2
```

Then confirm the effect and audit:

```sh
mgo phase1 observe-ui-tree \
  --version 1.0 \
  --device-id "$DEVICE_ID" \
  --session-id "$SESSION_ID" \
  --cache-policy '{"maximum_ttl_ms":5000,"maximum_snapshots":2,"persist_node_text":false}'

mgo phase1 audit-summary \
  --version 1.0 \
  --actor "{\"actor_id\":\"$ACTOR_ID\",\"actor_class\":\"ai_or_untrusted_same_user\",\"harness\":{\"name\":\"$HARNESS_NAME\",\"run_id\":\"$RUN_ID\"}}" \
  --operation-id "$IDEMPOTENCY_KEY" \
  --limit 20
```

## Expected JSON shape

Every command prints one object of this shape:

```json
{
  "surface": "cli",
  "command": "submit-ai",
  "api_version": "2",
  "request_id": "op-run-1-step-1",
  "correlation_id": "op-run-1-step-1",
  "delivery": "response_received",
  "outcome": { "outcome": "ai_admission", "admission": {} },
  "error": null
}
```

`outcome.outcome` is the daemon's tag: `ai_admission` for `submit-ai`,
`dispatched` for `dispatch-next`. `outcome` is `null` and `error` is populated
when the call fails.

## Error-handling rule

| Situation | Exit | Rule |
|---|---|---|
| Admission denied or refused | `2` / `4` | Stop. Do not substitute a different action under the same operation id. |
| Version mismatch | `5` | Terminal. |
| `delivery: "not_sent"` | `6` | Nothing was sent. Retry only while authority still holds, reusing the **same** idempotency key. |
| `delivery: "unknown"` | `1` | **Never retry blindly.** Keep `$IDEMPOTENCY_KEY`, read the audit summary, and reconcile through the daemon. |
| Effect not visible in a fresh tree | `1` or a non-admitted outcome | Treat the operation as unverified. Do not resend the tap. |

The idempotency key is the caller's stable identity for one logical operation.
The daemon enforces it; the CLI keeps no idempotency map of its own.
