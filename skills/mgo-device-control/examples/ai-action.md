# Submit one AI action, dispatch, confirm, and audit

> **Phase 1 servability.** `submit-ai` and `dispatch-next` below are served by
> `mgo-daemon --backend phone` on a loopback address. The `observe-ui-tree` and
> `audit-summary` steps have **no endpoint** here and fail closed with
> `unsupported_capability` and the reason `no WP1 endpoint is served`; do not
> rely on them for effect confirmation or audit in this source drop.

Version-matched example for WP1 protocol **1.0** and phone API **version 1**.
Use this only after the discovery/claim/observation sequence in
`discover-and-observe.md` has succeeded and the daemon has admitted a claim for
the caller.

## 1 — Submit for admission

The idempotency key is caller-owned, stable for one logical operation, and
never derived from a wall-clock timestamp. Reusing the same key for the same
operation lets the daemon return the existing terminal result instead of
creating a duplicate. The surface keeps no idempotency map of its own.

```sh
mgo phase1 submit-ai \
  --api-version 1 \
  --operation-id op-run-42-step-1 \
  --device-id device-abc \
  --authority-scope '{"target_lineage_id":"lineage-1","target_id":"device-abc","target_kind":"connected_phone","deployment_mode":"mobile_embedded","control_direction":"connected_phone","device_id":"device-abc"}' \
  --target-id device-abc \
  --surface-id surface-abc \
  --session-id session-abc \
  --claim-id claim-abc \
  --claim-epoch 1 \
  --fence-epoch 1 \
  --actor '{"actor_class":"ai_or_untrusted_same_user","actor_id":"actor-run-42","harness":{"name":"example-harness","run_id":"run-42"}}' \
  --action '{"action":"tap","params":{"x":120,"y":240}}' \
  --preconditions '[{"predicate":{"predicate":"target_available"}}]' \
  --wait-predicate '{"predicate":{"predicate":"target_available"},"timeout_ms":2000,"poll_interval_ms":100,"on_timeout":"preserve_unknown_if_dispatched"}' \
  --postconditions '[{"predicate":{"predicate":"surface_focused","surface_id":"surface-abc"}}]' \
  --held-inputs '[]' \
  --deadline '{"clock_id":"daemon-monotonic","millis":5000}' \
  --timeout-ms 3000 \
  --idempotency-key op-run-42-step-1 \
  --request-id op-run-42-step-1 \
  --correlation-id op-run-42-step-1
```

The DTO's `request_id` and `correlation_id` are adopted as the surface request
identity when `--mgo-request-id` / `--mgo-correlation-id` are omitted. If the
caller supplies both surface metadata and DTO ids, they must agree exactly; a
mismatch is an invalid request (exit code `2`) before any I/O.

The deadline is a daemon monotonic deadline, not a caller wall-clock value.
Credential time windows, where applicable, are validated by the daemon against
its own clock.

### Expected JSON shape

The envelope is the same as in `discover-and-observe.md`. The phone outcome is
tagged by the daemon:

```json
{
  "surface": "cli",
  "command": "submit-ai",
  "api_version": "1",
  "request_id": "op-run-42-step-1",
  "correlation_id": "op-run-42-step-1",
  "delivery": "response_received",
  "outcome": {
    "outcome": "ai_admission",
    "admission": { "...": "daemon admission decision" }
  },
  "error": null
}
```

Only an admitted decision permits the next step. If admission is denied, stop.
Do not turn a denied action into a different action under the same operation
id.

## 2 — Dispatch the admitted operation

```sh
mgo phase1 dispatch-next --api-version 1
```

This is the only dispatch entry point. Never dispatch an operation that was not
admitted by the daemon.

```json
{
  "surface": "cli",
  "command": "dispatch-next",
  "api_version": "1",
  "request_id": "req-...",
  "correlation_id": "req-...",
  "delivery": "response_received",
  "outcome": {
    "outcome": "dispatched",
    "result": { "...": "daemon dispatch result" }
  },
  "error": null
}
```

A `response_received` result proves only that the daemon replied. Read the
result status; it is not automatically proof of the intended UI effect.

## 3 — Confirm effect with a fresh observation

```sh
mgo phase1 observe-ui-tree \
  --version 1.0 \
  --device-id device-abc \
  --session-id session-abc \
  --cache-policy '{"maximum_ttl_ms":5000,"maximum_snapshots":2,"persist_node_text":false}'
```

Check the postcondition against a fresh tree. If the effect cannot be confirmed,
the operation is **unverified**, not successful. Do not resend the tap.

## 4 — Read the daemon-owned audit summary

```sh
mgo phase1 audit-summary \
  --version 1.0 \
  --actor '{"actor_id":"actor-run-42","actor_class":"ai_or_untrusted_same_user","harness":{"name":"example-harness","run_id":"run-42"}}' \
  --operation-id op-run-42-step-1 \
  --limit 20
```

```json
{
  "surface": "cli",
  "command": "audit-summary",
  "api_version": "1.0",
  "request_id": "req-...",
  "correlation_id": "req-...",
  "delivery": "response_received",
  "outcome": { "...": "redacted daemon audit summary" },
  "error": null
}
```

Retain only the redacted summary. Do not record action text, credentials,
pairing material, or node text in the workflow record.

## Error-handling rules

- `not_sent` + retryable backend error (exit `6`): no request reached the
  transport. Retry only after checking that the caller still holds authority
  and that the same idempotency key names the same operation.
- `response_received` + `error` (exit `2`, `4`, `5`, or `6` according to the
  shared map): the daemon replied with a decision. Do not reinterpret the
  decision locally.
- `unknown` (exit `1`, with `reconciliation_hint`): the request may have been
  sent. **Never retry blindly.** Preserve the operation id and idempotency
  key, read the audit summary, and reconcile through the daemon before issuing
  a new request. A second `submit-ai` with the same key is reconciliation with
  the daemon's idempotency boundary, not a fresh action; only do this when the
  daemon operator's reconciliation procedure explicitly permits it.
- Held input is cleaned up, not rolled back. If a held key, pointer, gesture,
  modal, or temporary session is uncertain, stop new action and follow the
  daemon cleanup timeout and audit record. Do not guess a reverse gesture.
