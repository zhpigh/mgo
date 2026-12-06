# Out-of-tree SDK phone-socket consumer

This is a standalone Cargo workspace that depends on `mgo-sdk` by path and
drives the SDK's `phone()` path over a real TCP socket to a live
`mgo-daemon --backend phone` listener.

It uses only the SDK's re-exported surface, so it fails to compile if a public
type or method is removed. It is a driver, not a contract: it reads a JSON array
of calls from stdin and prints one JSON result per call, and
`tests/integration/sdk_phone_socket_contract.py` starts the daemon, runs this
program in a temporary directory outside the repository, and asserts the
results.

```sh
MGO_PHONE_API_ADDR=127.0.0.1:8791 \
  cargo run --manifest-path sdk/example-phone-socket/Cargo.toml
```

No device, credential, account, or external network service is used. The daemon
lane runs the mock Android backend. The transport is the SDK's re-exported
`TcpTransport`: the non-production, unauthenticated JSON-lines framing adapter.
