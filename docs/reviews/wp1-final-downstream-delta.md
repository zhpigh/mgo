# WP1 second-remediation fixes: downstream delta

## Canonical peer seam

Path: `crates/mgo-core/src/peer_ports.rs`.
SHA-256: `dcc9535cd53af293372af17d25a66e3f4c06f9e37d2e1aedf2ef09e6c27666b4`.

## Contract delta

- Target-general results now carry the same full result semantics as the core
  result contract without requiring a phone `DeviceId`: observation evidence,
  independent lease invalidation, error, and optional actual dispatch/finish/
  reconciliation timestamps. Shared validation enforces evidence-backed
  `Confirmed`/`NotObserved`/`Contradicted`, `Confirmed` iff
  `DeliveredVerified`, valid timestamp correlations, and unknown/no-fabricated-
  time rules. Target responses and events invoke this same validator.
- `DeliveryUncertain + WasDispatched::True` is valid and distinguishes proven
  adapter dispatch from uncertain target-backend delivery; vectors and core
  tests cover the combination.
- Durable activation authorization records source-ledger transition `issued_at`.
  Core and peer commit validation reject earlier receipt activation times. The
  wire-visible receipt and request timestamps explicitly use that transition
  clock domain; unsynchronized peer wall clocks are not evidence of causal
  order. Negative backdated-receipt tests and exact lost-ack retry coverage were
  added.
- Remote lease renewal evidence cannot predate lease issuance. Activation status
  replies enforce a closed status/recovery/receipt table. Emergency-only fences
  require both policy and capability authorization; normal fencing remains a
  distinct session-bound advancing-epoch path.
- Accepted §5.13 single-ledger ownership, retained-key-only destination active
  phase, incomplete-alias handling, stable lineage across target IDs, and
  receipt-based lost-ack recovery remain preserved.

## Validation and downstream status

WP1 formatting, 116 workspace tests, strict Clippy, all 18 Phase 1 vectors, and
byte-identical deterministic regeneration passed. Raw logs plus command/exit
metadata are under `reports/raw/wp1-second-remediation-fixes-*-20261206.*`.

The WP2 checker failed with exit 1 on its own
`typed.discover_targets.request_limit.100` row because its checker permits only
`{0, 1, 1024, 1025}`. WP2 was not edited. This is not reported as a WP1 vector
failure. Independent review, coordinator architecture disposition, and the
WP2-side repair remain outstanding. No freeze or device capability is claimed;
item 87 remains in progress.
