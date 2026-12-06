# Out-of-tree SDK desktop-socket consumer

This is a standalone Cargo workspace that depends on `mgo-sdk` by path and
drives the SDK's `desktop()` path over a real TCP socket to a live
`mgo-daemon --backend desktop` listener.

It uses only the SDK's re-exported surface, so it fails to compile if a public
type or method is removed. It is a driver, not a contract: it reads a JSON array
of calls from stdin and prints one JSON result per call, and
`tests/integration/sdk_desktop_socket_contract.py` starts the daemon, runs this
program in a temporary directory outside the repository, and asserts the
results.

```sh
MGO_DESKTOP_API_ADDR=127.0.0.1:8790 \
  cargo run --manifest-path sdk/example-desktop-socket/Cargo.toml
```

No device, credential, account, or external network service is used. The daemon
lane runs the mock desktop backend with the in-memory store. The transport is
the SDK's re-exported `DesktopTcpTransport`: the non-production,
unauthenticated JSON-lines framing adapter, loopback-only, with no caller
authentication and no persistent store. This is not a production desktop
transport and no real desktop session is observed.
