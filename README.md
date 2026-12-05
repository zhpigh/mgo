# mgo — Phase 0 prototype

mgo aims to let humans and AI Harnesses share phone control through a local Phone Control Daemon. **This is not a usable phone controller yet.** The current runnable vertical slice is a Rust JSON-lines daemon and mock control core. Android is read-only capability detection only; real device injection, frames, UI tree and production mirror are not implemented. Never let an AI use desktop-window coordinates, host mouse/keyboard automation, or focus-stealing for phone control.

## Current capability

| Level | Meaning | Current result |
|---|---|---|
| L0 | Code path exists | Mock daemon/core and Android tool/device probe |
| L1 | Mock/sandbox tests pass | Lease, fencing, takeover, serialization tests (after `just check`) |
| L2 | Named real device verified | Not reached |
| L3 | Recurrent device regression | Not reached |
| L4 | Released supported product | Not reached |

Android input/mirror/UI tree: not implemented. iPhone and HarmonyOS: experimental/unverified. Latency values in the project plan are targets, not current claims. See [capability matrix](docs/device-capabilities.md), [security](docs/security.md), and [device evidence](evidence/device-probe.md).

## Build and check

Install Rust stable and `just`, then run:

```sh
# Supply a budget derived from actual free space and measured task artifact peak.
MGO_TASK_BUDGET_MIB=<measured-budget> just check
```

Run the mock daemon on loopback:

```sh
cargo run -p mgo-daemon -- 127.0.0.1:8787
```

Send a JSON-lines request with a TCP client, e.g. `{"op":"list_devices"}`. `--stdio` enables stdin/stdout JSON-lines for harness integration. The CLI is an offline request/format prototype and is not yet wired to the running daemon. `apps/mgo-desktop/index.html` is a visual stub only; no device frames are shown and it is not connected to daemon transport yet.

## Safety and limitations

Default only loopback is accepted. No real-device controls are exposed. Tests use mock backends; never input sensitive content. No real account/message/data side effect tests were run. Review exact-head CI and the evidence report before making capability claims.
