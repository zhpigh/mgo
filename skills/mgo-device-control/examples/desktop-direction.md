# Desktop direction (Direction A)

WP1 protocol **1.0**, daemon-local desktop API **version 1**. This is a
**separate direction** from the phone workflow. It has its own daemon backend,
its own loopback listener, its own request envelope, and its own
`mgo_desktop_*` tool namespace. Never mix a desktop request with a phone
request, and never fall back from one direction to the other.

The daemon must be started explicitly for this direction:

```sh
mgo-daemon --backend desktop --desktop-platform macos --desktop-mode mock --desktop-store memory --desktop-api 127.0.0.1:8790
```

- `--desktop-platform` defaults to the host OS; `--desktop-mode` defaults to
  `mock`; `--desktop-store` defaults to `memory`; `--desktop-api` defaults to
  `127.0.0.1:8790`.
- The desktop backend starts **no phone controller**. `--stdio`, `--http`, a
  positional phone address, `--adb-path`, and the mock phone options are
  rejected with `--backend desktop`.
- The desktop API listener must be a numeric loopback address.

The harness reaches it with `mgo-mcp --desktop` or `mgo desktop <command>`.
The client transport address is `MGO_DESKTOP_API_ADDR` and must be loopback.
Without it, calls fail closed with `backend_disconnected` and `not_sent`.

## 1 — Read the capability matrix first

```sh
mgo desktop capabilities --api-version 1
```

The `capabilities` outcome describes the bound host. It always states, at
runtime, that:

- the authority store is **in-memory and non-durable**, so a daemon restart
  loses claim, lease, fence, and idempotency state;
- there is **no desktop human credential** in Phase 1 and
  `human_takeover_over_api` is `false`;
- accessibility-tree observation is **not implemented** and `ui_reference`
  actions are refused with `unsupported_capability`;
- screen capture is **not implemented** and no frame or free-text content is
  persisted;
- connected-computer (Direction D) authority is not reachable.

A successful `connect` does not change any of those limitations. Do not infer
desktop takeover, durable persistence, accessibility observation, or capture
from a connected session.

## 2 — Connect, activate, and lease

Desktop scope is lineage/target/app. It has **no `device_id`** and no direction
selector; those fields are rejected before any I/O.

```sh
mgo desktop connect --api-version 1 --binding '{"authority_scope":{"target_lineage_id":"lineage-1","target_id":"target-1","app_id":"app-1"},"session_id":"desktop-session-1","daemon_boot_id":"boot-1","daemon_instance_id":"daemon-1","backend_instance_id":"backend-1","transport_generation":1}' --claim-id claim-1 --actor-id actor-1 --allowed-actions '["observe","act","emergency_fence"]' --capability-evidence-hash 0000000000000000000000000000000000000000000000000000000000000000 --backend-exclusivity '{"evidence_id":"evidence-1","kind":"mock_contract","source":"deterministic-test","source_version":"1","observed_at_ms":1000,"hash":"0000000000000000000000000000000000000000000000000000000000000000","interpretation":"mock backend, not a real device"}' --requested-claim-ttl-ms 30000
```

```sh
mgo desktop activate --api-version 1 --binding '{"authority_scope":{"target_lineage_id":"lineage-1","target_id":"target-1","app_id":"app-1"},"session_id":"desktop-session-1","daemon_boot_id":"boot-1","daemon_instance_id":"daemon-1","backend_instance_id":"backend-1","transport_generation":1}' --claim-id claim-1 --claim-epoch 1 --fence-epoch 1
```

```sh
mgo desktop lease --api-version 1 --binding '{"authority_scope":{"target_lineage_id":"lineage-1","target_id":"target-1","app_id":"app-1"},"session_id":"desktop-session-1","daemon_boot_id":"boot-1","daemon_instance_id":"daemon-1","backend_instance_id":"backend-1","transport_generation":1}' --claim-id claim-1 --claim-epoch 1 --fence-epoch 1 --operation '{"operation":"issue","lease_id":"lease-1","ttl_ms":10000,"allowed_actions":["observe","act"]}'
```

Keep the returned session generation, claim epoch, and fence epoch only for
this authorized workflow. The daemon's `DesktopAuthorityRuntime` is the sole
authority; the MCP and CLI surfaces keep no claim, session, lease, fence,
idempotency, audit, or human state.

## 3 — Submit one desktop action

Desktop screen coordinates are valid **only on this direction**. They are
never sent to the phone direction.

```sh
mgo desktop submit --api-version 1 --binding '{"authority_scope":{"target_lineage_id":"lineage-1","target_id":"target-1","app_id":"app-1"},"session_id":"desktop-session-1","daemon_boot_id":"boot-1","daemon_instance_id":"daemon-1","backend_instance_id":"backend-1","transport_generation":1}' --session-generation 1 --claim-id claim-1 --claim-epoch 1 --fence-epoch 1 --actor '{"actor_id":"actor-1"}' --action '{"action":"tap","x":120,"y":340}' --operation-id 00000000-0000-4000-8000-000000000002 --idempotency-key key-1
```

The daemon derives the target-action envelope and its hashes, stamps the
authority scope, and owns the idempotency key scope. A caller-supplied clock,
`device_id`, or `destination_epoch` is rejected with `invalid_request` and
`not_sent` before any transport I/O.

A `submitted` outcome reports a disposition: `dispatched`,
`duplicate_in_progress`, or `duplicate_terminal`. It is not proof of the
intended screen effect. Confirm with a fresh capability/status read or the
host's own observation, where available.

## 4 — Fence only with emergency_fence

```sh
mgo desktop fence --api-version 1 --binding '{"authority_scope":{"target_lineage_id":"lineage-1","target_id":"target-1","app_id":"app-1"},"session_id":"desktop-session-1","daemon_boot_id":"boot-1","daemon_instance_id":"daemon-1","backend_instance_id":"backend-1","transport_generation":1}' --expected-fence-epoch 1 --next-fence-epoch 2 --trigger emergency_fence
```

Only `trigger=emergency_fence` is accepted. Every other trigger (including
`human_takeover`) is refused **per trigger** with `permission_denied` and the
stable reason `desktop_fence_trigger_<trigger>_not_available`. The refusal is
recorded in the API's separate refusal log, not as an authority audit fence
event. Do not retry a refused trigger with another trigger name.

## 5 — Human takeover is always refused here

```sh
mgo desktop human-takeover --api-version 1
```

Phase 1 has no desktop human credential. This route exists so a caller gets an
**explicit, distinguishable** refusal, not a generic malformed-request error:

- code: `human_action_not_authorized`
- reason: `desktop_human_takeover_not_available`
- `retryable: false`

Do not retry it, do not treat it as transient, and do not send a credential.
Desktop human takeover is an OS-level operation outside this API and is not
implemented in Phase 1.

## 6 — Status, audit, release, recover

```sh
mgo desktop status --api-version 1
mgo desktop audit-summary --api-version 1 --actor-id actor-1 --limit 100
mgo desktop release --api-version 1 --binding '{"authority_scope":{"target_lineage_id":"lineage-1","target_id":"target-1","app_id":"app-1"},"session_id":"desktop-session-1","daemon_boot_id":"boot-1","daemon_instance_id":"daemon-1","backend_instance_id":"backend-1","transport_generation":1}'
mgo desktop recover --api-version 1
```

`audit-summary` returns the actor's redacted authority records and the API's
refusal records. A refusal record carries the route, request/correlation ids,
a stable reason, and a timestamp; it never carries an actor, credential, or
action text.

`recover` asks the daemon to clean up old desktop authority after a restart.
It is a daemon authority transition, not a local reset. Because the store is
in-memory and non-durable, a restart has already lost the old claim, lease,
fence, and idempotency state; obtain a fresh claim before acting.

## What this surface cannot reach

- **Phone targets.** No phone route, `device_id`, or phone envelope is accepted
  by the desktop dispatcher, and there is no fallback in either direction.
- **Desktop human takeover.** Refused explicitly, as above.
- **Accessibility-tree observation and `ui_reference`.** Not implemented;
  `ui_reference` is refused with `unsupported_capability`.
- **Screen capture.** Not implemented; no frame or free-text content is
  persisted.
- **Connected-computer (Direction D) authority.**
- **Durable authority.** The Phase 1 store is in-memory; restart loses state.
