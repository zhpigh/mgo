# Recover after a daemon restart

> **Phase 1 servability.** `recover` is served by `mgo-daemon --backend phone`
> on a loopback address. `audit-summary`, used in step 1 to rule out an
> uncertain action, has **no endpoint** here and fails closed with
> `unsupported_capability` and the reason `no WP1 endpoint is served`; keep an
> uncertain action unknown rather than substituting another tool.

WP1 protocol **1.0**, daemon-local phone API **version 2**. Suppose a mock
session was fenced, the daemon restarted, and the operator has authorized
recovery on the configured transport. Keep AI submissions and dispatch stopped.

## 1 — Rule out an uncertain action

If the last action has `delivery: "unknown"` (CLI exit `1`), do **not** run the
recovery command below to find out whether it ran. Keep the original idempotency
key and operation id. Read `mgo_phase1_audit_summary` / `mgo phase1 audit-summary`
for that actor and operation id, and reconcile against the daemon's record for
the same key. A missing audit entry is not proof that nothing happened. If the
result remains uncertain, leave it unknown and ask the operator; do not issue
a new key, replay the action, or dispatch it.

## 2 — Request daemon recovery once

For the restarted runtime, choose **one** surface. Call `mgo_phase1_recover`
with `{"api_version":"2"}`, or use the CLI:

```sh
mgo phase1 recover --api-version 2
```

The request has no device selector or action idempotency key. It asks the
daemon to clean up old authority, not to reset the caller's local state. An
expected CLI success envelope (synthetic ids, exit `0`) is:

```json
{
  "surface": "cli",
  "command": "recover",
  "api_version": "2",
  "request_id": "req-example-1",
  "correlation_id": "req-example-1",
  "delivery": "response_received",
  "outcome": {"outcome": "recovered"},
  "error": null
}
```

## 3 — Check authority before resuming

`recovered` means the daemon completed recovery and the old session is gone.
It is not a new claim, a human grant, a rollback, or an action result. Only if
further work is authorized, [open a fresh claim and read the new session](discover-and-observe.md).
Never reuse the fenced claim, grant, or queued action.

If recovery is refused or unavailable, stay stopped. If **recovery itself**
has `delivery: "unknown"`, keep its request and correlation ids, follow the
`reconciliation_hint`, and have the operator check daemon state and audit
before any further mutation. Do not repeat recovery or substitute an action's
idempotency key for proof that recovery completed.
