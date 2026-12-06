# Out-of-tree SDK consumer

This is a standalone Cargo workspace that depends on `mgo-sdk` by path. It is
the consumption example the SDK documents and the program that
`tests/integration/sdk_contract.py` builds and runs.

It uses only the SDK's re-exported surface, so it fails to compile if a public
type or method is removed. It performs no device, network, account, or credential
operation: the transport is a deterministic in-process fake.

```sh
cargo run --manifest-path sdk/example-out-of-tree/Cargo.toml
```

A real consumer supplies its own `CommonClient` (the authenticated daemon
transport, an MCP adapter, or its own transport) and calls the same facade:

```rust
use mgo_sdk::{MgoSdk, RequestId, CorrelationId, DeviceId};

let sdk = MgoSdk::new(my_authenticated_transport);
let session = sdk.session(request_id, correlation_id, device_id)?;
```

The SDK creates no claim, session, lease, grant, or fence epoch. It never
synthesises or persists a credential. An unknown delivery is reconciled by
stable operation identity, never retried blindly.
