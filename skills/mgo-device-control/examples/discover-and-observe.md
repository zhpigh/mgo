# Discover, claim, and observe

> **Phase 1 servability.** This source drop serves only the eight closed phone
> routes over `mgo-daemon --backend phone` (loopback only). The `negotiate`,
> `discover`, `session` and `observe-ui-tree` steps below have **no endpoint**;
> each fails closed with `unsupported_capability` and the reason
> `no WP1 endpoint is served`. Only `capabilities` and `claim-open` from this
> example are served today; the rest documents the frozen WP1 intent.

Version-matched example for the additive Phase 1 surface.

- WP1 protocol version: **1.0**
- Daemon-local phone API version: **1**
- Transport address: supplied by the operator through `MGO_PHONE_API_ADDR`

Every command below prints exactly one JSON object on stdout and returns a
process exit code. The JSON always contains `request_id`.

## Expected result shape

Every command returns the same envelope:

```json
{
  "surface": "cli",
  "command": "discover",
  "api_version": "1.0",
  "request_id": "req-...",
  "correlation_id": "req-...",
  "delivery": "response_received",
  "outcome": { "...": "daemon-owned payload" },
  "error": null
}
```

On failure `outcome` is `null` and `error` is populated:

```json
{
  "surface": "cli",
  "command": "discover",
  "api_version": "1.0",
  "request_id": "req-...",
  "correlation_id": "req-...",
  "delivery": "not_sent",
  "outcome": null,
  "error": {
    "code": "invalid_request",
    "retryable": false,
    "message": "The request does not satisfy the closed wire schema.",
    "detail": "..."
  }
}
```

`delivery` is one of `response_received`, `not_sent`, or `unknown`.

## Step 1 — capabilities (no transport required)

```sh
mgo phase1 capabilities
```

This never touches the network. Read `outcome.protocol_version`,
`outcome.phone_api_version`, and the platform rows before continuing. If the
target platform row is blocked or not real-device verified, say so in the
workflow record instead of claiming device capability.

## Step 2 — negotiate

```sh
mgo phase1 negotiate \
  --version 1.0 \
  --client-version 1.0 \
  --client-window '{"min":{"major":1,"minor":0},"max":{"major":1,"minor":0}}'
```

- `--version` is the envelope version and is **required**.
- `--client-version` and `--client-window` are the frozen negotiation DTO.
- A version failure is terminal: exit code `5`. Do not downgrade and do not
  retry with a different version without an operator decision.

## Step 3 — discover targets

```sh
mgo phase1 discover \
  --version 1.0 \
  --actor '{"actor_id":"actor-run-42","actor_class":"ai_or_untrusted_same_user","harness":{"name":"example-harness","run_id":"run-42"}}' \
  --include-unavailable false \
  --limit 20
```

Discovery grants no authority. It only reports what the daemon says the caller
may observe.

## Step 4 — claim the target

```sh
mgo phase1 claim-open \
  --api-version 1 \
  --device-id device-abc \
  --session-id session-abc \
  --claim-id claim-abc \
  --actor-id actor-run-42 \
  --daemon-instance-id daemon-1 \
  --os-user-id os-user-1 \
  --os-session-id os-session-1 \
  --transport-generation 1 \
  --fence-epoch 1 \
  --session-generation 1 \
  --capability-revision 1 \
  --backend-exclusivity '{"evidence_id":"evidence-1","kind":"mock_contract","source":"example-harness","source_version":"0.1.0","observed_at_ms":1700000000000,"hash":"0000000000000000000000000000000000000000000000000000000000000000","interpretation":"deterministic mock backend, not a real device"}'
```

The claim fields come from the operator or the daemon, not from a guess. The
surface sends them unchanged; the daemon owns claim, lease, and fence state.
`backend_exclusivity` is an evidence reference: the daemon checks the hash and
rejects an observation timestamp that is ahead of its own clock. The surface
never fabricates a timestamp and never re-derives one from the caller's
wall clock.

If `claim-open` returns exit code `4`, the actor or the claim was not
authorized. Stop; do not retry with different identity values.

## Step 5 — read the session

```sh
mgo phase1 session --version 1.0 --device-id device-abc
```

`session` accepts exactly two fields: `version` and `device_id`. Anything else
is an invalid request (exit code `2`) before any I/O happens.

## Step 6 — observe the UI tree

```sh
mgo phase1 observe-ui-tree \
  --version 1.0 \
  --device-id device-abc \
  --session-id session-abc \
  --cache-policy '{"maximum_ttl_ms":5000,"maximum_snapshots":2,"persist_node_text":false}'
```

`persist_node_text` must be `false`. The daemon owns the snapshot cache; the
surface never keeps one.

Observation never grants authority and never proves that an action took
effect. Use it to build a fresh `ui_reference` (device id, session id, tree id,
revision, node id, expiry) when an action needs to address a specific node.

## Error-handling rules for this sequence

| Exit code | Meaning | Rule |
|---|---|---|
| `0` | The daemon replied | Continue with the next step. |
| `2` | Invalid request | Fix the named parameters. Do not resend the same call. |
| `4` | Permission or human authority denied | Stop. Do not retry with another identity. |
| `5` | Protocol version mismatch | Terminal. Ask for an operator decision. |
| `6` | Backend or broker unavailable | The daemon did not answer. Check the configured transport; the request may not have been sent (`delivery: "not_sent"`). |
| `1` | Any other failure, including `delivery: "unknown"` | The outcome is uncertain. See the unknown-outcome rule below. |

### Unknown-outcome rule

If `delivery` is `unknown`, the request may or may not have reached the daemon.
**Do not resend it.** Keep the same `request_id`, read the audit summary for
the actor, and reconcile with the daemon before issuing anything new. The
command already exits `1` and includes a `reconciliation_hint` for this case.
