# Architecture

```text
CLI / MCP-style stdio JSON-lines protocol / desktop prototype
                         │ loopback TCP or stdin/stdout
                  Phone Control Daemon
             Lease + fencing + serialized actions
                         │ backend trait
                Mock backend / Android probe
```

The current daemon serves JSON-lines on IPv4 loopback only; it accepts an optional `--stdio` mode for harness framing. The protocol is JSON tagged requests (`list_devices`, `acquire_lease`, `release_lease`, `take_over`, `execute`, `get_status`). Actions use `{"action":"tap","params":{"x":10,"y":20}}`; swipe uses `{"action":"swipe","params":{"x1":0,"y1":0,"x2":1,"y2":1}}`, and text uses `{"action":"input_text","params":{"text":"..."}}`. The current lease and action executor are in-process prototypes, not production hard real-time cancellation. Backend interface has timeout and cancellation hooks; cancellation cannot interrupt a backend that ignores its contract. The mock backend only logs action type/redacted values. Android backend probes tool presence and attached device IDs; no injection.

Desktop prototype is a browser page and not connected to real video; its fetch interface is illustrative, as the daemon currently speaks newline-delimited TCP rather than HTTP. It performs no host input automation.

MCP compatibility is currently limited to stdio-friendly JSON-lines rather than the full MCP handshake/tool schema; use only for protocol iteration.
