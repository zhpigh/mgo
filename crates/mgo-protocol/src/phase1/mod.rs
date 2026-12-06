//! Phase 1 wire schemas, canonical request bytes, and boundary validation.
//!
//! This module is additive to the Phase 0 JSON-lines protocol. It contains no
//! transport, daemon IPC, platform, UI, or durable-ledger implementation.

pub mod canonical;
pub mod envelope;
pub mod validation;

pub use canonical::{
    CANONICAL_ACTION_SCHEMA, CANONICALIZATION_ID, canonical_action_bytes, canonical_action_value,
    canonical_json_bytes,
};
pub use envelope::{
    AcquireLeaseRequest, AuditSummaryRecord, AuditSummaryReply, AuditSummaryRequest, ClientRequest,
    DiscoveryReply, DiscoveryRequest, EventEnvelope, NegotiationRequest, ProtocolEnvelope,
    ReleaseHumanGrantRequest, ReleaseLeaseRequest, RenewLeaseRequest, ResponseBody, ResponseData,
    ServerEvent, ServerResponse, SnapshotUiTreeRequest, TargetDescriptor,
};
pub use validation::{
    decode_event_envelope, decode_request_envelope, decode_server_response, require_schema,
    validate_action_reference, validate_action_shape, validate_audit_record,
    validate_client_request, validate_event_envelope, validate_frame_event,
    validate_operation_result, validate_reference, validate_request_envelope,
    validate_server_response, validate_ui_tree,
};
