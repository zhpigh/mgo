# Additive Phase 1 phone control API bridge

Date: 2026-12-06Task: `task_d102eb366934` / item 110Branch: `zhpigh/phase1-phone-api-bridge`Worktree: `/Users/zhanping/orca/workspaces/mgo/phase1-phone-api-bridge`Required baseline tree: `e526ac3a227ac710c47093f28547139b37b05a07`

## Result

Added a daemon-local, explicitly versioned phone API dispatcher over the existing WP3 `SessionRuntime`. The bridge is additive: it does not alter `mgo-protocol`, the legacy controller/CLI/MCP routes, frozen WP1 domain types, or the runtime's authority state machines.

The implementation is source/static only. Cargo, builds, tests, Clippy, downloads, benchmarks, device operations, and external-service operations were not run because the machine-wide heavy Cargo slot remained held.

## Architecture and exact references

- Version, request limit, timeout/credential/absolute-time bounds, daemon-owned clock context, and redacted errors: `crates/mgo-daemon/src/phone_api/mod.rs:33`.
- Additive dispatcher and all runtime routes: `crates/mgo-daemon/src/phone_api/mod.rs:165` and `crates/mgo-daemon/src/phone_api/mod.rs:195`.
- Closed wire request enum, separate from frozen WP1 request/domain types: `crates/mgo-daemon/src/phone_api/dto.rs:37`.
- Claim/open conversion with typed identity and non-future evidence: `crates/mgo-daemon/src/phone_api/dto.rs:105`.
- Complete AI action-envelope conversion, bounded deadline/timeout, typed scope, and UI-reference binding: `crates/mgo-daemon/src/phone_api/dto.rs:166`.
- Human submission conversion derives `HumanBrokerVerified` actor and OS identity only from the runtime-issued grant: `crates/mgo-daemon/src/phone_api/dto.rs:303`.
- Human credential TTL bound and typed proof conversion: `crates/mgo-daemon/src/phone_api/dto.rs:783`.
- UI-reference device/session binding and expiry horizon: `crates/mgo-daemon/src/phone_api/dto.rs:979`.
- Explicit rejection of legacy `"local"` identity: `crates/mgo-daemon/src/phone_api/dto.rs:1003`.
- Read-only accessor for the runtime's immutable authority scope: `crates/mgo-daemon/src/host_runtime/runtime.rs:337`.
- Public daemon module export: `crates/mgo-daemon/src/lib.rs:8`.
- Added `serde` dependency: `crates/mgo-daemon/Cargo.toml:10` and `Cargo.lock:129`.

The dispatcher supports `claim_open`, `submit_ai`, `dispatch_next`, `human_takeover`, `submit_human`, `release_human_grant`, `emergency_fence`, and `recover`. Every mutation delegates to the existing authoritative runtime methods at `crates/mgo-daemon/src/host_runtime/runtime.rs:233`, `:353`, `:484`, `:676`, `:922`, `:1120`, `:1358`, and `:1418`.

## Authority and validation properties

- The bridge stores no claim, session, lease, fence, idempotency, audit, or human-authority state.
- Wire DTOs use closed Serde representations with unknown-field rejection; malformed details are discarded to avoid retaining credential proof or action text.
- API version `1` is required. Requests are limited to 65,536 bytes before parsing.
- Identity, session, claim, epochs, operation ID, idempotency key, actor, authority scope, action, predicates, and timing values are converted to frozen typed values and revalidated.
- Legacy `"local"` is rejected on every new identity path.
- Wire actors can assert only `AiOrUntrustedSameUser`; `HumanBrokerVerified` is constructed only from a runtime-issued grant.
- Claim device and complete AI authority scope must match the runtime's immutable configured scope.
- Wall-clock request timestamps are not accepted from callers. `PhoneApiContext` supplies daemon-owned monotonic and wall time.
- AI timeout is bounded to 1..=10,000 ms, and the monotonic deadline must be in `(now, now + timeout_ms]`.
- Wait and held-input cleanup durations are constrained by the frozen action validator relative to the action timeout.
- Human credential TTL is bounded to 300,000 ms; current-time validity remains a runtime decision.
- UI-reference expiry must be in `(at, at + 300,000 ms]`; evidence observation time may be historical but not future-dated.
- Human takeover, credential consumption, fence-before-grant, audit admission, release, emergency fencing, and recovery all remain runtime responsibilities.

## Deterministic tests added but not executed

All tests are in `crates/mgo-daemon/src/phone_api/tests.rs` and use in-memory ledger/audit/journal fixtures plus fake adapter and verifier ports.

1. `claim_open_and_ai_observation_action_dispatch_use_typed_binding` — `crates/mgo-daemon/src/phone_api/tests.rs:576`.
2. `stale_session_and_fence_are_rejected_without_dispatch` — `crates/mgo-daemon/src/phone_api/tests.rs:626`.
3. `duplicate_idempotency_never_causes_a_second_dispatch` — `crates/mgo-daemon/src/phone_api/tests.rs:643`.
4. `human_takeover_fences_before_grant_and_human_actor_comes_from_runtime` — `crates/mgo-daemon/src/phone_api/tests.rs:691`.
5. `wire_input_cannot_assert_verified_human_authority` — `crates/mgo-daemon/src/phone_api/tests.rs:750`.
6. `emergency_fence_advances_authority_without_granting_human_input` — `crates/mgo-daemon/src/phone_api/tests.rs:777`.
7. `wire_cannot_substitute_authority_scope_or_daemon_clock` — `crates/mgo-daemon/src/phone_api/tests.rs:844`.
8. `credential_failure_is_audited_fail_closed_and_replay_is_rejected` — `crates/mgo-daemon/src/phone_api/tests.rs:887`.
9. `audit_failure_is_sticky_until_explicit_recovery` — `crates/mgo-daemon/src/phone_api/tests.rs:921`.
10. `recovery_clears_old_authority_and_requires_a_fresh_typed_session` — `crates/mgo-daemon/src/phone_api/tests.rs:945`.
11. `malformed_oversized_unknown_version_and_unbounded_times_are_rejected` — `crates/mgo-daemon/src/phone_api/tests.rs:971`.
12. `ui_references_require_typed_session_binding_and_reject_legacy_local` — `crates/mgo-daemon/src/phone_api/tests.rs:1024`.
13. `overlong_human_credential_ttl_is_rejected_before_authority_transition` — `crates/mgo-daemon/src/phone_api/tests.rs:1102`.
14. `legacy_protocol_routes_remain_compatible_and_separate` — `crates/mgo-daemon/src/phone_api/tests.rs:1120`.

These tests were not compiled or run. Their names describe intended regressions, not verified runtime results.

## Changed files

Relative to the required baseline tree:

- `Cargo.lock`
- `crates/mgo-daemon/Cargo.toml`
- `crates/mgo-daemon/src/lib.rs`
- `crates/mgo-daemon/src/host_runtime/runtime.rs`
- `crates/mgo-daemon/src/phone_api/mod.rs` (new)
- `crates/mgo-daemon/src/phone_api/dto.rs` (new)
- `crates/mgo-daemon/src/phone_api/tests.rs` (new)
- `docs/reports/phone-api-bridge-implementation-2026-12-06.md` (new)

Most repository files appear staged because the required baseline tree was materialized relative to the worktree's original HEAD. No commit was made.

## Static checks performed

Passed:

- `rustfmt --edition 2024 --check` on all changed Rust files.
- Targeted `git diff --check` for tracked task files.
- Targeted `git diff --cached --check` for tracked task files.
- `git diff --no-index --check /dev/null` for each new Rust bridge file.
- Protected-path comparison against `e526ac3a227ac710c47093f28547139b37b05a07` for frozen WP1, `mgo-protocol`, and the named frozen contract/review documents.

Full `git diff --cached --check` exits 2 only because baseline-materialized, pre-existing Markdown files contain trailing whitespace:

- `crates/mgo-harness/reports/wp5-frozen-wp1-refresh-2026-12-06.md`
- `docs/reports/wp10-frozen-wp1-refresh-2026-12-06.md`
- `docs/reviews/wp100-first-integration-report.md`

Those files were not edited by this task. Full unstaged `git diff --check` passes.

## Remaining production gaps

- No production transport, listener, caller authentication, or authorization endpoint is installed; the public dispatcher is a library-level daemon entry point only.
- No production Human Control Broker/verifier exists. Production must fail closed unless an atomic `HumanTakeoverVerifier` is supplied; tests inject a deterministic fixture.
- No CLI or MCP route exposes this API. Legacy protocol behavior remains unchanged.
- No Android/iPhone adapter is installed by this task. Platform workers must implement the existing `InputAdapter` boundary without owning authority state.
- Full UI-reference freshness still requires an immutable `UiTreeSnapshot` and adapter/runtime validation. The bridge enforces typed device/session binding and expiry bounds but cannot prove snapshot revision or node presence by itself.
- There is no standalone observation-dispatch runtime API. Observation semantics are carried through action preconditions, wait predicates, postconditions, and result evidence.
- There is no normal reconnect runtime API. The supported path is explicit recovery followed by a fresh typed claim/session.
- `Cargo.lock` was updated manually for the added `serde` dependency and remains Cargo-unverified.
- Rust type correctness, Serde behavior, lockfile correctness, and all test outcomes remain unverified.

## Evidence level

Source and static-check evidence only. No compile, test, live daemon, device, HDC, credential/account/message/data, external-service, or permission-changing validation was performed.
