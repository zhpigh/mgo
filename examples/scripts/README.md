# CLI script patterns

Small, source-only patterns for the additive `mgo phase1` CLI. Each pattern
uses WP1 protocol **1.0** and daemon-local phone API **version 1**, and every
mutating operation carries a caller-owned **idempotency key**.

These examples do not ship a production transport, listener, caller
authentication, persistent store, or real-device verification. An operator
must configure `MGO_PHONE_API_ADDR` to an explicitly authorized daemon
transport before invoking any command that performs I/O.

## Patterns

- `submit-ai-operation.md` — one admitted AI action, dispatch, confirmation,
  and audit.
- `submit-human-operation.md` — one action under a runtime-issued human grant,
  then release of that grant. In this lane there is no phone human credential
  provider, so a takeover that reaches credential verification is refused with
  `broker_unavailable` (earlier prerequisite failures are refused with their
  own codes), no grant is issued, and the pattern's success path is unreachable.
- `unknown-outcome-reconciliation.md` — preserve an idempotency key and
  reconcile an uncertain outcome instead of retrying blindly.

## Common conventions

- Every command prints exactly one JSON object on stdout, always with
  `request_id`.
- Exit codes: `0` success, `2` invalid request, `4` permission/human authority,
  `5` protocol version, `6` backend/broker unavailable, `1` any other failure
  including uncertain delivery.
- `delivery: "unknown"` is never permission to retry. Preserve the idempotency
  key and operation id, read the audit summary, and reconcile through the
  daemon.
- Credentials, tokens, pairing material, and real message bodies are never
  embedded. Runtime-issued credentials are passed in memory only.
