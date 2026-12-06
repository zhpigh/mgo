# mgo-sdk (external SDK/API, Phase 1)

`mgo-sdk` is the fifth mgo Harness exposure surface, alongside MCP, CLI, Skill
and custom scripts. It is a versioned presentation mapping over
[`mgo-harness`](../../crates/mgo-harness), which maps the frozen WP1 protocol.
It owns no authority.

## Public surface

* `MgoSdk<C: CommonClient>` — one facade over a caller-supplied authenticated
  transport.
* `SDK_API_VERSION` (`1.0`) — semantic version of the public API.
* `VERSIONING_POLICY` — the stability rule (below).
* `Operation::ALL` — the twelve-operation vocabulary shared with every other
  surface: discover, negotiate, session, lease, observe, act, confirm effect,
  takeover, fence, release, audit, recover.
* Re-exported frozen WP1 request/response types and identity types.
* `SdkError` — the protocol taxonomy plus retryability and delivery
  disposition, and nothing else.
* `confirm_effect` — reads the `OperationOutcome` an authoritative operation
  result reports. It returns `None` when there is no result, so a transport
  success is never mistaken for a confirmed effect.

## Versioning policy

* The major version of `SDK_API_VERSION` tracks the frozen WP1 protocol major.
* Within a major, additive methods and additive re-exports are minor releases.
  Removing or changing the meaning of an existing method, type, or error field
  is a major release.
* An unknown delivery is never a success and never becomes retryable through a
  minor release.
* `mgo-sdk` is not published to a registry in this phase. A consumer pins a path
  or git dependency at the commit it audited. `Cargo.toml` carries
  `[package.metadata.mgo]` with the API version and policy.

## Rules the SDK obeys

The SDK is a presentation mapping, not an authority:

* It creates no claim, session, lease, grant, idempotency key, or fence epoch.
* It synthesises and persists no credential.
* Stable errors expose only the protocol taxonomy. They never include action
  text, credentials, raw device identifiers, or backend diagnostics.
* Unknown delivery is reconciled by stable operation identity, not retried.
* Cancellation is a request, not a rollback. Held-input cleanup is issued
  through supported runtime actions and verified; the SDK cannot imply cleanup
  when the backend lacks support.
* Effect confirmation is read from the authoritative result, never inferred
  from transport success.

## Consumption example

The committed example at [`../example-out-of-tree`](../example-out-of-tree) is a
standalone Cargo workspace that depends on this package by path:

```sh
cargo run --manifest-path sdk/example-out-of-tree/Cargo.toml
```

`tests/integration/sdk_contract.py` builds and runs it. Because it uses only the
re-exported surface, removing or renaming a public item breaks that out-of-tree
program, not just this crate's own tests.

A real consumer supplies its own `CommonClient`:

```rust
use mgo_sdk::{CorrelationId, DeviceId, MgoSdk, RequestId};

let sdk = MgoSdk::new(my_authenticated_transport);
let response = sdk.session(
    RequestId::new("request-1")?,
    CorrelationId::new("correlation-1")?,
    DeviceId::new("device-1")?,
)?;
```

## Status

Implemented, compile-proved and deterministically tested against a fake
transport. No real daemon, device, credential, or account was contacted. See
`docs/reports/phase1-mobile-native-and-sdk-2026-12-06.md`.
