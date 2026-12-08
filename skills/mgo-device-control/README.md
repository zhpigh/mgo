# MGO Device Control Skill

Agent Skill source for the additive Phase 1 phone-control and local
desktop-control surfaces.

The daemon now ships a loopback-only phone API listener
(`mgo-daemon --backend phone`, default `127.0.0.1:8791`) that serves the eight
closed phone routes. The five WP1 tools (`negotiate`, `discover`, `session`,
`observe-ui-tree`, `audit-summary`) have **no endpoint** and fail closed with
`unsupported_capability` and the reason `no WP1 endpoint is served`. See
[Tool availability](SKILL.md#tool-availability-phase-1) in `SKILL.md`.

## Version

- WP1 protocol: **1.0**
- Daemon-local phone API: **2**
- Daemon-local desktop API: **1**

## Install / invoke

The package is source-only and is not installed by this change. An operator may
copy `skills/mgo-device-control` into an Agent Skill directory that supports
`SKILL.md` front matter, then invoke the skill by its declared name:
`mgo-device-control`.

The skill uses only:

- the phone MCP tools exposed by `mgo-mcp --phase1`, or the CLI family
  `mgo phase1`; and
- the desktop MCP tools exposed by `mgo-mcp --desktop`, or the CLI family
  `mgo desktop`.

The two directions are separate: separate daemon backends, listeners, request
envelopes, tool namespaces, and transport variables. There is no fallback
between them. The skill never accesses backend adapters directly and never owns
authority state.

## Files

- `SKILL.md` — operational workflow, fail-closed rules, and platform boundaries.
- `examples/discover-and-observe.md` — discovery, negotiation, claim, and
  observation sequence.
- `examples/ai-action.md` — admitted AI action, dispatch, confirmation, and audit.
- `examples/human-takeover-and-fence.md` — takeover, fence, release, and
  held-input cleanup rules without embedding a credential. In this lane the
  phone human routes are served but cannot succeed (there is no phone human
  credential provider); the example marks their success shapes unreachable.
- [`examples/desktop-direction.md`](examples/desktop-direction.md) — the
  separate desktop direction: capability limitations, connect/activate/lease,
  desktop-coordinate submit, emergency-only fence, and explicit takeover refusal.
- [`examples/recover.md`](examples/recover.md) — recover daemon authority after
  a restart; reconcile an uncertain action separately.
- `../../examples/scripts/` — small CLI patterns with stable JSON and
  unknown-outcome handling.

## Important limitations

This package ships a **loopback-only, deterministic** phone API listener. It
does **not** ship caller authentication, a persistent authority store, real
device operations, or real-device verification. Android ADB support is
implemented but not real-device verified; iOS is platform-blocked; HarmonyOS
has an implemented, deterministically tested `hdc` transport that is not
real-device verified, with pairing, accessibility tree, clipboard and takeover
cancellation platform-blocked. See `docs/device-capabilities.md` for the
per-capability status.

For the desktop direction, the Phase 1 authority store is **in-memory and
non-durable**; there is **no desktop human credential**, so human takeover over
the desktop API is always refused; accessibility-tree observation and screen
capture are **not implemented**; and connected-computer (Direction D) authority
is not reachable. The `capabilities` response states the same limitations at
runtime.
