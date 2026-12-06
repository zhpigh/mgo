# WP2 deterministic mock/conformance coverage map

All coverage is implemented as visible in-memory mocks under `crates/mgo-conformance/`. No mock calls a real transport, native API, device, credential store, process, network, or external service. JSON vectors carry `mock: true`; Rust fixtures and adapter invocations carry the same boundary marker. The active suite has 976 cases in 15 vector files, pinned to the frozen 174-file WP1 contract snapshot (`3a0a0871fdeaccb96c780c75a5f943b0575af9e543016abe61580977bd848482`).

## Deployment modes, directions, and independent fixtures

| Requirement | Implementation | Vector evidence |
|---|---|---|
| Computer mode, direction A: local desktop apps/windows | `desktop-local-alpha`, `desktop-local-beta`; Host Claim Authority | `01-fixtures`, `02-authority-lifecycle`, `10-isolation-sentinels` |
| Computer mode, direction B: connected phones | `phone-connected-alpha`, `phone-connected-beta`; Host Claim Authority plus WP4b peer endpoint ownership | `01-fixtures`, `02-authority-lifecycle`, `12-remote-lease-fence` |
| Phone mode, direction C: phone-local app surfaces | `phone-local-alpha`, `phone-local-beta`; Phone Resident Authority | `01-fixtures`, `06-human-policy`, `10-isolation-sentinels` |
| Phone mode, direction D: paired computer daemons | `computer-daemon-paired-alpha`, `computer-daemon-paired-beta`; computer daemon is sole desktop authority and WP4b is sole endpoint/session owner | `01-fixtures`, `09-harness-parity`, `12-remote-lease-fence` |
| Cross-target/device/interface isolation | Unique authority, device, session, surface, actor, pairing, queue, and ledger namespaces; admission checks request fixture identity | `10-isolation-sentinels` (20 cases) |

## Authority, session, lease, queue, and failure handling

| Requirement | Implementation | Vector evidence |
|---|---|---|
| Claim race and single winner | Deterministic contender ordering; one winner, one denial | `02-authority-lifecycle` |
| Stale claim/session/fence/surface | Typed state and generation checks before admission | `02-authority-lifecycle`, `04-observation` |
| Lease expiry and safety margin | Inclusive expiry, bounded TTL, 2,000 ms claim safety margin, backend exclusivity check | `02-authority-lifecycle` |
| Pairing replay/revocation/role downgrade | Pairing ID, pinned-key marker, state, and directional role checks | `02-authority-lifecycle` |
| Same-user denial | Ownership never grants human authority | `02-authority-lifecycle`, `06-human-policy` |
| Emergency fence | Fence-only decision; reserved journal admission; never a human grant; proceeds during ledger outage, journals queued removals, and reconciles them without redispatch | `02-authority-lifecycle`, `06-human-policy`, `13-audit-privacy` |
| Queue serialization | Deterministic FIFO `VecDeque`; one dispatch at a time | `02-authority-lifecycle` |
| Ledger outage/corruption | Fail closed for normal mutation; emergency fencing remains available through the reserved journal and leaves a recoverable not-dispatched outcome | `02-authority-lifecycle`, `03-idempotency-retry`, `src/authority.rs` |
| Cancellation/timeout | Separate pre-dispatch terminal and post-dispatch unknown paths | `05-delivery-results` |
| Unknown outcomes | Preserved as unknown with `reconciled_at`; no fabricated `finished_at`; no replay | `03-idempotency-retry`, `05-delivery-results` |

## Idempotency, result taxonomy, delivery, and retry

| Requirement | Implementation | Vector evidence |
|---|---|---|
| Revised durable key | `(authority_scope, target_id, actor_id, idempotency_key)` | `src/authority.rs`, `03-idempotency-retry` |
| Same-key retained result | Lookup precedes fresh authority validation; terminal/in-progress results return without dispatch | `03-idempotency-retry` |
| Restart/handoff/reconnect | Ledger and retained results survive; fresh fence/session/surface required only for new work | `03-idempotency-retry` |
| Historical state/outcome/dispatch taxonomy | Exact WP1 table: 11 states × 6 outcomes × 3 dispatch facts = 198 rows | `03-idempotency-retry` |
| Dispatched work cannot become fenced/not-dispatched | Historical validator rejects the combination | `03-idempotency-retry`, `src/result_table.rs` |
| Effect confirmation independent of delivery | Final WP1 matrix: 7 effects × 5 deliveries × 2 evidence-presence states = 70 rows; confirmed requires verified delivery and observation evidence | `03-idempotency-retry`, `04-observation`, `14-final-contract-semantics` |
| Every retry-table row | Final WP1 matrix: 5 deliveries × 3 key modes × 3 transfer stages × 3 destination states = 135 rows; 15 normative-ready and 120 recovery/incomplete-active rows | `03-idempotency-retry`, `14-final-contract-semantics` |
| Blind replay rejection | Same-key/same-payload never redispatches; after transfer it observes unless delivery is proven `not_delivered`; a new key is admitted only for proven non-delivery in the valid ready state | `03-idempotency-retry`, `05-delivery-results` |
| Held-input cleanup failure | `not_confirmed`/`unsupported`/`unknown` degrade capability and block new mutation | `05-delivery-results`, `13-audit-privacy` |

## Observation, frames, trees, and condition waits

| Requirement | Implementation | Vector evidence |
|---|---|---|
| Frame credits/backpressure | Bounded queue, credit accounting, monotonic credit generations | `04-observation` |
| Newest-frame preference | Oldest queued frame dropped; newest complete frame retained | `04-observation` |
| Exact frame-drop ranges | Count/range validation and ordered non-overlap checks | `04-observation` |
| UI-tree invalidation/stale refs | Exact device/session/tree/revision/node scope plus expiry | `04-observation` |
| Condition waits | Deterministic pending/ready/timeout/cancelled outcomes without sleeping | `04-observation` |
| Effect-confirmation observations | Observer records pending/confirmed/not-observed/contradicted/unknown/unsupported evidence independently of delivery; uncertain delivery never erases confirmed or contradicted effect evidence | `04-observation`, `05-delivery-results` |

## Typed operations, target results, and remote authority

| Requirement | Implementation | Vector evidence |
|---|---|---|
| Typed operation bounds | Request limits 0, 1, 100, 1,024, 1,025; response counts 0, 1, 100, 1,024, 1,025; requests accept 1–1,024 and responses accept 0–1,024 | `14-final-contract-semantics`, `src/final_contract.rs`, `src/harness.rs` (25 rows) |
| Typed discovery and audit summary | `DiscoverTargets`/`Targets` and `GetAuditSummary`/`AuditSummary`; duplicate IDs, invalid scope, invalid audit records, and unknown nested fields fail closed | `14-final-contract-semantics`, `src/final_contract.rs`, `src/harness.rs` |
| Target-general result semantics | Frozen WP1 suite covers target scope, terminal/unknown timestamps, timestamp order, dispatch facts, evidence requirements, verified-delivery equivalence, uncertain delivery, historical compatibility, and independent lease invalidation | `15-target-result-and-remediation` (18 rows; 6 valid, 12 invalid), `src/target_result.rs` |
| Canonical activation result/status contract | Four statuses × nine recovery actions × receipt absent/present, validated as a closed table | `15-target-result-and-remediation` (72 rows), `src/remediated_transfer.rs` |
| Second-remediation behavior | Exact lost-ack receipt reuse, authorization issuance/expiry evidence, peer/core/wire receipt checks, lease renewal, abort proof, target fence policy/capability | `15-target-result-and-remediation` (21 rows), `src/remediated_transfer.rs` |
| Secret-proof handling | `SecretProof` has redacted `Debug`; bytes are exposed only to a runtime-attested authenticated peer | `14-final-contract-semantics`, `src/final_contract.rs`, `src/harness.rs` |
| Runtime-attested remote principal | `PeerAuthorityHook::map_remote_principal` requires matching runtime evidence, `attested == true`, and `attested_by == "wp4b-runtime"`; caller actor assertion is audit-only; missing evidence fails closed | `14-final-contract-semantics`, `src/final_contract.rs` |

## Human credentials and sensitive-action policy

| Requirement | Implementation | Vector evidence |
|---|---|---|
| Credential replay/scope | Atomic mock nonce consumption; actor/device/session/claim/OS-session and action-scope checks | `06-human-policy` |
| Broker outage/expiry | Fail closed without consulting a real broker | `06-human-policy` |
| Local/remote parity | Same policy function for computer and phone modes and all four directions | `06-human-policy` |
| Human priority/confirmation | AI/untrusted same-user actors cannot inherit human authority | `06-human-policy` |
| Fence-before-grant | Emergency fence cannot create or expand a grant | `06-human-policy` |

## Host Claim Authority ↔ Phone Resident Authority transfer

| Requirement | Implementation | Vector evidence |
|---|---|---|
| Both directions | `HostToPhone` and `PhoneToHost` state machines | `07-transfer-host-to-phone`, `08-transfer-phone-to-host` |
| Stable lineage across target IDs | One `TargetLineageId` is preserved while source and destination `TargetId` values remain distinct; export and activation receipt retain all three identifiers | Both transfer suites, `src/transfer.rs`, `src/harness.rs` |
| Same-key reuse | Retained terminal/in-progress/unknown records remain available; different payload conflicts; retained lookup validates integrity | Both transfer suites |
| Durable pre-effect alias | Dispatch requires a validated in-progress alias record before effect; records include the retained result in their integrity hash | `src/transfer.rs`, both transfer suites |
| Crash at every boundary | 11 boundaries × 2 directions = 22 cases | Both transfer suites |
| Truncated/corrupt/unauthenticated/missing/duplicate records | 5 faults × 2 directions = 10 fail-closed cases; `unauthenticated` maps to `transfer_rejected`, and the other final import faults map to `transfer_incomplete` | Both transfer suites, `src/transfer.rs` |
| Destination `active` | Retained-key status remains available; new destination mutation, redispatch, and source dispatch are denied | Both transfer suites, `14-final-contract-semantics`, `src/harness.rs` |
| Missing alias | Retained lookup/submission fails with `transfer_incomplete` and never treats the request as a new operation | Both transfer suites, `14-final-contract-semantics`, `src/harness.rs` |
| Lost activation acknowledgment | Durable receipt resolves the acknowledgment without a second commit; source dispatch is never revived; destination remains retained-key-only until ready | Both transfer suites, `14-final-contract-semantics`, `src/harness.rs` |
| Source/destination restart and abort recovery | Single-owner phase and retained records preserved; aborted source resumes only with durable no-activation proof and reconciliation; no automatic redispatch | Both transfer suites |
| Unknown preservation | Unknown outcome/effect/delivery remain unchanged | Both transfer suites |
| Retained-result return | Lookup by idempotency alias returns original operation/result | Both transfer suites |
| Absolute no-redispatch during incomplete reconciliation | All sealed/reconciled/exported/staged/commit/active phases deny mutation and dispatch | Both transfer suites |

The transfer digest is a deterministic FNV-1a-64 mock sentinel, explicitly non-cryptographic. It exists only to make corruption/authentication sentinels deterministic.

## Remote lease/fence and WP4b ownership

| Requirement | Implementation | Vector evidence |
|---|---|---|
| Phone-to-computer remote lease | `RemoteDesktopBridge` with lease state and fence epoch | `12-remote-lease-fence` |
| Computer daemon sole desktop authority | Only the configured computer daemon identity can route | `12-remote-lease-fence` |
| WP4b sole peer endpoint/session owner | Endpoint and session owner must both equal `wp4b` | `12-remote-lease-fence` |
| Remote fence/reconnect | Fenced lease cannot be revived; reconnect requires a fresh lease | `12-remote-lease-fence` |

## Adapter/interface parity and audit

| Requirement | Implementation | Vector evidence |
|---|---|---|
| MCP, CLI, Skill, script, SDK/API parity | Five fake adapters compare identical semantic payloads and digests | `09-harness-parity` |
| Both modes/all four directions/all payload kinds | 2 × 4 × 4 × 5 = 160 invocations in 32 parity groups | `09-harness-parity` |
| Operation/error/result/audit vectors | Four payload kinds per mode/direction/interface | `09-harness-parity` |
| Append-only redacted audit | Sequence checks, corruption state, sensitive-marker scan; restart and recovery decisions are audited before lifecycle mutation | `13-audit-privacy`, `src/authority.rs` |
| Four-way remote attribution | Phone actor, phone app, paired computer, and human fields | `13-audit-privacy` |
| Audit outage/corruption and fence journal | Exact fail-closed admission matrix | `13-audit-privacy` |

## Version and capability agreement

| Requirement | Implementation | Vector evidence |
|---|---|---|
| Same-major inclusive overlap | Negotiation selects highest common minor | `11-version-capability` |
| Major/no-overlap mismatch | Fail closed; no silent fallback | `11-version-capability` |
| Capability disagreement | Revision and required capability subsets must agree | `11-version-capability` |
| Demotion history | Historical evidence retained while current capability degrades | `11-version-capability` |

## Validation boundary

The permitted lightweight checker validates JSON shape, mock markers, all 198 historical rows, 70 effect/delivery/evidence rows, 135 retry rows, 25 typed-operation rows, 18 final semantic rows, 18 target-result rows, 72 activation-status rows, 21 second-remediation rows, 29 critical scenario sentinels, 22 transfer crash boundaries, 10 transfer import faults, 160 adapter-parity invocations, 20 isolation sentinels, the exact frozen 174-file WP1 snapshot, exact SHA-256 manifests, untracked-file whitespace/conflict markers, and a static Rust scan for real transport/process/native/FFI/unsafe usage. Cargo build/test/clippy and all heavy commands are intentionally deferred to WP1 integration.
