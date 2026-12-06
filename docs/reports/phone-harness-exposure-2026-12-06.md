# Phase 1 phone control exposed through MCP and CLI, with the Agent Skill package

Date: 2026-12-06
Task: `task_820160341d4b` / item 119; documentation-accuracy follow-up
`task_5339907605ed`
Source branch: `zhpigh/phase1-phone-api-bridge` (item 119 documentation follow-up)
Landed branch: `zhpigh/phase1-integrated-all`
Worktree: `~/orca/workspaces/mgo/phase1-integrate`
Required baseline tree: `e526ac3a227ac710c47093f28547139b37b05a07`

The platform citations below were re-checked against the landed tree. Android
`transport.rs` line ranges were recomputed after rustfmt; they are the landed
line numbers, not the pre-rustfmt source line numbers.

> **Status update (2026-12-07).** The production listener and the daemon-side
> reply encoder described as missing below now exist:
> `crates/mgo-daemon/src/phone_api_server.rs` plus `mgo-daemon --backend phone`
> serve all eight closed phone routes over a loopback-only socket through the
> existing `PhoneApiDispatcher`. The five WP1 tools
> (`negotiate`, `discover`, `session`, `observe-ui-tree`, `audit-summary`)
> remain unserved and fail closed with `unsupported_capability` and the reason
> `no WP1 endpoint is served`. Capability statuses are unchanged; a listener
> proves reachability, not device verification. See
> [`phone-api-listener-2026-12-07.md`](phone-api-listener-2026-12-07.md).

> Follow-up correction (2026-12-06, `task_5339907605ed`): the platform
> citations in this report and in `docs/reports/phone-capability-matrix.md`
> were repointed from inactive reference files (`adb.rs`, `mock.rs`) to the
> live, compiled platform code, and the affected row statuses were corrected
> against that code. Only the two documents were changed; no Rust file was
> modified and nothing was compiled.

## Result

Added an **additive** Phase 1 exposure of the existing daemon phone API:

- an MCP tool surface (14 tools) that speaks the frozen WP1 wire envelope for
  the protocol commands and the daemon's closed phone-API DTO for the eight
  phone routes, and
- a scriptable CLI surface (`mgo phase1`, 14 subcommands) that prints one
  stable JSON object per call with a request id and the shared
  `mgo-harness` exit-code map, and
- the missing WP5c Agent Skill package at `skills/mgo-device-control/`, with
  three operational examples and three custom-script patterns under
  `examples/scripts/`.

Both surfaces are transport + mapping layers only. They hold **no** claim,
session, lease, fence, idempotency, audit, or human-authority state, and they
create no second grant counter, no second idempotency map, and no second
human-credential path. `SessionRuntime` behind the daemon remains the only
authority.

The legacy MCP mock server and the legacy CLI subcommands are untouched: the
Phase 1 MCP server is a separate module started with `mgo-mcp --phase1`
(`crates/mgo-mcp/src/main.rs:10`), and the Phase 1 CLI is dispatched only when
the first argument is exactly `phase1` (`crates/mgo-cli/src/main.rs:228`).

This work is source/static only. Cargo, builds, tests, Clippy, rustfmt,
downloads, benchmarks, GUI automation, and device operations were **not** run
because the machine-wide heavy Cargo slot was held by another dispatch.

## Architecture and exact references

### Shared mapping layer (one implementation for both surfaces)

- Module declaration: `crates/mgo-harness/src/lib.rs:8`.
- Frozen phone API constants mirrored from the daemon: `PHONE_API_VERSION`,
  `MAX_PHONE_API_REQUEST_BYTES`, `MAX_PHONE_API_TIMEOUT_MS`,
  `DEFAULT_PHONE_API_TIMEOUT_MS`, `LEGACY_LOCAL_DEVICE_ID`:
  `crates/mgo-harness/src/phase1.rs:42-50`.
- The closed tool inventory: `crates/mgo-harness/src/phase1.rs:54`
  (`SURFACE_TOOLS: [&str; 14]`).
- The eight daemon phone routes and their daemon outcome tags:
  `crates/mgo-harness/src/phase1.rs:74-136` (`PhoneApiRoute`,
  `op()`, `surface_name()`, `outcome_tag()`).
- The command taxonomy shared by MCP and CLI, including the CLI name parser:
  `crates/mgo-harness/src/phase1.rs:141-216` (`Phase1Command`,
  `from_name`, `name`, `is_phone`, `api_version`, `wp1_op`).
- The stable result envelope and the shared error shape:
  `crates/mgo-harness/src/phase1.rs:236-262` (`Phase1Error`,
  `Phase1Result`).
- Uncertain-delivery reconciliation hint construction:
  `crates/mgo-harness/src/phase1.rs:296-303`.
- Exit-code mapping for the CLI (unknown delivery is always `1`):
  `crates/mgo-harness/src/phase1.rs:324-330` and
  `crates/mgo-harness/src/lib.rs:389`.
- Surface metadata keys (`mgo_request_id`, `mgo_correlation_id`,
  `mgo_timeout_ms`): `crates/mgo-harness/src/phase1.rs:376-419`.
- Named-input mapping onto the frozen WP1 envelope (`{"version","params"}`) and
  onto the phone body (`{"api_version","request"}`):
  `crates/mgo-harness/src/phase1.rs:421-454`.
- Identity merge rule for `submit_ai` (adopt the DTO identity, or reject a
  disagreement): `crates/mgo-harness/src/phase1.rs:496-514`.
- The single shared execution entry point used by both surfaces:
  `crates/mgo-harness/src/phase1.rs:551-615` (`execute_surface`).
- The WP1 path that builds the frozen `ProtocolEnvelope<ClientRequest>` and
  calls the shared `invoke_checked`: `crates/mgo-harness/src/phase1.rs:616`.
- The phone path with API-version check, timeout bound, identity check, legacy
  `"local"` rejection, closed DTO deserialization, size bound, outcome-tag
  validation, and wire-error → `ErrorCode` mapping:
  `crates/mgo-harness/src/phase1.rs:764-841` (`invoke_phone_checked`).
- `submit_ai` request/correlation identity binding:
  `crates/mgo-harness/src/phase1.rs:846`.
- Capability/discovery report payload (tool list, transport facts, per-platform
  rows with source references): `crates/mgo-harness/src/phase1.rs:908`.
- The non-production JSON-lines transport (connect failure ⇒ `NotSent`, any
  failure after writing begins ⇒ `Unknown`):
  `crates/mgo-harness/src/phase1.rs:942-1040`.
- The fail-closed client used for `capabilities` (no I/O):
  `crates/mgo-harness/src/phase1.rs:1041`.

### Adapter extension (additive, existing adapters stay source compatible)

- `CommonClient::invoke_phone_route` added with a fail-closed default
  (`UnsupportedCapability` / `NotSent`), so every pre-existing implementation
  remains source compatible: `crates/mgo-harness/src/lib.rs:145`.
- `impl CommonClient for McpAdapter<C>`: `crates/mgo-harness/src/lib.rs:286`.
- `impl CommonClient for CliAdapter<C>`: `crates/mgo-harness/src/lib.rs:363`.
- `exit_code_for` promoted from a private helper to the shared public map:
  `crates/mgo-harness/src/lib.rs:389`.

### MCP surface

- Module: `crates/mgo-mcp/src/lib.rs:1`.
- The client factory trait with an associated `Client` type (so the shared
  `execute_surface` bound is satisfied without boxing):
  `crates/mgo-mcp/src/phase1.rs:25`.
- The transport factory reading `MGO_PHONE_API_ADDR`:
  `crates/mgo-mcp/src/phase1.rs:37-64`.
- The JSON-RPC line server (`initialize`, `ping`, `shutdown`, `tools/list`,
  `tools/call`): `crates/mgo-mcp/src/phase1.rs:66-188`.
- Tool name → command mapping: `crates/mgo-mcp/src/phase1.rs:223-243`.
- Closed tool schemas (`additionalProperties: false` on every tool, including
  the three `mgo_*` metadata properties): `crates/mgo-mcp/src/phase1.rs:429`,
  `crates/mgo-mcp/src/phase1.rs:455-643`.
- Frozen-DTO-shaped property helpers (version, API version, actor, authority
  scope, action payload, predicate arrays, human credential, evidence
  reference, UI-tree cache policy): `crates/mgo-mcp/src/phase1.rs:245-427`.
- Result encoding as MCP content with `isError`:
  `crates/mgo-mcp/src/phase1.rs:193-201`.
- Unknown tool → invalid-request result, never a silent success:
  `crates/mgo-mcp/src/phase1.rs:203-221`.
- Opt-in process mode `mgo-mcp --phase1`: `crates/mgo-mcp/src/main.rs:10` and
  `crates/mgo-mcp/src/main.rs:51`.
- `mgo-harness` dependency added: `crates/mgo-mcp/Cargo.toml:8`.

### CLI surface

- Module: `crates/mgo-cli/src/main.rs:1`.
- Dispatch of the `phase1` command family before the legacy address/command
  parser: `crates/mgo-cli/src/main.rs:228-230`.
- Usage text listing the 14 subcommands, the options, and the transport
  variable: `crates/mgo-cli/src/phase1.rs:34-68`.
- Argument parsing (kebab-case → frozen snake_case DTO field names, `--json`,
  `--input`, `--mgo-*` metadata flags, numeric/boolean coercion, JSON values
  for nested frozen DTOs, `major.minor` version parsing):
  `crates/mgo-cli/src/phase1.rs:191-299`.
- 64 KiB bound on inline and file/stdin input:
  `crates/mgo-cli/src/phase1.rs:32` and `crates/mgo-cli/src/phase1.rs:318`.
- One stable JSON object on stdout: `crates/mgo-cli/src/phase1.rs:370`.
- Command-level failure result with a request id:
  `crates/mgo-cli/src/phase1.rs:354`.
- `mgo-harness` dependency added: `crates/mgo-cli/Cargo.toml:10`.

### Daemon routes used (read-only; not modified)

- `PhoneApiDispatcher` and its eight routes:
  `crates/mgo-daemon/src/phone_api/mod.rs:188` and
  `crates/mgo-daemon/src/phone_api/mod.rs:197`.
- Daemon-owned version, request-size, timeout, credential-TTL, and
  absolute-time bounds: `crates/mgo-daemon/src/phone_api/mod.rs:35-42`.
- Daemon-owned clock context: `crates/mgo-daemon/src/phone_api/mod.rs:46`.
- Closed phone request DTO (separate from the frozen WP1 request taxonomy):
  `crates/mgo-daemon/src/phone_api/dto.rs:37`.
- `EvidenceReferenceWire` used by `claim_open`:
  `crates/mgo-daemon/src/phone_api/dto.rs:900`.
- `ActionPayloadWire` (device-level actions only):
  `crates/mgo-daemon/src/phone_api/dto.rs:545-597`.
- `ObservationPredicateWire` (tagged `predicate`, closed):
  `crates/mgo-daemon/src/phone_api/dto.rs:626-658`.
- Legacy `"local"` rejection in the daemon DTO:
  `crates/mgo-daemon/src/phone_api/dto.rs:614`.

### Frozen WP1 contracts used (read-only)

- `ProtocolEnvelope<T>`: `crates/mgo-protocol/src/phase1/envelope.rs:31`.
- `ClientRequest` (adjacently tagged, closed): `crates/mgo-protocol/src/phase1/envelope.rs:146`.
- `NegotiationRequest`, `DiscoveryRequest`, `AuditSummaryRequest`,
  `SnapshotUiTreeRequest`: `crates/mgo-protocol/src/phase1/envelope.rs:41`,
  `crates/mgo-protocol/src/phase1/envelope.rs:50`,
  `crates/mgo-protocol/src/phase1/envelope.rs:75`,
  `crates/mgo-protocol/src/phase1/envelope.rs:129`.
- `decode_request_envelope`, `validate_request_envelope`,
  `validate_client_request`: `crates/mgo-protocol/src/phase1/validation.rs:26`,
  `crates/mgo-protocol/src/phase1/validation.rs:38`,
  `crates/mgo-protocol/src/phase1/validation.rs:53`.

## The MCP tool set (14)

| Tool | Kind | Daemon route / frozen operation |
|---|---|---|
| `mgo_phase1_negotiate` | WP1 | `ClientRequest::Negotiate` |
| `mgo_phase1_discover` | WP1 | `ClientRequest::DiscoverTargets` |
| `mgo_phase1_session` | WP1 | `ClientRequest::GetSession` |
| `mgo_phase1_observe_ui_tree` | WP1 | `ClientRequest::SnapshotUiTree` |
| `mgo_phase1_audit_summary` | WP1 | `ClientRequest::GetAuditSummary` |
| `mgo_phase1_claim_open` | phone | `claim_open` |
| `mgo_phase1_submit_ai` | phone | `submit_ai` |
| `mgo_phase1_dispatch_next` | phone | `dispatch_next` |
| `mgo_phase1_human_takeover` | phone | `human_takeover` |
| `mgo_phase1_submit_human` | phone | `submit_human` |
| `mgo_phase1_release_human_grant` | phone | `release_human_grant` |
| `mgo_phase1_emergency_fence` | phone | `emergency_fence` |
| `mgo_phase1_recover` | phone | `recover` |
| `mgo_phase1_capabilities` | local | no transport, no I/O |

The tool inventory is closed: `crates/mgo-harness/src/phase1.rs:54`, mirrored by
the schema builder at `crates/mgo-mcp/src/phase1.rs:455` and asserted by
`crates/mgo-mcp/src/phase1.rs:654`.

Named parameters match the frozen DTOs exactly. The WP1 tools take the frozen
`version` object plus the frozen request fields (`client_version`,
`client_window`, `actor`, `include_unavailable`, `limit`, `device_id`,
`session_id`, `cache_policy`, `operation_id`). The phone tools take
`api_version` plus the daemon wire fields (`device_id`, `session_id`,
`claim_id`, `actor_id`, `daemon_instance_id`, `os_user_id`, `os_session_id`,
`transport_generation`, `fence_epoch`, `session_generation`,
`capability_revision`, `backend_exclusivity`, `authority_scope`, `target_id`,
`surface_id`, `claim_epoch`, `actor`, `action`, `preconditions`,
`wait_predicate`, `postconditions`, `held_inputs`, `deadline`, `timeout_ms`,
`idempotency_key`, `request_id`, `correlation_id`, `cancellation_token`,
`credential`, `grant_id`, `expected_fence_epoch`). Unknown fields are rejected
by the closed schemas and by the daemon's closed DTO deserialization.

## The CLI subcommands (14)

`negotiate`, `discover`, `session`, `observe-ui-tree`, `audit-summary`,
`claim-open`, `submit-ai`, `dispatch-next`, `human-takeover`, `submit-human`,
`release-human-grant`, `emergency-fence`, `recover`, `capabilities`.

- Every subcommand prints exactly one JSON object on stdout
  (`crates/mgo-cli/src/phase1.rs:370`) and always carries a request id.
- Exit codes follow the shared `mgo-harness` map: `0` success, `2` invalid
  request, `4` permission/human authority, `5` protocol version, `6`
  backend/broker unavailable, `1` any other failure
  (`crates/mgo-harness/src/lib.rs:389`). An uncertain delivery always exits
  `1` (`crates/mgo-harness/src/phase1.rs:324`).
- No interactive prompt is ever shown; no secret or pairing credential is
  persisted; every input is bounded to 64 KiB
  (`crates/mgo-cli/src/phase1.rs:32`).
- The legacy CLI subcommands (`list-devices`, `status`, `backend`, `acquire`,
  `release`, `takeover`, `tap`, …) keep their previous behaviour and exit
  codes 1/2/3 (`crates/mgo-cli/src/main.rs:235-271`).

## Frozen-contract verification

Required baseline tree: `e526ac3a227ac710c47093f28547139b37b05a07`.

```
$ git -C ~/orca/workspaces/mgo/phase1-integrate diff --name-only e526ac3a227ac710c47093f28547139b37b05a07 -- crates/mgo-core crates/mgo-protocol
<no output>
```

```
$ git -C ~/orca/workspaces/mgo/phase1-integrate diff --name-status --diff-filter=ADR e526ac3a227ac710c47093f28547139b37b05a07 -- crates/mgo-core crates/mgo-protocol
<no output>
```

```
$ git -C ~/orca/workspaces/mgo/phase1-integrate rev-parse refs/mgo/baselines/phase1-2026-12-06
e526ac3a227ac710c47093f28547139b37b05a07
```

`crates/mgo-core` and `crates/mgo-protocol` are byte-identical to the baseline
tree: no file was modified, added, or removed under either directory, and the
baseline ref still points at the required tree.

## Authority and validation properties

- One authority only. The surfaces are mapping layers. They cannot construct
  `SessionRuntime` state and hold no claim, session, lease, fence, idempotency,
  audit, or human-authority state.
- No second human-credential path, no second idempotency map, no second grant
  counter. The idempotency key is caller-owned and enforced by the daemon; the
  grant id comes from the daemon's takeover decision.
- API version is mandatory: `version: 1.0` for the WP1 commands
  (`crates/mgo-harness/src/phase1.rs:441`) and `api_version: "1"` for the
  phone commands (`crates/mgo-harness/src/phase1.rs:433` and
  `crates/mgo-harness/src/phase1.rs:773`).
- Request size is bounded to 65,536 bytes before and after serialization
  (`crates/mgo-harness/src/phase1.rs:44` and
  `crates/mgo-harness/src/phase1.rs:804`).
- The daemon owns the clock. The surface never sends a caller wall-clock
  timestamp for a runtime decision: the action deadline is a daemon monotonic
  deadline, and credential time windows are credential claims that the daemon
  validates against its own clock. The only timestamp the surface forwards is
  the claim evidence's `observed_at_ms`, which the daemon validates against its
  own clock (`crates/mgo-daemon/src/phone_api/dto.rs:128`).
- Human identity comes only from a runtime-issued grant or credential. The
  wire actor class is restricted to `ai_or_untrusted_same_user`
  (`crates/mgo-daemon/src/phone_api/dto.rs:432`).
- The legacy `"local"` identity is rejected on the phone routes
  (`crates/mgo-harness/src/phase1.rs:50`,
  `crates/mgo-harness/src/phase1.rs:790`).
- Closed unknown-field rejection everywhere: MCP tool schemas
  (`crates/mgo-mcp/src/phase1.rs:429`), the frozen WP1 envelope
  (`crates/mgo-protocol/src/phase1/envelope.rs:31`), and the daemon phone DTO
  (`crates/mgo-daemon/src/phone_api/dto.rs:37`, re-validated by the surface at
  `crates/mgo-harness/src/phase1.rs:801`).
- Exactly one identity per call. `submit_ai` is the one DTO that carries
  `request_id`/`correlation_id`; the surface adopts them when no surface
  metadata is given and rejects a disagreement before any I/O
  (`crates/mgo-harness/src/phase1.rs:496-514`,
  `crates/mgo-harness/src/phase1.rs:846`).
- No fail-closed path was weakened to make the surface look complete.

## Delivery-disposition semantics

| Situation | `delivery` | Exit | Rule |
|---|---|---|---|
| Transport connect failure | `not_sent` | `6` | Nothing was sent; a retry is permitted while authority holds. |
| Write/flush failure after connect, or a mid-read failure | `unknown` | `1` | **Never retried blindly.** The result carries a `reconciliation_hint`; reconcile by idempotency key or operation id and read the audit summary. |
| Daemon replied | `response_received` | `0`/`2`/`4`/`5`/`6` | Read `outcome` or `error`; a daemon decision is final for that request. |

The transport that produces these dispositions is
`crates/mgo-harness/src/phase1.rs:942-1040`; the disposition enum is
`crates/mgo-harness/src/lib.rs:160-166`.

## The Agent Skill package

Location: `skills/mgo-device-control/`.

- `skills/mgo-device-control/SKILL.md:1-4` — YAML front matter with
  `name: mgo-device-control` and a one-line `description`.
- `skills/mgo-device-control/README.md` — version, install/invoke, file list,
  limitations.
- `skills/mgo-device-control/examples/discover-and-observe.md` — capabilities,
  negotiate, discover, claim, session, UI-tree observation, expected JSON
  shape, exit-code table.
- `skills/mgo-device-control/examples/ai-action.md` — submit → dispatch →
  confirm effect → audit, with the idempotency-key rule.
- `skills/mgo-device-control/examples/human-takeover-and-fence.md` — takeover,
  human action, emergency fence, release, held-input cleanup, no embedded
  credential.
- `examples/scripts/README.md`, `examples/scripts/submit-ai-operation.md`,
  `examples/scripts/submit-human-operation.md`,
  `examples/scripts/unknown-outcome-reconciliation.md` — the custom-script
  patterns.

The skill states the targeted versions (WP1 protocol 1.0, phone API 1), the
Harness workflow (discover → negotiate → claim → observe → act → confirm effect
→ audit, plus takeover/fence/release and unknown-outcome reconciliation), the
fail-closed rules, the explicit platform boundaries, and the instruction to use
only MCP or the CLI and never the backend directly. It does not claim
real-device capability.

## Deterministic tests added but not executed

These Rust tests were written but **not run** (no Cargo invocation was
permitted):

- `crates/mgo-mcp/src/phase1.rs:668` — `phase1_tool_inventory_is_closed_and_matches_capability_report`
  (14 tools, names equal to `SURFACE_TOOLS`, `additionalProperties: false`).
- `crates/mgo-mcp/src/phase1.rs:682` — `capabilities_need_no_transport_and_always_have_a_request_id`.
- `crates/mgo-mcp/src/phase1.rs:703` — `missing_transport_is_not_sent_and_never_reported_as_success`
  (`delivery == "not_sent"`, `error.code == "backend_disconnected"`).
- `crates/mgo-cli/src/phase1.rs:386` — `named_flags_map_to_frozen_dto_field_names`.
- `crates/mgo-cli/src/phase1.rs:398` — `surface_metadata_never_collides_with_dto_fields`.
- `crates/mgo-cli/src/phase1.rs:417` — `version_flag_becomes_the_frozen_version_object`.
- `crates/mgo-cli/src/phase1.rs:423` — `unknown_flags_are_rejected_before_any_transport`.

The pre-existing legacy MCP tool-count test (12 tools) and the legacy CLI
tests were not touched.

## Changed files

Added:

- `crates/mgo-harness/src/phase1.rs` — shared Phase 1 mapping layer.
- `crates/mgo-mcp/src/phase1.rs` — MCP tool surface.
- `crates/mgo-cli/src/phase1.rs` — CLI surface.
- `skills/mgo-device-control/SKILL.md`
- `skills/mgo-device-control/README.md`
- `skills/mgo-device-control/examples/discover-and-observe.md`
- `skills/mgo-device-control/examples/ai-action.md`
- `skills/mgo-device-control/examples/human-takeover-and-fence.md`
- `examples/scripts/README.md`
- `examples/scripts/submit-ai-operation.md`
- `examples/scripts/submit-human-operation.md`
- `examples/scripts/unknown-outcome-reconciliation.md`
- `docs/reports/phone-harness-exposure-2026-12-06.md` (this file)
- `docs/reports/phone-capability-matrix.md`

Changed:

- `crates/mgo-harness/src/lib.rs:8` — `pub mod phase1;`
- `crates/mgo-harness/src/lib.rs:145` — additive `CommonClient::invoke_phone_route`
  with a fail-closed default
- `crates/mgo-harness/src/lib.rs:286` — `impl CommonClient for McpAdapter<C>`
- `crates/mgo-harness/src/lib.rs:363` — `impl CommonClient for CliAdapter<C>`
- `crates/mgo-harness/src/lib.rs:389` — `pub fn exit_code_for`
- `crates/mgo-mcp/src/lib.rs:1` — `pub mod phase1;`
- `crates/mgo-mcp/src/main.rs:10`, `crates/mgo-mcp/src/main.rs:51` — opt-in
  `--phase1` mode
- `crates/mgo-mcp/Cargo.toml:8` — `mgo-harness` dependency
- `crates/mgo-cli/src/main.rs:1`, `crates/mgo-cli/src/main.rs:228` — module and
  `phase1` dispatch
- `crates/mgo-cli/Cargo.toml:10` — `mgo-harness` dependency

Not modified: `crates/mgo-core/**`, `crates/mgo-protocol/**`,
`crates/mgo-daemon/src/phone_api/**`, the frozen baseline ref, and every other
workspace.

## Implemented but not real-device verified

Source-level capability declarations only, read from the **compiled** platform
code (see `docs/reports/phone-capability-matrix.md` for the per-capability
rows). Every citation below points into a file declared by that crate's
`lib.rs`; Android's `adb.rs`, `mock.rs`, `human.rs` and `journal.rs`, iOS's
`journal.rs`, and HarmonyOS's `idempotency.rs`, `observation.rs` and `wp1.rs`
are inactive reference material that no `mod` declaration reaches, are not
compiled, and are not cited.

- Android ADB transport (live, `crates/mgo-backend-android/src/transport.rs`,
  declared at `crates/mgo-backend-android/src/lib.rs:11`): discovery
  (`android/transport.rs:132-178`), video observation
  (`android/transport.rs:235-258`), UI tree (`android/transport.rs:260-280`),
  touch (`android/transport.rs:291`), text input
  (`android/transport.rs:293-298`), and key input
  (`android/transport.rs:299-304`) are implemented against public ADB
  behavior. No hardware validation was performed.
- Android deterministic mock transport (live,
  `crates/mgo-backend-android/src/mock_transport.rs`, declared at
  `crates/mgo-backend-android/src/lib.rs:10`): discovery
  (`android/mock_transport.rs:122-130`), video observation
  (`android/mock_transport.rs:154-166`), UI tree
  (`android/mock_transport.rs:168-186`), touch / key / text
  (`android/mock_transport.rs:188-192`), clipboard read
  (`android/mock_transport.rs:194-198`), clipboard write
  (`android/mock_transport.rs:200-208`), power
  (`android/mock_transport.rs:210-217`), and window
  (`android/mock_transport.rs:219-226`) are implemented against a
  deterministic mock only.
- iOS deterministic mock adapter (live,
  `crates/mgo-backend-ios/src/mock.rs:181-197`, declared at
  `crates/mgo-backend-ios/src/lib.rs:9`): all ten capabilities are
  `CapabilityState::Implemented` with `VerificationState::MockOnly` and
  evidence `L1 deterministic mock only`
  (`crates/mgo-backend-ios/src/model.rs:109-119`).
- HarmonyOS mock lifecycle for screen observation, touch, key, text, and human
  takeover is `MockImplementedNotRealDeviceVerified`
  (`crates/mgo-backend-harmonyos/src/lib.rs:46-90`).

None of these were exercised: no device, emulator, or simulator was contacted.

## Blocked platform capabilities

- Android ADB transport: clipboard read, clipboard write, power control, and
  window control are **blocked** — the live transport does not override the
  trait defaults, so each fails closed with `Err(AndroidError::Unsupported)`
  (`crates/mgo-backend-android/src/device.rs:230-240`; the live ADB
  implementation is `crates/mgo-backend-android/src/transport.rs:127-325`).
- iOS: all ten capabilities are `platform_blocked` — user-mediated discovery
  only, no production host-to-iPhone control transport or credential provider,
  no arbitrary cross-app capture or accessibility inspection, no public touch,
  key, or text injection into arbitrary apps, no general host clipboard access,
  and no real takeover signaling
  (`crates/mgo-backend-ios/src/public_boundary.rs:23-39`, declared at
  `crates/mgo-backend-ios/src/lib.rs:11`).
- HarmonyOS: discovery, trusted pairing, accessibility tree, and clipboard are
  `PlatformBlocked` — no approved production HarmonyOS daemon interface
  exists and UiTest is test-HAP-only
  (`crates/mgo-backend-harmonyos/src/lib.rs:42-90`).

## Not implemented in the compiled platform crates

- Android human takeover: neither live trait
  (`crates/mgo-backend-android/src/device.rs:183-243`) nor the live ADB
  transport (`crates/mgo-backend-android/src/transport.rs:127-325`) nor the
  live mock transport
  (`crates/mgo-backend-android/src/mock_transport.rs:117-232`) exposes a
  human-takeover operation. Human grants are daemon-owned; the imported
  human-grant registry is inactive reference material
  (`crates/mgo-backend-android/src/lib.rs:3-6`). The Phase 1 surface's
  human-takeover route therefore reaches a daemon-level authority transition,
  not a platform capability.

## Missing production pieces

Items 1, 2 and 5 are **superseded by the 2026-12-07 listener** and are retained
here as history. Items 3, 4, 6 and 7 still hold.

1. **No production transport.** The JSON-lines TCP transport
   (`crates/mgo-harness/src/phase1.rs:942`) is a framing adapter for a future
   listener. It has no TLS, no authentication, no pairing, no credential
   storage, no reconnect, and no retry.
2. **No listener.** The daemon ships no phone-API socket server, so the surface
   cannot reach a daemon in this tree; without an operator-provided
   `MGO_PHONE_API_ADDR` every call fails closed with `not_sent` /
   `backend_disconnected`.
3. **No caller authentication.** Nothing on the wire identifies or
   authorizes the caller; the daemon's own admission rules remain the only
   authority, but the transport itself is unauthenticated.
4. **No persistent store.** No claim, session, lease, fence, idempotency,
   audit, or grant state is persisted by the surface, and none is needed —
   the daemon owns all of it. The surface is deliberately stateless between
   calls.
5. **No daemon-side phone-API reply encoder.** The daemon exposes a dispatcher
   but no wire encoder for `PhoneApiOutcome`; the surface therefore defines the
   closed reply envelope `{"api_version","outcome"}` /
   `{"api_version","error":{"code"}}` in `crates/mgo-harness/src/phase1.rs:217`.
   A production daemon should encode that envelope itself.
6. **No daemon-side WP1 endpoint for the phone routes.** The frozen WP1
   `ClientRequest` taxonomy cannot express `claim_open`, `dispatch_next`, or
   `recover`, so those routes are carried by the daemon's own closed DTO
   instead of a duplicated taxonomy. A future frozen-protocol revision should
   either extend `ClientRequest` or publish a versioned phone-API request
   enum.
7. **No real-device verification harness.** See the capability matrix.

## Evidence that does not exist

- No compilation: `cargo`, `cargo check`, `cargo build`, `cargo test`,
  `cargo clippy`, and `rustfmt` were **not** run. Nothing in this change has
  been proven to build.
- No Rust test executed — the seven tests listed above are source only.
- No lint, format, or type check output.
- No MCP session: the JSON-RPC surface was never run against a client.
- No CLI invocation: no `mgo phase1` command was ever executed; the JSON
  shapes in the skill and the examples are documented expectations derived
  from the source, not captured output.
- No daemon, listener, socket, or transport connection: `MGO_PHONE_API_ADDR`
  was never set and no connection was attempted.
- No device, emulator, or simulator: no Android device, no iOS device, no
  HarmonyOS device.
- No platform capability was executed, so the platform statuses in the matrix
  are the source declarations, not measurements.
- No performance, latency, or throughput measurement.
- No security review, no penetration test, no fuzzing.
- No conformance-vector run against the WP1 test vectors for the new surface.
- No packaging, installation, or publication of the skill; it is source-only
  and is not installed anywhere.
- No merge, tag, release, or publication of any kind, and no push performed
  by this task's worker. This document and its companion matrix are landed as a
  documentation-only commit on the Phase 1 integration branch
  `zhpigh/phase1-integrated-all` (draft pull request #4) by the integration
  coordinator, after the privacy and citation re-checks recorded above. No
  capability, benchmark, device measurement, or performance claim was added by
  that landing.

## Static checks performed

- Read-only `git` diff of `crates/mgo-core` and `crates/mgo-protocol` against
  the baseline tree (empty output, quoted above).
- Read-only `git rev-parse` of the baseline ref (unchanged).
- Read-only `git status`/`git diff` review of every file this task touched.
- Manual line-by-line cross-check of the tool schemas and CLI flags against
  the frozen DTO definitions in `crates/mgo-protocol/src/phase1/envelope.rs`,
  `crates/mgo-daemon/src/phone_api/dto.rs`, `crates/mgo-core/src/phase1/`, and
  the platform capability tables.
- A delimiter-balance check (a small standalone tokenizer over `{}`, `()` and
  `[]` that skips comments, string literals, raw strings and char literals) was
  run over every Rust file this task authored:
  `crates/mgo-harness/src/phase1.rs`, `crates/mgo-mcp/src/phase1.rs`,
  `crates/mgo-cli/src/phase1.rs`, `crates/mgo-cli/src/main.rs`,
  `crates/mgo-mcp/src/main.rs`, `crates/mgo-harness/src/lib.rs`.
  It reported one real defect: the `ui_reference` variant of the
  `action` schema in `crates/mgo-mcp/src/phase1.rs` had one unbalanced closing
  brace, which put `expected_revision` outside the `params` object and left a
  stray `}`. That was fixed; all six files now report a balanced result with
  zero mismatched or extra delimiters.
- The check above is a delimiter check only. It is **not** a parser, a type
  check, or a compiler pass, and it does not substitute for `cargo check`.
- Module-declaration audit of every platform file cited by this report and by
  `docs/reports/phone-capability-matrix.md`: each cited file was traced to the
  `mod` / `pub mod` line in its crate's `lib.rs`
  (`crates/mgo-backend-android/src/lib.rs:8-11`,
  `crates/mgo-backend-ios/src/lib.rs:7-11`; the HarmonyOS crate declares no
  submodule). This audit found that the earlier revision of both documents
  used the imported Android files `adb.rs` and `mock.rs` as evidence; no `mod`
  declaration reaches either file, so both are inactive reference material
  rather than compiled code. Those citations were repointed at the live code
  (`crates/mgo-backend-android/src/transport.rs`,
  `crates/mgo-backend-android/src/mock_transport.rs`,
  `crates/mgo-backend-android/src/device.rs`), and the Android row statuses
  were corrected where the live code contradicted the dead declarations.
  No Rust file was modified in that correction.

## Citation inventory

Every file cited by either document, with the module declaration that makes it
part of a compiled crate and the number of times it is cited. Counts are of
citation occurrences in each document's body; this table itself is excluded so
the numbers are not self-referential.

| Cited file | Declared by | Matrix | Exposure |
|---|---|---|---|
| `crates/mgo-backend-android/src/device.rs` | `crates/mgo-backend-android/src/lib.rs:8` (`pub mod device;`) | 8 | 3 |
| `crates/mgo-backend-android/src/mock_transport.rs` | `crates/mgo-backend-android/src/lib.rs:10` (`pub mod mock_transport;`) | 12 | 11 |
| `crates/mgo-backend-android/src/transport.rs` | `crates/mgo-backend-android/src/lib.rs:11` (`pub mod transport;`) | 12 | 10 |
| `crates/mgo-backend-android/src/lib.rs` | crate root | 11 | 4 |
| `crates/mgo-backend-ios/src/mock.rs` | `crates/mgo-backend-ios/src/lib.rs:9` (`mod mock;`) | 11 | 1 |
| `crates/mgo-backend-ios/src/model.rs` | `crates/mgo-backend-ios/src/lib.rs:10` (`mod model;`) | 2 | 1 |
| `crates/mgo-backend-ios/src/public_boundary.rs` | `crates/mgo-backend-ios/src/lib.rs:11` (`mod public_boundary;`) | 12 | 1 |
| `crates/mgo-backend-ios/src/lib.rs` | crate root | 3 | 3 |
| `crates/mgo-backend-harmonyos/src/lib.rs` | crate root (the crate declares no submodule) | 14 | 2 |
| `crates/mgo-harness/src/phase1.rs` | `crates/mgo-harness/src/lib.rs:8` (`pub mod phase1;`) | 0 | 34 |
| `crates/mgo-harness/src/lib.rs` | crate root | 0 | 14 |
| `crates/mgo-mcp/src/phase1.rs` | `crates/mgo-mcp/src/lib.rs:1` (`pub mod phase1;`) | 0 | 18 |
| `crates/mgo-mcp/src/lib.rs` | crate root | 0 | 2 |
| `crates/mgo-mcp/src/main.rs` | crate root (binary) | 0 | 6 |
| `crates/mgo-cli/src/phase1.rs` | `crates/mgo-cli/src/main.rs:1` (`mod phase1;`) | 0 | 14 |
| `crates/mgo-cli/src/main.rs` | crate root (binary) | 0 | 7 |
| `crates/mgo-daemon/src/phone_api/mod.rs` | `crates/mgo-daemon/src/lib.rs:8` (`pub mod phone_api;`) | 0 | 4 |
| `crates/mgo-daemon/src/phone_api/dto.rs` | `crates/mgo-daemon/src/phone_api/mod.rs:9` (`pub mod dto;`) | 0 | 9 |
| `crates/mgo-protocol/src/phase1/envelope.rs` | `crates/mgo-protocol/src/phase1/mod.rs:7` (`pub mod envelope;`) | 0 | 8 |
| `crates/mgo-protocol/src/phase1/validation.rs` | `crates/mgo-protocol/src/phase1/mod.rs:8` (`pub mod validation;`) | 0 | 3 |

### Verified cited line ranges

For each cited Rust file: the module declaration that puts it in a compiled
crate, and every line range cited by either document. Ranges are inclusive and
were checked to exist inside the cited file; no range exceeds the file's line
count.

| Cited file | Declared by | Cited line ranges |
|---|---|---|
| `crates/mgo-backend-android/src/device.rs` | `crates/mgo-backend-android/src/lib.rs:8` (`pub mod device;`) | 184; 183-243; 230-232; 233-235; 236-238; 239-241; 230-240 |
| `crates/mgo-backend-android/src/lib.rs` | crate root | 3-6; 8-11; 8; 9; 10; 11 (one line per declared module) |
| `crates/mgo-backend-android/src/mock_transport.rs` | `crates/mgo-backend-android/src/lib.rs:10` (`pub mod mock_transport;`) | 117-232; 122-130; 154-166; 168-186; 188-192; 194-198; 200-208; 210-217; 219-226 |
| `crates/mgo-backend-android/src/transport.rs` | `crates/mgo-backend-android/src/lib.rs:11` (`pub mod transport;`) | 127-325; 132-178; 235-258; 260-280; 291; 293-298; 299-304 |
| `crates/mgo-backend-harmonyos/src/lib.rs` | crate root (no submodule) | 1-6; 13-25; 42-43; 42-90; 46-90; 53-56; 57-60; 61-64; 65-68; 69-72; 73-76; 77-80; 81-84; 85-88; 420-422 |
| `crates/mgo-backend-ios/src/lib.rs` | crate root | 7-11; 9; 10; 11 (one line per declared module) |
| `crates/mgo-backend-ios/src/mock.rs` | `crates/mgo-backend-ios/src/lib.rs:9` (`mod mock;`) | 181-197; 183-192 (one line per capability record) |
| `crates/mgo-backend-ios/src/model.rs` | `crates/mgo-backend-ios/src/lib.rs:10` (`mod model;`) | 62-74; 109-119 |
| `crates/mgo-backend-ios/src/public_boundary.rs` | `crates/mgo-backend-ios/src/lib.rs:11` (`mod public_boundary;`) | 23-39; 25-34 (one line per capability record); 41-48 |
| `crates/mgo-cli/src/main.rs` | crate root (binary) | 1; 228; 228-230; 235-271 |
| `crates/mgo-cli/src/phase1.rs` | `crates/mgo-cli/src/main.rs:1` (`mod phase1;`) | 32; 34-68; 191-299; 318; 354; 370; 386; 398; 417; 423 |
| `crates/mgo-daemon/src/phone_api/dto.rs` | `crates/mgo-daemon/src/phone_api/mod.rs:9` (`pub mod dto;`) | 37; 128; 432; 545-597; 614; 626-658; 900 |
| `crates/mgo-daemon/src/phone_api/mod.rs` | `crates/mgo-daemon/src/lib.rs:8` (`pub mod phone_api;`) | 35-42; 46; 188; 197 |
| `crates/mgo-harness/src/lib.rs` | crate root | 8; 145; 160-166; 286; 363; 389 |
| `crates/mgo-harness/src/phase1.rs` | `crates/mgo-harness/src/lib.rs:8` (`pub mod phase1;`) | 42-50; 44; 50; 54; 74-136; 141-216; 217; 236-262; 296-303; 324; 324-330; 376-419; 421-454; 433; 441; 496-514; 551-615; 616; 764-841; 773; 790; 801; 804; 846; 908; 942; 942-1040; 1041 |
| `crates/mgo-mcp/src/lib.rs` | crate root | 1 |
| `crates/mgo-mcp/src/main.rs` | crate root (binary) | 10; 51 |
| `crates/mgo-mcp/src/phase1.rs` | `crates/mgo-mcp/src/lib.rs:1` (`pub mod phase1;`) | 25; 37-64; 66-188; 193-201; 203-221; 223-243; 245-427; 429; 455; 455-643; 654; 668; 682; 703 |
| `crates/mgo-protocol/src/phase1/envelope.rs` | `crates/mgo-protocol/src/phase1/mod.rs:7` (`pub mod envelope;`) | 31; 41; 50; 75; 129; 146 |
| `crates/mgo-protocol/src/phase1/validation.rs` | `crates/mgo-protocol/src/phase1/mod.rs:8` (`pub mod validation;`) | 26; 38; 53 |

Non-Rust artifacts cited by the exposure report only: `crates/mgo-mcp/Cargo.toml`
(2), `crates/mgo-cli/Cargo.toml` (2), `skills/mgo-device-control/SKILL.md` (2),
`skills/mgo-device-control/README.md` (2),
`skills/mgo-device-control/examples/discover-and-observe.md` (2),
`skills/mgo-device-control/examples/ai-action.md` (2),
`skills/mgo-device-control/examples/human-takeover-and-fence.md` (2),
`examples/scripts/README.md` (2),
`examples/scripts/submit-ai-operation.md` (2),
`examples/scripts/submit-human-operation.md` (2), and
`examples/scripts/unknown-outcome-reconciliation.md` (2).

No inactive file is cited by either document: `adb.rs`, `human.rs`,
`journal.rs`, `mock.rs`, `idempotency.rs`, `observation.rs`, and `wp1.rs` are
named only in the citation rule and in the audit note that records the defect,
never as evidence.

Rust source correctness was reviewed by hand against the frozen contracts.
