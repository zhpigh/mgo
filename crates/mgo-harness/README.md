# mgo-harness interface adapters (WP5)

Every surface is a presentation mapping over `CommonClient` and WP1's versioned `ProtocolEnvelope<ClientRequest>` / `ServerResponse`. The adapters intentionally do not own a backend connection, authority, result ledger, retry engine, or capability source. Discovery and audit summaries are typed WP1 requests/responses (`DiscoverTargets`/`Targets` and `GetAuditSummary`/`AuditSummary`); typed accessors expose their existing payloads without translation. Supported actions, directions, cancellation semantics, and interface availability must be advertised by the runtime.

The read-only MCP resource boundary explicitly admits only known read operations. Target mutations and `PeerBridge` requests are rejected there; `PeerBridge` fails closed because its closed request wraps operations with differing effects that cannot be inferred safely by this presentation adapter.

| Surface | Mapping |
|---|---|
| MCP tools | `McpAdapter::call_tool`; forwards typed requests and returns stable protocol responses. |
| MCP resources | `McpAdapter::read_resource`; read-only requests only; mutation rejected locally. |
| CLI | `CliAdapter::execute`; stable JSON `CliOutput`, request/correlation IDs, deterministic exit classes. |
| Skill workflow | `SkillAdapter::run_step`; version-matched guidance and same typed call path. |
| Custom script | `ScriptAdapter::call`; scripts use CLI/SDK/MCP contract only, never direct backend access. |
| SDK/API | `SdkClient::call`; typed `ClientRequest` and common response/error contract. |

The operation vocabulary is the WP1 protocol: negotiate; get session; lease acquire/renew/release; observe via tree/frame operations; submit and cancel action; human takeover/emergency fence/grant release; audit summary through the runtime's audit response/event contract. Preconditions and postconditions are carried by typed action identity/deadline/reference and observed `OperationResult`; clients must check the result and perform bounded waits. Cancellation is a request, not rollback. Held-input cleanup must be issued through supported runtime actions and verified; adapters cannot imply cleanup when the backend lacks support.

Runtime support is per mode and direction. `check_support` treats absent records and every non-available runtime state as unsupported with stable codes; the interface enum is reporting context only and cannot upgrade support. Actor identity/authentication is part of the protocol request and verified by the runtime; this crate must not synthesize or persist credentials. Stale claim/session/fence, takeover, and lease errors pass through unchanged. Unknown delivery is not retried: reconcile by stable operation/idempotency identity using the runtime. Stable errors expose only WP1 taxonomy messages; never include action text, credentials, raw device identifiers, or backend diagnostics.

Operational workflow: discover -> negotiate protocol -> inspect authoritative session/capabilities -> establish authorized session/lease through runtime -> observe -> check preconditions -> submit action with request/correlation/idempotency identity and deadline -> bounded wait -> verify postconditions/result -> cancel/cleanup only where advertised -> yield to takeover/fence -> release -> request audit summary. Mobile and desktop Harnesses use these identical mappings; platform and mode support remains runtime-advertised.

Shared cross-interface semantic and unsupported cases live in `tests/vectors.json`. Lightweight validation should parse that JSON, inspect the adapter code, and hash the WP1 inputs; this phase explicitly does not run Cargo build/test/clippy.
